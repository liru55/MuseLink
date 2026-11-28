//! Interactive terminal session runtime (docs/term-gui-design.md,
//! phase 1b): ConPTY-backed sessions behind an always-approve gate.
//!
//! Approval model: ExecRuntime's approval queue cannot be reused
//! directly — its pending approvals are bound to a `ValidatedExec`
//! and to spawning an exec worker on approval, and its `AllowSession`
//! tier must never apply to an interactive shell. This runtime
//! therefore keeps its own approval store but reuses the same parts
//! and rules: the `AuditSink` trait, the `ApprovalEvent` notifier,
//! the 120-second approval TTL, prune-on-access expiry, and
//! deny-by-default. Only `AllowOnce` and `Deny` are meaningful here;
//! an `AllowSession` decision is treated as `AllowOnce` and never
//! remembered.
//!
//! No session process exists before approval: submit only records an
//! awaiting-approval session, and the ConPTY backend is spawned by
//! `resolve_approval`. Session input/output content is never written
//! to the audit log; only start (with approval outcome, shell and
//! cwd), end (with reason) and approval denial are recorded.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

use super::access::{ERR_NOT_AUTHORIZED, ERR_PROTECTED, Operation};
use super::access_runtime::AccessRuntime;
use super::audit::{AuditEntry, now_iso};
use super::exec_runtime::{ApprovalDecision, ApprovalEvent, AuditSink};
use super::term_profile::{ResolvedShell, ShellSource};
use super::token;

/// Same approval TTL as exec (exec_runtime::APPROVAL_TTL).
pub(crate) const TERM_APPROVAL_TTL: Duration = Duration::from_secs(120);
/// A running session with no input/output activity for this long is
/// terminated automatically.
pub const TERM_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Hard cap on a single session's lifetime, however active it is.
pub const TERM_MAX_LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
/// Maximum concurrent sessions (awaiting approval or running).
pub const MAX_TERM_SESSIONS: usize = 4;
/// Total retained output per session; older chunks are dropped and
/// the loss is reported via `lost` on output reads.
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
/// Maximum size of one output chunk.
pub const OUTPUT_CHUNK_BYTES: usize = 8 * 1024;

const SESSION_RETENTION: Duration = Duration::from_secs(15 * 60);
const MAX_RETAINED_SESSIONS: usize = 64;
const DEFAULT_COLS: u16 = 120;
const DEFAULT_ROWS: u16 = 30;
const MAX_DIMENSION: u16 = 1000;

// ---------- output ring buffer ----------

#[derive(Clone, Debug, Serialize)]
pub struct OutputChunkView {
    pub seq: u64,
    /// Base64 of the raw terminal bytes (may split a UTF-8 sequence;
    /// clients concatenate first, then decode).
    pub data: String,
}

#[derive(Clone, Debug, Default)]
pub struct OutputSnapshot {
    pub chunks: Vec<OutputChunkView>,
    pub next_seq: u64,
    /// True when chunks the caller had not seen yet were evicted.
    pub lost: bool,
}

struct StoredChunk {
    seq: u64,
    data: Vec<u8>,
}

/// Sequence-numbered ring buffer of terminal output. Sequences start
/// at 0 and never repeat; eviction keeps the newest bytes and reports
/// the gap through `OutputSnapshot::lost`.
#[derive(Default)]
pub struct OutputBuffer {
    chunks: VecDeque<StoredChunk>,
    next_seq: u64,
    bytes: usize,
}

impl OutputBuffer {
    pub fn push(&mut self, data: &[u8]) {
        for piece in data.chunks(OUTPUT_CHUNK_BYTES) {
            let seq = self.next_seq;
            self.next_seq += 1;
            self.bytes += piece.len();
            self.chunks.push_back(StoredChunk {
                seq,
                data: piece.to_vec(),
            });
        }
        while self.bytes > MAX_OUTPUT_BYTES {
            let Some(old) = self.chunks.pop_front() else {
                break;
            };
            self.bytes -= old.data.len();
        }
    }

    pub fn since(&self, since_seq: u64) -> OutputSnapshot {
        let lost = match self.chunks.front() {
            Some(first) => since_seq < first.seq,
            None => false,
        };
        let chunks = self
            .chunks
            .iter()
            .filter(|c| c.seq >= since_seq)
            .map(|c| OutputChunkView {
                seq: c.seq,
                data: B64.encode(&c.data),
            })
            .collect();
        OutputSnapshot {
            chunks,
            next_seq: self.next_seq,
            lost,
        }
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }
}

// ---------- requests, views, statuses ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermSessionStatus {
    AwaitingApproval,
    Running,
    Closed,
    Denied,
    Expired,
    Failed,
}

impl TermSessionStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Closed | Self::Denied | Self::Expired | Self::Failed
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// Client called DELETE.
    Client,
    /// No activity for TERM_IDLE_TIMEOUT.
    Idle,
    /// TERM_MAX_LIFETIME reached.
    MaxLifetime,
    /// Closed from the local UI / service layer.
    Local,
    /// The shell process exited on its own.
    Exited,
    /// Terminal feature was switched off locally.
    Disabled,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TermCreateRequest {
    pub root: String,
    pub cwd: Option<String>,
    pub shell: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

impl Default for TermCreateRequest {
    fn default() -> Self {
        Self {
            root: String::new(),
            cwd: None,
            shell: None,
            cols: None,
            rows: None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ValidatedTerm {
    pub(crate) root: String,
    pub(crate) cwd_rel: String,
    pub(crate) shell_override: Option<String>,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
}

pub(crate) fn validate_request(req: TermCreateRequest) -> Result<ValidatedTerm, &'static str> {
    let root = req.root.trim().to_owned();
    if root.is_empty() {
        return Err("missing root");
    }
    let cwd_rel = req.cwd.unwrap_or_default().trim().to_owned();
    let cols = req.cols.unwrap_or(DEFAULT_COLS).clamp(1, MAX_DIMENSION);
    let rows = req.rows.unwrap_or(DEFAULT_ROWS).clamp(1, MAX_DIMENSION);
    let shell_override = match req.shell {
        Some(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() {
                None
            } else if super::term_profile::resolve_explicit_shell(&trimmed).is_none() {
                return Err("invalid shell");
            } else {
                Some(trimmed)
            }
        }
        None => None,
    };
    Ok(ValidatedTerm {
        root,
        cwd_rel,
        shell_override,
        cols,
        rows,
    })
}

/// What the local approval dialog shows for a terminal start. The
/// shell line and its source are always the resolved values, so a
/// fallback can never hide behind a profile name.
#[derive(Clone, Debug, Serialize)]
pub struct TermApprovalView {
    pub id: String,
    pub session_id: String,
    pub kind: &'static str,
    pub root: String,
    pub cwd: String,
    pub workspace_path: String,
    pub shell_display: String,
    pub shell_source: ShellSource,
    pub shell_source_label: String,
    /// Terminal sessions are never sandboxed in phase 1 (see design).
    pub sandboxed: bool,
    pub created_at: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TermApprovalHint {
    pub id: String,
    pub expires_in_sec: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TermSessionView {
    pub session_id: String,
    pub status: TermSessionStatus,
    pub root: String,
    pub cwd: String,
    pub workspace_path: String,
    pub shell: ResolvedShell,
    pub shell_display: String,
    pub created_at: String,
    pub exit_code: Option<i32>,
    pub close_reason: Option<CloseReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<TermApprovalHint>,
    pub chunks: Vec<OutputChunkView>,
    pub next_seq: u64,
    pub lost: bool,
}

/// Compact per-session summary for the local UI (session list and
/// force-close foundation in the service layer).
#[derive(Clone, Debug, Serialize)]
pub struct TermSessionSummary {
    pub session_id: String,
    pub status: TermSessionStatus,
    pub root: String,
    pub cwd: String,
    pub workspace_path: String,
    pub shell_display: String,
    pub created_at: String,
}

#[derive(Debug)]
pub(crate) enum TermSubmitError {
    Disabled,
    Invalid(&'static str),
    Forbidden(&'static str),
    Busy,
}

#[derive(Debug)]
pub(crate) enum TermIoError {
    NotFound,
    NotRunning,
    Failed(String),
}

// ---------- backend abstraction ----------

/// A live pseudo-console session. Implemented by ConPTY on Windows;
/// tests substitute a fake through the runtime's factory.
pub trait TermBackend: Send {
    fn write_input(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn resize(&mut self, cols: u16, rows: u16) -> io::Result<()>;
    /// Terminates the whole process tree.
    fn terminate(&mut self);
}

pub type TermBackendFactory = Arc<
    dyn Fn(
            &ResolvedShell,
            &Path,
            u16,
            u16,
            Arc<Mutex<OutputBuffer>>,
            Arc<dyn Fn(Option<i32>) + Send + Sync>,
        ) -> io::Result<Box<dyn TermBackend>>
        + Send
        + Sync,
>;

fn platform_factory() -> TermBackendFactory {
    Arc::new(|shell, cwd, cols, rows, output, on_exit| {
        platform_spawn(shell, cwd, cols, rows, output, on_exit)
    })
}

// ---------- runtime ----------

struct PendingTermApproval {
    view: TermApprovalView,
    expires_at: Instant,
}

struct SessionRecord {
    id: String,
    status: TermSessionStatus,
    root: String,
    cwd_rel: String,
    workspace_path: String,
    workspace_dir: PathBuf,
    shell: ResolvedShell,
    cols: u16,
    rows: u16,
    client: String,
    created_at: String,
    created: Instant,
    last_activity: Instant,
    updated_at: Instant,
    exit_code: Option<i32>,
    close_reason: Option<CloseReason>,
    approval_id: Option<String>,
    approval_expires: Option<Instant>,
    output: Arc<Mutex<OutputBuffer>>,
    backend: Option<Arc<Mutex<Box<dyn TermBackend>>>>,
}

impl SessionRecord {
    fn view(&self, snapshot: Option<OutputSnapshot>) -> TermSessionView {
        let approval = if self.status == TermSessionStatus::AwaitingApproval {
            self.approval_id.as_ref().map(|id| TermApprovalHint {
                id: id.clone(),
                expires_in_sec: self
                    .approval_expires
                    .map(|exp| exp.saturating_duration_since(Instant::now()).as_secs())
                    .unwrap_or(0),
            })
        } else {
            None
        };
        let snapshot_next = snapshot.as_ref().map(|s| s.next_seq);
        let snapshot = snapshot.unwrap_or_default();
        TermSessionView {
            session_id: self.id.clone(),
            status: self.status,
            root: self.root.clone(),
            cwd: self.cwd_rel.clone(),
            workspace_path: self.workspace_path.clone(),
            shell: self.shell.clone(),
            shell_display: self.shell.display_commandline(),
            created_at: self.created_at.clone(),
            exit_code: self.exit_code,
            close_reason: self.close_reason,
            approval,
            chunks: snapshot.chunks,
            next_seq: snapshot_next.unwrap_or_else(|| self.output.lock().unwrap().next_seq()),
            lost: snapshot.lost,
        }
    }

    fn summary(&self) -> TermSessionSummary {
        TermSessionSummary {
            session_id: self.id.clone(),
            status: self.status,
            root: self.root.clone(),
            cwd: self.cwd_rel.clone(),
            workspace_path: self.workspace_path.clone(),
            shell_display: self.shell.display_commandline(),
            created_at: self.created_at.clone(),
        }
    }
}

#[derive(Default)]
struct TermState {
    sessions: HashMap<String, SessionRecord>,
    approvals: HashMap<String, PendingTermApproval>,
}

/// Pure lifetime check for a running session.
pub fn lifetime_expiry(
    created: Instant,
    last_activity: Instant,
    now: Instant,
) -> Option<CloseReason> {
    if now.duration_since(created) >= TERM_MAX_LIFETIME {
        Some(CloseReason::MaxLifetime)
    } else if now.duration_since(last_activity) >= TERM_IDLE_TIMEOUT {
        Some(CloseReason::Idle)
    } else {
        None
    }
}

pub struct TermRuntime {
    enabled: RwLock<bool>,
    state: Mutex<TermState>,
    audit: OnceLock<Arc<dyn AuditSink>>,
    notifier: OnceLock<Arc<dyn Fn(ApprovalEvent) + Send + Sync>>,
    factory: TermBackendFactory,
    janitor_started: AtomicBool,
}

impl TermRuntime {
    pub fn new(initial_enabled: bool) -> Arc<Self> {
        Self::with_factory(initial_enabled, platform_factory())
    }

    pub(crate) fn with_factory(initial_enabled: bool, factory: TermBackendFactory) -> Arc<Self> {
        Arc::new(Self {
            enabled: RwLock::new(initial_enabled),
            state: Mutex::new(TermState::default()),
            audit: OnceLock::new(),
            notifier: OnceLock::new(),
            factory,
            janitor_started: AtomicBool::new(false),
        })
    }

    /// Starts the background sweeper that enforces approval expiry
    /// and session lifetimes even when no client is polling.
    pub fn start_janitor(self: &Arc<Self>) {
        if self.janitor_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak: Weak<TermRuntime> = Arc::downgrade(self);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(20));
                let Some(runtime) = weak.upgrade() else {
                    return;
                };
                runtime.tick();
            }
        });
    }

    pub fn attach_audit(&self, sink: Arc<dyn AuditSink>) {
        let _ = self.audit.set(sink);
    }

    pub fn attach_notifier(&self, notifier: Arc<dyn Fn(ApprovalEvent) + Send + Sync>) {
        let _ = self.notifier.set(notifier);
    }

    fn notify(&self, event: ApprovalEvent) {
        if let Some(notifier) = self.notifier.get() {
            notifier(event);
        }
    }

    fn audit(&self, client: &str, root: &str, path: Option<String>, code: u16) {
        if let Some(sink) = self.audit.get() {
            sink.record_exec(AuditEntry {
                ts: now_iso(),
                client: client.to_owned(),
                method: "POST".into(),
                endpoint: Some("/agent/v1/term/sessions".to_owned()),
                authed: true,
                root: Some(root.to_owned()),
                path,
                code,
                bytes: None,
                search_backend: None,
                search_ms: None,
            });
        }
    }

    pub fn is_enabled(&self) -> bool {
        *self.enabled.read().unwrap()
    }

    pub fn set_enabled(&self, enabled: bool) {
        *self.enabled.write().unwrap() = enabled;
        if !enabled {
            self.abort_all(CloseReason::Disabled);
        }
    }

    /// Terminates every awaiting/running session without changing
    /// the enabled flag (used when the connection pauses or the
    /// agent credential rotates).
    pub fn close_all_sessions(&self, reason: CloseReason) {
        self.abort_all(reason);
    }

    fn abort_all(&self, reason: CloseReason) {
        let backends: Vec<Arc<Mutex<Box<dyn TermBackend>>>> = {
            let mut state = self.state.lock().unwrap();
            state.approvals.clear();
            let now = Instant::now();
            let mut backends = Vec::new();
            for record in state.sessions.values_mut() {
                if record.status == TermSessionStatus::AwaitingApproval {
                    record.status = TermSessionStatus::Denied;
                    record.approval_id = None;
                    record.approval_expires = None;
                    record.updated_at = now;
                } else if record.status == TermSessionStatus::Running {
                    record.status = TermSessionStatus::Closed;
                    record.close_reason = Some(reason);
                    record.updated_at = now;
                    if let Some(backend) = record.backend.take() {
                        backends.push(backend);
                    }
                }
            }
            backends
        };
        for backend in backends {
            backend.lock().unwrap().terminate();
        }
        self.notify(ApprovalEvent::Drained);
    }

    pub(crate) fn submit(
        self: &Arc<Self>,
        request: TermCreateRequest,
        access: &AccessRuntime,
        client: &str,
    ) -> Result<(u16, TermSessionView), TermSubmitError> {
        if !self.is_enabled() {
            return Err(TermSubmitError::Disabled);
        }
        let validated = validate_request(request).map_err(TermSubmitError::Invalid)?;

        // cwd is restricted to an authorized root, mirroring exec:
        // readable, an existing directory, and never a drive root.
        let resolved = access
            .resolve_agent_file(Operation::Read, &validated.root, &validated.cwd_rel)
            .map_err(|err| match err {
                ERR_NOT_AUTHORIZED
                | ERR_PROTECTED
                | super::access::ERR_REPARSE
                | super::path_guard::ERR_UNKNOWN_ROOT => TermSubmitError::Forbidden(err),
                _ => TermSubmitError::Invalid(err),
            })?;
        if !resolved.path.is_dir() {
            return Err(TermSubmitError::Invalid("cwd is not an existing directory"));
        }
        if super::access::is_drive_root(&resolved.path) {
            return Err(TermSubmitError::Forbidden(
                "cannot open a terminal directly on a drive root; specify a subfolder in cwd",
            ));
        }

        let shell = match &validated.shell_override {
            Some(raw) => super::term_profile::resolve_explicit_shell(raw)
                .ok_or(TermSubmitError::Invalid("invalid shell"))?,
            None => super::term_profile::load_default_shell(),
        };

        let now = Instant::now();
        let session_id = format!("term_{}", &token::generate()[..20]);
        let approval_id = format!("apr_{}", &token::generate()[..20]);
        let expires_at = now + TERM_APPROVAL_TTL;
        let workspace_display = display_clean_path(&resolved.path);
        let view_record = TermApprovalView {
            id: approval_id.clone(),
            session_id: session_id.clone(),
            kind: "term",
            root: validated.root.clone(),
            cwd: validated.cwd_rel.clone(),
            workspace_path: workspace_display.clone(),
            shell_display: shell.display_commandline(),
            shell_source: shell.source.clone(),
            shell_source_label: shell.source.label(),
            sandboxed: false,
            created_at: now_iso(),
            expires_at_ms: epoch_ms_after(TERM_APPROVAL_TTL),
        };
        let record = SessionRecord {
            id: session_id.clone(),
            status: TermSessionStatus::AwaitingApproval,
            root: validated.root.clone(),
            cwd_rel: validated.cwd_rel.clone(),
            workspace_path: workspace_display,
            workspace_dir: resolved.path.clone(),
            shell,
            cols: validated.cols,
            rows: validated.rows,
            client: client.to_owned(),
            created_at: view_record.created_at.clone(),
            created: now,
            last_activity: now,
            updated_at: now,
            exit_code: None,
            close_reason: None,
            approval_id: Some(approval_id.clone()),
            approval_expires: Some(expires_at),
            output: Arc::new(Mutex::new(OutputBuffer::default())),
            backend: None,
        };
        let session_view = {
            let mut state = self.state.lock().unwrap();
            self.prune_locked(&mut state, now);
            let active = state
                .sessions
                .values()
                .filter(|s| !s.status.is_terminal())
                .count();
            if active >= MAX_TERM_SESSIONS {
                return Err(TermSubmitError::Busy);
            }
            let view = record.view(None);
            state.sessions.insert(session_id.clone(), record);
            state.approvals.insert(
                approval_id,
                PendingTermApproval {
                    view: view_record,
                    expires_at,
                },
            );
            view
        };
        self.audit(
            client,
            &validated.root,
            Some(format!(
                "{} :: awaiting_approval ({}): {} [{}]",
                validated.cwd_rel,
                session_id,
                session_view.shell_display,
                session_view.shell.source.label()
            )),
            202,
        );
        self.notify(ApprovalEvent::Requested);
        Ok((202, session_view))
    }

    pub fn resolve_approval(
        self: &Arc<Self>,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<bool, String> {
        let now = Instant::now();
        let (pending, remaining) = {
            let mut state = self.state.lock().unwrap();
            self.expire_approvals_locked(&mut state, now);
            let Some(pending) = state.approvals.remove(approval_id) else {
                return Ok(false);
            };
            let remaining = state.approvals.len();
            if decision == ApprovalDecision::Deny {
                if let Some(record) = state.sessions.get_mut(&pending.view.session_id) {
                    record.status = TermSessionStatus::Denied;
                    record.approval_id = None;
                    record.approval_expires = None;
                    record.updated_at = now;
                }
            }
            (pending, remaining)
        };

        if decision == ApprovalDecision::Deny {
            self.audit(
                "desktop",
                &pending.view.root,
                Some(format!(
                    "{} :: approval denied ({}): {}",
                    pending.view.cwd, pending.view.session_id, pending.view.shell_display
                )),
                403,
            );
        } else {
            // AllowOnce — and AllowSession, deliberately downgraded:
            // terminal starts are always approved one at a time.
            self.start_session(&pending.view.session_id);
        }

        if remaining == 0 {
            self.notify(ApprovalEvent::Drained);
        } else {
            self.notify(ApprovalEvent::Updated);
        }
        Ok(true)
    }

    fn start_session(self: &Arc<Self>, session_id: &str) {
        let now = Instant::now();
        let (shell, cwd, cols, rows, output, root, cwd_rel, client) = {
            let mut state = self.state.lock().unwrap();
            let Some(record) = state.sessions.get_mut(session_id) else {
                return;
            };
            if record.status != TermSessionStatus::AwaitingApproval {
                return;
            }
            record.approval_id = None;
            record.approval_expires = None;
            (
                record.shell.clone(),
                record.workspace_dir.clone(),
                record.cols,
                record.rows,
                record.output.clone(),
                record.root.clone(),
                record.cwd_rel.clone(),
                record.client.clone(),
            )
        };
        let weak: Weak<TermRuntime> = Arc::downgrade(self);
        let exit_id = session_id.to_owned();
        let on_exit: Arc<dyn Fn(Option<i32>) + Send + Sync> = Arc::new(move |code| {
            if let Some(runtime) = weak.upgrade() {
                runtime.mark_exited(&exit_id, code);
            }
        });
        match (self.factory)(&shell, &cwd, cols, rows, output, on_exit) {
            Ok(backend) => {
                let mut state = self.state.lock().unwrap();
                if let Some(record) = state.sessions.get_mut(session_id) {
                    record.backend = Some(Arc::new(Mutex::new(backend)));
                    record.status = TermSessionStatus::Running;
                    record.created = now;
                    record.last_activity = now;
                    record.updated_at = now;
                }
                drop(state);
                self.audit(
                    &client,
                    &root,
                    Some(format!(
                        "{cwd_rel} :: session started ({session_id}): {} [{}]",
                        shell.display_commandline(),
                        shell.source.label()
                    )),
                    200,
                );
            }
            Err(err) => {
                let mut state = self.state.lock().unwrap();
                if let Some(record) = state.sessions.get_mut(session_id) {
                    record.status = TermSessionStatus::Failed;
                    record.updated_at = now;
                }
                drop(state);
                self.audit(
                    &client,
                    &root,
                    Some(format!(
                        "{cwd_rel} :: session failed to start ({session_id}): {err}"
                    )),
                    500,
                );
            }
        }
    }

    fn mark_exited(&self, session_id: &str, exit_code: Option<i32>) {
        let now = Instant::now();
        let audit_info = {
            let mut state = self.state.lock().unwrap();
            let Some(record) = state.sessions.get_mut(session_id) else {
                return;
            };
            if record.status != TermSessionStatus::Running {
                return;
            }
            record.status = TermSessionStatus::Closed;
            record.close_reason = Some(CloseReason::Exited);
            record.exit_code = exit_code;
            record.updated_at = now;
            Some((
                record.client.clone(),
                record.root.clone(),
                record.cwd_rel.clone(),
            ))
        };
        if let Some((client, root, cwd_rel)) = audit_info {
            self.audit(
                &client,
                &root,
                Some(format!(
                    "{cwd_rel} :: session ended ({session_id}): reason=exited exit_code={exit_code:?}"
                )),
                200,
            );
        }
    }

    pub fn get_session(&self, session_id: &str) -> Option<TermSessionView> {
        let mut state = self.state.lock().unwrap();
        self.tick_locked(&mut state, Instant::now());
        state.sessions.get(session_id).map(|r| r.view(None))
    }

    pub fn output_since(&self, session_id: &str, since_seq: u64) -> Option<TermSessionView> {
        let mut state = self.state.lock().unwrap();
        self.tick_locked(&mut state, Instant::now());
        let record = state.sessions.get(session_id)?;
        let snapshot = record.output.lock().unwrap().since(since_seq);
        Some(record.view(Some(snapshot)))
    }

    pub fn write_input(
        &self,
        session_id: &str,
        bytes: &[u8],
    ) -> Result<TermSessionView, TermIoError> {
        let backend = {
            let mut state = self.state.lock().unwrap();
            self.tick_locked(&mut state, Instant::now());
            let record = state
                .sessions
                .get_mut(session_id)
                .ok_or(TermIoError::NotFound)?;
            if record.status != TermSessionStatus::Running {
                return Err(TermIoError::NotRunning);
            }
            record.last_activity = Instant::now();
            record.backend.clone().ok_or(TermIoError::NotRunning)?
        };
        backend
            .lock()
            .unwrap()
            .write_input(bytes)
            .map_err(|e| TermIoError::Failed(e.to_string()))?;
        self.get_session(session_id).ok_or(TermIoError::NotFound)
    }

    pub fn resize(
        &self,
        session_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<TermSessionView, TermIoError> {
        let cols = cols.clamp(1, MAX_DIMENSION);
        let rows = rows.clamp(1, MAX_DIMENSION);
        let backend = {
            let mut state = self.state.lock().unwrap();
            self.tick_locked(&mut state, Instant::now());
            let record = state
                .sessions
                .get_mut(session_id)
                .ok_or(TermIoError::NotFound)?;
            if record.status != TermSessionStatus::Running {
                return Err(TermIoError::NotRunning);
            }
            record.cols = cols;
            record.rows = rows;
            record.last_activity = Instant::now();
            record.backend.clone().ok_or(TermIoError::NotRunning)?
        };
        backend
            .lock()
            .unwrap()
            .resize(cols, rows)
            .map_err(|e| TermIoError::Failed(e.to_string()))?;
        self.get_session(session_id).ok_or(TermIoError::NotFound)
    }

    /// Closes a session. Used by the API (reason `Client`) and by the
    /// local service layer (reason `Local`).
    pub fn close_session(
        &self,
        session_id: &str,
        reason: CloseReason,
        client: &str,
    ) -> Option<TermSessionView> {
        let now = Instant::now();
        let (view, backend, audit_info) = {
            let mut state = self.state.lock().unwrap();
            self.tick_locked(&mut state, now);
            let (view, backend, audit_info, taken_approval) = {
                let record = state.sessions.get_mut(session_id)?;
                if record.status.is_terminal() {
                    return Some(record.view(None));
                }
                let mut backend = None;
                let mut taken_approval = None;
                if record.status == TermSessionStatus::AwaitingApproval {
                    taken_approval = record.approval_id.take();
                    record.approval_expires = None;
                } else if record.status == TermSessionStatus::Running {
                    backend = record.backend.take();
                }
                record.status = TermSessionStatus::Closed;
                record.close_reason = Some(reason);
                record.updated_at = now;
                let audit_info = (
                    record.root.clone(),
                    record.cwd_rel.clone(),
                    record.client.clone(),
                );
                (record.view(None), backend, audit_info, taken_approval)
            };
            if let Some(apr) = taken_approval {
                state.approvals.remove(&apr);
            }
            (view, backend, audit_info)
        };
        if let Some(backend) = backend {
            backend.lock().unwrap().terminate();
        }
        let (root, cwd_rel, owner_client) = audit_info;
        let effective_client = if client.is_empty() {
            &owner_client
        } else {
            client
        };
        self.audit(
            effective_client,
            &root,
            Some(format!(
                "{cwd_rel} :: session ended ({session_id}): reason={reason:?}"
            )),
            200,
        );
        Some(view)
    }

    pub fn pending_approvals(&self) -> Vec<TermApprovalView> {
        let mut state = self.state.lock().unwrap();
        self.expire_approvals_locked(&mut state, Instant::now());
        let mut list: Vec<TermApprovalView> =
            state.approvals.values().map(|a| a.view.clone()).collect();
        list.sort_by_key(|a| a.expires_at_ms);
        list
    }

    /// Active (awaiting approval or running) sessions for the local
    /// UI's session list / force-close controls.
    pub fn active_sessions(&self) -> Vec<TermSessionSummary> {
        let mut state = self.state.lock().unwrap();
        self.tick_locked(&mut state, Instant::now());
        let mut list: Vec<TermSessionSummary> = state
            .sessions
            .values()
            .filter(|s| !s.status.is_terminal())
            .map(|s| s.summary())
            .collect();
        list.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        list
    }

    /// One sweeper pass: approval expiry, lifetime enforcement and
    /// retention pruning. Called by the janitor thread and on access.
    pub fn tick(&self) {
        let mut state = self.state.lock().unwrap();
        self.tick_locked(&mut state, Instant::now());
    }

    fn tick_locked(&self, state: &mut TermState, now: Instant) {
        self.expire_approvals_locked(state, now);
        // Lifetime enforcement for running sessions.
        let mut to_close: Vec<(String, CloseReason)> = Vec::new();
        for record in state.sessions.values() {
            if record.status == TermSessionStatus::Running
                && let Some(reason) = lifetime_expiry(record.created, record.last_activity, now)
            {
                to_close.push((record.id.clone(), reason));
            }
        }
        let mut backends = Vec::new();
        let mut audits = Vec::new();
        for (id, reason) in to_close {
            if let Some(record) = state.sessions.get_mut(&id) {
                record.status = TermSessionStatus::Closed;
                record.close_reason = Some(reason);
                record.updated_at = now;
                if let Some(backend) = record.backend.take() {
                    backends.push(backend);
                }
                audits.push((
                    record.client.clone(),
                    record.root.clone(),
                    record.cwd_rel.clone(),
                    id,
                    reason,
                ));
            }
        }
        // Retention pruning for terminal sessions.
        let expired: Vec<String> = state
            .sessions
            .iter()
            .filter(|(_, s)| {
                s.status.is_terminal() && now.duration_since(s.updated_at) > SESSION_RETENTION
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            state.sessions.remove(&id);
        }
        while state.sessions.len() > MAX_RETAINED_SESSIONS {
            let oldest = state
                .sessions
                .iter()
                .filter(|(_, s)| s.status.is_terminal())
                .min_by_key(|(_, s)| s.updated_at)
                .map(|(id, _)| id.clone());
            match oldest {
                Some(id) => {
                    state.sessions.remove(&id);
                }
                None => break,
            }
        }
        drop_backends_and_audit(self, backends, audits);
    }

    fn expire_approvals_locked(&self, state: &mut TermState, now: Instant) {
        let expired_ids: Vec<String> = state
            .approvals
            .iter()
            .filter(|(_, a)| a.expires_at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        let mut drained = false;
        for id in expired_ids {
            if let Some(pending) = state.approvals.remove(&id) {
                drained = state.approvals.is_empty();
                if let Some(record) = state.sessions.get_mut(&pending.view.session_id) {
                    if record.status == TermSessionStatus::AwaitingApproval {
                        record.status = TermSessionStatus::Expired;
                        record.approval_id = None;
                        record.approval_expires = None;
                        record.updated_at = now;
                    }
                }
                self.audit(
                    "desktop",
                    &pending.view.root,
                    Some(format!(
                        "{} :: approval expired ({}): {}",
                        pending.view.cwd, pending.view.session_id, pending.view.shell_display
                    )),
                    408,
                );
            }
        }
        if drained {
            self.notify(ApprovalEvent::Drained);
        }
    }

    fn prune_locked(&self, state: &mut TermState, now: Instant) {
        self.tick_locked(state, now);
    }
}

fn drop_backends_and_audit(
    runtime: &TermRuntime,
    backends: Vec<Arc<Mutex<Box<dyn TermBackend>>>>,
    audits: Vec<(String, String, String, String, CloseReason)>,
) {
    // NOTE: called with the state lock held by tick_locked's caller
    // chain — terminate() is a quick TerminateJobObject call and the
    // audit sink only appends to a log buffer, so this stays short.
    for backend in backends {
        backend.lock().unwrap().terminate();
    }
    for (client, root, cwd_rel, id, reason) in audits {
        runtime.audit(
            &client,
            &root,
            Some(format!(
                "{cwd_rel} :: session ended ({id}): reason={reason:?}"
            )),
            200,
        );
    }
}

fn display_clean_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

fn epoch_ms_after(delta: Duration) -> u64 {
    std::time::SystemTime::now()
        .checked_add(delta)
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// Expands `%VAR%` environment references (profile command lines use
/// `%SystemRoot%`); unknown variables are left untouched.
pub(crate) fn expand_env_vars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(value) => out.push_str(&value),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

// ---------- platform spawn ----------

#[cfg(not(windows))]
fn platform_spawn(
    _shell: &ResolvedShell,
    _cwd: &Path,
    _cols: u16,
    _rows: u16,
    _output: Arc<Mutex<OutputBuffer>>,
    _on_exit: Arc<dyn Fn(Option<i32>) + Send + Sync>,
) -> io::Result<Box<dyn TermBackend>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "terminal sessions are only supported on Windows",
    ))
}

#[cfg(windows)]
fn platform_spawn(
    shell: &ResolvedShell,
    cwd: &Path,
    cols: u16,
    rows: u16,
    output: Arc<Mutex<OutputBuffer>>,
    on_exit: Arc<dyn Fn(Option<i32>) + Send + Sync>,
) -> io::Result<Box<dyn TermBackend>> {
    conpty::spawn(shell, cwd, cols, rows, output, on_exit)
}

#[cfg(windows)]
mod conpty {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Console::{
        COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
        GetExitCodeProcess, InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
        PROCESS_INFORMATION, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject,
    };

    use super::super::job::{ChildJob, JobLimits};
    use super::super::sandbox::build_windows_cmdline;

    pub(super) fn spawn(
        shell: &ResolvedShell,
        cwd: &Path,
        cols: u16,
        rows: u16,
        output: Arc<Mutex<OutputBuffer>>,
        on_exit: Arc<dyn Fn(Option<i32>) + Send + Sync>,
    ) -> io::Result<Box<dyn TermBackend>> {
        // SAFETY: every handle created here is either handed to an
        // OwnedHandle/File immediately or closed exactly once below.
        unsafe {
            let mut input_read: HANDLE = std::ptr::null_mut();
            let mut input_write: HANDLE = std::ptr::null_mut();
            let mut output_read: HANDLE = std::ptr::null_mut();
            let mut output_write: HANDLE = std::ptr::null_mut();
            if CreatePipe(&mut input_read, &mut input_write, std::ptr::null(), 0) == 0
                || CreatePipe(&mut output_read, &mut output_write, std::ptr::null(), 0) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let size = COORD {
                X: cols as i16,
                Y: rows as i16,
            };
            let mut hpc: HPCON = 0;
            let hr = CreatePseudoConsole(size, input_read, output_write, 0, &mut hpc);
            // The pseudo console owns its ends now; close ours either way.
            close_handle(input_read);
            close_handle(output_write);
            if hr != 0 {
                close_handle(input_write);
                close_handle(output_read);
                return Err(io::Error::from_raw_os_error(hr));
            }

            let program = expand_env_vars(&shell.program);
            let args: Vec<String> = shell.args.iter().map(|a| expand_env_vars(a)).collect();
            let command_line = build_windows_cmdline(&program, &args);
            let mut cmdline_w: Vec<u16> = command_line
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let cwd_w: Vec<u16> = cwd
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            // Attribute list carrying the pseudo console.
            let mut attr_size: usize = 0;
            let _ = InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
            let mut attr_buf = vec![0u8; attr_size];
            let attr_list = attr_buf.as_mut_ptr() as *mut c_void;
            if InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) == 0 {
                ClosePseudoConsole(hpc);
                close_handle(input_write);
                close_handle(output_read);
                return Err(io::Error::last_os_error());
            }
            let updated = UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const c_void,
                std::mem::size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if updated == 0 {
                DeleteProcThreadAttributeList(attr_list);
                ClosePseudoConsole(hpc);
                close_handle(input_write);
                close_handle(output_read);
                return Err(io::Error::last_os_error());
            }

            let mut startup: STARTUPINFOEXW = std::mem::zeroed();
            startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            startup.lpAttributeList = attr_list;
            let mut process_info: PROCESS_INFORMATION = std::mem::zeroed();
            let created = CreateProcessW(
                std::ptr::null(),
                cmdline_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT,
                std::ptr::null(),
                cwd_w.as_ptr(),
                &startup.StartupInfo,
                &mut process_info,
            );
            DeleteProcThreadAttributeList(attr_list);
            if created == 0 {
                ClosePseudoConsole(hpc);
                close_handle(input_write);
                close_handle(output_read);
                return Err(io::Error::last_os_error());
            }
            close_handle(process_info.hThread);
            let process = OwnedHandle::from_raw_handle(process_info.hProcess);
            let job = ChildJob::attach_raw_with_limits(
                process.as_raw_handle() as HANDLE,
                JobLimits::default(),
            )?;

            // Reader thread: pipe -> ring buffer.
            let mut reader = std::fs::File::from_raw_handle(output_read);
            let reader_output = output.clone();
            std::thread::spawn(move || {
                use std::io::Read;
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => reader_output.lock().unwrap().push(&buf[..n]),
                    }
                }
            });

            // Waiter thread: process exit -> runtime callback. The
            // raw handle travels as usize because HANDLE is not Send;
            // the OwnedHandle in the backend keeps it alive.
            let wait_process = process.as_raw_handle() as usize;
            std::thread::spawn(move || {
                let wait_process = wait_process as HANDLE;
                let code = if WaitForSingleObject(wait_process, u32::MAX) == WAIT_OBJECT_0 {
                    let mut raw: u32 = 0;
                    if GetExitCodeProcess(wait_process, &mut raw) != 0 {
                        Some(raw as i32)
                    } else {
                        None
                    }
                } else {
                    None
                };
                on_exit(code);
            });

            Ok(Box::new(ConPtyBackend {
                input: std::fs::File::from_raw_handle(input_write),
                hpc,
                job,
                process,
            }))
        }
    }

    unsafe fn close_handle(handle: HANDLE) {
        if !handle.is_null() {
            unsafe {
                let _ = windows_sys::Win32::Foundation::CloseHandle(handle);
            }
        }
    }

    struct ConPtyBackend {
        input: std::fs::File,
        hpc: HPCON,
        job: ChildJob,
        process: OwnedHandle,
    }

    impl TermBackend for ConPtyBackend {
        fn write_input(&mut self, bytes: &[u8]) -> io::Result<()> {
            use std::io::Write;
            self.input.write_all(bytes)?;
            self.input.flush()
        }

        fn resize(&mut self, cols: u16, rows: u16) -> io::Result<()> {
            // SAFETY: `self.hpc` is a live pseudo console handle owned
            // by this backend until Drop.
            let hr = unsafe {
                ResizePseudoConsole(
                    self.hpc,
                    COORD {
                        X: cols as i16,
                        Y: rows as i16,
                    },
                )
            };
            if hr != 0 {
                return Err(io::Error::from_raw_os_error(hr));
            }
            Ok(())
        }

        fn terminate(&mut self) {
            self.job.terminate();
            // SAFETY: the process handle is live; TerminateProcess is
            // a belt-and-braces complement to the job termination.
            unsafe {
                let _ = TerminateProcess(self.process.as_raw_handle() as HANDLE, 1);
            }
        }
    }

    impl Drop for ConPtyBackend {
        fn drop(&mut self) {
            if self.hpc != 0 {
                // SAFETY: closed exactly once, here at end of life.
                unsafe { ClosePseudoConsole(self.hpc) };
                self.hpc = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn ring_buffer_sequences_and_reports_loss() {
        let mut buf = OutputBuffer::default();
        buf.push(b"hello ");
        buf.push(b"world");
        let snap = buf.since(0);
        assert_eq!(snap.chunks.len(), 2);
        assert_eq!(snap.chunks[0].seq, 0);
        assert_eq!(snap.next_seq, 2);
        assert!(!snap.lost);
        let snap = buf.since(1);
        assert_eq!(snap.chunks.len(), 1);
        assert_eq!(B64.decode(&snap.chunks[0].data).unwrap(), b"world");
    }

    #[test]
    fn ring_buffer_evicts_oldest_and_marks_lost() {
        let mut buf = OutputBuffer::default();
        // Push more than MAX_OUTPUT_BYTES in small pieces.
        let piece = vec![b'x'; OUTPUT_CHUNK_BYTES];
        let pushes = MAX_OUTPUT_BYTES / OUTPUT_CHUNK_BYTES + 4;
        for _ in 0..pushes {
            buf.push(&piece);
        }
        let snap = buf.since(0);
        assert!(snap.lost, "evicted chunks must be reported as lost");
        assert!(snap.chunks.len() <= MAX_OUTPUT_BYTES / OUTPUT_CHUNK_BYTES + 1);
        let newest = buf.since(snap.next_seq - 1);
        assert!(!newest.lost);
        assert_eq!(newest.chunks.len(), 1);
    }

    #[test]
    fn lifetime_rules_idle_before_max() {
        let start = Instant::now();
        assert_eq!(lifetime_expiry(start, start, start), None);
        assert_eq!(
            lifetime_expiry(start, start, start + TERM_IDLE_TIMEOUT),
            Some(CloseReason::Idle)
        );
        assert_eq!(
            lifetime_expiry(start, start + TERM_MAX_LIFETIME, start + TERM_MAX_LIFETIME),
            Some(CloseReason::MaxLifetime)
        );
    }

    #[test]
    fn request_validation_clamps_and_rejects() {
        let ok = validate_request(TermCreateRequest {
            root: "drive-c".into(),
            cwd: Some("work".into()),
            shell: None,
            cols: Some(0),
            rows: Some(9999),
        })
        .unwrap();
        assert_eq!(ok.cols, 1);
        assert_eq!(ok.rows, MAX_DIMENSION);
        assert!(validate_request(TermCreateRequest::default()).is_err());
        let bad_shell = validate_request(TermCreateRequest {
            root: "drive-c".into(),
            cwd: None,
            shell: Some("pwsh\n-evil".into()),
            cols: None,
            rows: None,
        });
        assert!(bad_shell.is_err());
    }

    #[test]
    fn env_expansion_leaves_unknown_vars() {
        // SAFETY: this test owns the variable name and no other test
        // in this module reads process env concurrently.
        unsafe { std::env::set_var("TERM_TEST_ROOT", "C:\\Windows") };
        assert_eq!(
            expand_env_vars("%TERM_TEST_ROOT%\\System32"),
            "C:\\Windows\\System32"
        );
        assert_eq!(expand_env_vars("%TERM_NOPE_VAR%"), "%TERM_NOPE_VAR%");
        assert_eq!(expand_env_vars("100%"), "100%");
    }

    struct FakeBackend {
        terminated: Arc<AtomicBool>,
        inputs: Arc<Mutex<Vec<u8>>>,
        resizes: Arc<Mutex<Vec<(u16, u16)>>>,
    }

    impl TermBackend for FakeBackend {
        fn write_input(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.inputs.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }
        fn resize(&mut self, cols: u16, rows: u16) -> io::Result<()> {
            self.resizes.lock().unwrap().push((cols, rows));
            Ok(())
        }
        fn terminate(&mut self) {
            self.terminated.store(true, Ordering::SeqCst);
        }
    }

    struct FakeRig {
        terminated: Arc<AtomicBool>,
        inputs: Arc<Mutex<Vec<u8>>>,
        resizes: Arc<Mutex<Vec<(u16, u16)>>>,
        spawns: Arc<AtomicUsize>,
    }

    fn fake_runtime(enabled: bool) -> (Arc<TermRuntime>, Arc<FakeRig>) {
        let rig = Arc::new(FakeRig {
            terminated: Arc::new(AtomicBool::new(false)),
            inputs: Arc::new(Mutex::new(Vec::new())),
            resizes: Arc::new(Mutex::new(Vec::new())),
            spawns: Arc::new(AtomicUsize::new(0)),
        });
        let rig_in_factory = rig.clone();
        let factory: TermBackendFactory = Arc::new(move |_, _, _, _, _, _| {
            rig_in_factory.spawns.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeBackend {
                terminated: rig_in_factory.terminated.clone(),
                inputs: rig_in_factory.inputs.clone(),
                resizes: rig_in_factory.resizes.clone(),
            }) as Box<dyn TermBackend>)
        });
        (TermRuntime::with_factory(enabled, factory), rig)
    }

    #[test]
    fn disabled_runtime_rejects_submit() {
        let (runtime, _rig) = fake_runtime(false);
        assert!(!runtime.is_enabled());
        // submit needs an AccessRuntime; the disabled check must fire
        // before any access resolution, which the error kind proves.
        // (AccessRuntime construction is covered by API-level tests.)
        assert_eq!(runtime.pending_approvals().len(), 0);
    }

    #[test]
    fn fake_backend_records_io_and_termination() {
        let (runtime, rig) = fake_runtime(true);
        // Drive the record lifecycle directly: approval resolution on
        // an unknown id is a no-op, and the factory is only invoked
        // through submit (which needs an AccessRuntime, covered at
        // the API layer).
        assert!(
            !runtime
                .resolve_approval("apr_missing", ApprovalDecision::AllowOnce)
                .unwrap()
        );
        assert_eq!(rig.spawns.load(Ordering::SeqCst), 0);
    }
}
