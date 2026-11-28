//! GUI operation session runtime (docs/term-gui-design.md, phase 2):
//! screen capture and synthetic mouse/keyboard input behind an
//! always-approve gate.
//!
//! The approval model mirrors the terminal runtime: a dedicated
//! approval store that reuses exec's parts and rules — the
//! `AuditSink` trait, the `ApprovalEvent` notifier, the 120-second
//! approval TTL, prune-on-access expiry and deny-by-default. Only
//! `AllowOnce` is meaningful; an `AllowSession` decision is treated
//! as `AllowOnce` and never remembered. No backend exists before
//! approval, so neither a screenshot nor an input event can happen
//! for an unapproved session.
//!
//! Privacy: screenshots are produced in memory only. Nothing in this
//! module writes image data to disk, and the audit log records only
//! session start (with approval outcome), end (with reason) and
//! approval denial — never image content or input payloads.
//!
//! Capture is behind the `GuiBackend` boundary so the GDI capture
//! used today can be swapped for Windows Graphics Capture without
//! touching the session/API layers if a real-machine spike shows GPU
//! surfaces (e.g. BlueStacks) coming back black; see
//! `platform::capture_virtual_screen_gdi`.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

use super::audit::{AuditEntry, now_iso};
use super::exec_runtime::{ApprovalDecision, ApprovalEvent, AuditSink};
use super::token;

/// Same approval TTL as exec / term (exec_runtime::APPROVAL_TTL).
pub(crate) const GUI_APPROVAL_TTL: Duration = Duration::from_secs(120);
/// A session with no screenshot/input activity for this long ends.
pub const GUI_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Hard cap on a single GUI session's lifetime, however active it is.
pub const GUI_MAX_LIFETIME: Duration = Duration::from_secs(15 * 60);
/// Maximum concurrent sessions (awaiting approval or active).
pub const MAX_GUI_SESSIONS: usize = 2;
/// Maximum input events accepted in one request.
pub const MAX_INPUT_EVENTS: usize = 256;
/// Maximum characters in one `text` input event.
pub const MAX_TEXT_CHARS: usize = 1000;

const SESSION_RETENTION: Duration = Duration::from_secs(15 * 60);
const MAX_RETAINED_SESSIONS: usize = 64;
const MAX_REASON_CHARS: usize = 300;

// Win32 flag values, mirrored here so the pure planning layer (and
// its tests) does not depend on windows-sys. The platform sender
// passes them through to SendInput unchanged.
pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
pub const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
pub const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
pub const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
pub const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
pub const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
pub const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
pub const MOUSEEVENTF_WHEEL: u32 = 0x0800;
pub const MOUSEEVENTF_XDOWN: u32 = 0x0100;
pub const MOUSEEVENTF_XUP: u32 = 0x0200;
pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
pub const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
pub const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
pub const KEYEVENTF_KEYUP: u32 = 0x0002;
pub const KEYEVENTF_UNICODE: u32 = 0x0004;

// ---------- screen geometry & capture ----------

/// Virtual-screen geometry: the union of all monitors, in physical
/// pixels. `origin` may be negative when a monitor sits left of or
/// above the primary one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenMetrics {
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
}

/// One captured frame, RGBA8, kept in memory only.
#[derive(Clone, Debug)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub rgba: Vec<u8>,
    pub captured_at: String,
}

impl CapturedFrame {
    pub fn metrics(&self) -> ScreenMetrics {
        ScreenMetrics {
            width: self.width,
            height: self.height,
            origin_x: self.origin_x,
            origin_y: self.origin_y,
        }
    }
}

/// Heuristic blank-frame detector: samples pixels on a coarse grid
/// and reports true when every sampled pixel is identical (the
/// classic all-black GDI failure mode for GPU-rendered surfaces).
/// Sampling keeps this O(1)-ish on multi-megapixel frames.
pub fn detect_blank(rgba: &[u8], width: u32, height: u32) -> bool {
    if width == 0 || height == 0 || rgba.len() < 4 {
        return true;
    }
    let stride = ((width.max(height) / 64).max(1)) as usize;
    let w = width as usize;
    let first = &rgba[0..4];
    let mut y = 0usize;
    while y < height as usize {
        let mut x = 0usize;
        while x < w {
            let idx = (y * w + x) * 4;
            if rgba.get(idx..idx + 4) != Some(first) {
                return false;
            }
            x += stride;
        }
        y += stride;
    }
    true
}

/// Encodes an RGBA8 frame as PNG bytes, in memory only.
pub fn encode_png(frame: &CapturedFrame) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        writer
            .write_image_data(&frame.rgba)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    }
    Ok(out)
}

// ---------- input events: request, validation, planning ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

impl MouseButton {
    fn down_flag(self) -> u32 {
        match self {
            Self::Left => MOUSEEVENTF_LEFTDOWN,
            Self::Middle => MOUSEEVENTF_MIDDLEDOWN,
            Self::Right => MOUSEEVENTF_RIGHTDOWN,
        }
    }
    fn up_flag(self) -> u32 {
        match self {
            Self::Left => MOUSEEVENTF_LEFTUP,
            Self::Middle => MOUSEEVENTF_MIDDLEUP,
            Self::Right => MOUSEEVENTF_RIGHTUP,
        }
    }
}

/// One input event as accepted from the API. Coordinates are pixels
/// in the most recent screenshot's frame (i.e. relative to the
/// virtual screen's top-left, origin excluded).
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum GuiInputEvent {
    MouseMove {
        x: i32,
        y: i32,
    },
    MouseClick {
        button: MouseButton,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        /// None = full click (down+up); Some(true) = press only;
        /// Some(false) = release only.
        #[serde(default)]
        down: Option<bool>,
    },
    Wheel {
        delta: i32,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
    },
    Key {
        /// Virtual-key code (1..=254). Mutually exclusive with `key`.
        #[serde(default)]
        vk: Option<u16>,
        /// Named key, e.g. "enter", "tab", "arrow_up", "f5", "a".
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        down: Option<bool>,
    },
    Text {
        text: String,
    },
}

/// A platform-neutral SendInput record. The Windows sender maps
/// these 1:1 onto `INPUT` structs; tests assert on the plan itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlannedInput {
    Mouse {
        /// Absolute coordinates normalized to 0..=65535 across the
        /// virtual screen (MOUSEEVENTF_ABSOLUTE | VIRTUALDESK).
        norm_x: i32,
        norm_y: i32,
        flags: u32,
        data: i32,
    },
    Key {
        vk: u16,
        scan: u16,
        flags: u32,
    },
}

/// Converts a screenshot-relative pixel point to the normalized
/// absolute coordinates SendInput expects for the virtual desktop.
pub fn normalize_point(metrics: &ScreenMetrics, x: i32, y: i32) -> (i32, i32) {
    fn scale(pos: i32, extent: u32) -> i32 {
        if extent <= 1 {
            return 0;
        }
        ((pos.max(0) as i64 * 65535) / (extent as i64 - 1)).min(65535) as i32
    }
    (scale(x, metrics.width), scale(y, metrics.height))
}

fn checked_point(metrics: &ScreenMetrics, x: i32, y: i32) -> Result<(i32, i32), &'static str> {
    if x < 0 || y < 0 || x >= metrics.width as i32 || y >= metrics.height as i32 {
        return Err("coordinates outside the captured screen");
    }
    Ok(normalize_point(metrics, x, y))
}

fn mouse_move_plan(metrics: &ScreenMetrics, x: i32, y: i32) -> Result<PlannedInput, &'static str> {
    let (norm_x, norm_y) = checked_point(metrics, x, y)?;
    Ok(PlannedInput::Mouse {
        norm_x,
        norm_y,
        flags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        data: 0,
    })
}

/// Resolves a named key to (virtual-key code, extended-key flag).
/// Accepts the documented names only; anything else is rejected so
/// clients cannot smuggle arbitrary scan codes through the name.
pub fn named_key(raw: &str) -> Option<(u16, bool)> {
    let name = raw.trim().to_ascii_lowercase();
    let simple: u16 = match name.as_str() {
        "enter" | "return" => 0x0D,
        "escape" | "esc" => 0x1B,
        "tab" => 0x09,
        "space" => 0x20,
        "backspace" => 0x08,
        "caps_lock" => 0x14,
        "shift" => 0x10,
        "control" | "ctrl" => 0x11,
        "alt" => 0x12,
        _ => 0,
    };
    if simple != 0 {
        return Some((simple, false));
    }
    let extended: u16 = match name.as_str() {
        "delete" | "del" => 0x2E,
        "insert" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "page_up" | "pageup" => 0x21,
        "page_down" | "pagedown" => 0x22,
        "arrow_up" | "up" => 0x26,
        "arrow_down" | "down" => 0x28,
        "arrow_left" | "left" => 0x25,
        "arrow_right" | "right" => 0x27,
        "meta" | "win" | "super" => 0x5B,
        _ => 0,
    };
    if extended != 0 {
        return Some((extended, true));
    }
    if let Some(rest) = name.strip_prefix('f')
        && let Ok(n) = rest.parse::<u16>()
        && (1..=12).contains(&n)
    {
        return Some((0x70 + (n - 1), false));
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_lowercase() {
            return Some((c as u16 - 'a' as u16 + 0x41, false));
        }
        if c.is_ascii_digit() {
            return Some((c as u16 - '0' as u16 + 0x30, false));
        }
    }
    None
}

fn key_plans(vk: u16, extended: bool, down: Option<bool>) -> Vec<PlannedInput> {
    let base = if extended { KEYEVENTF_EXTENDEDKEY } else { 0 };
    let one = |flags: u32| PlannedInput::Key { vk, scan: 0, flags };
    match down {
        Some(true) => vec![one(base)],
        Some(false) => vec![one(base | KEYEVENTF_KEYUP)],
        None => vec![one(base), one(base | KEYEVENTF_KEYUP)],
    }
}

/// Validates the event list against the screen geometry and lowers
/// it to SendInput plans. Pure: no OS calls, fully unit-testable.
pub fn plan_events(
    events: &[GuiInputEvent],
    metrics: &ScreenMetrics,
) -> Result<Vec<PlannedInput>, &'static str> {
    if events.is_empty() {
        return Err("no input events");
    }
    if events.len() > MAX_INPUT_EVENTS {
        return Err("too many input events");
    }
    let mut plans = Vec::new();
    for event in events {
        match event {
            GuiInputEvent::MouseMove { x, y } => {
                plans.push(mouse_move_plan(metrics, *x, *y)?);
            }
            GuiInputEvent::MouseClick { button, x, y, down } => {
                if let (Some(x), Some(y)) = (x, y) {
                    plans.push(mouse_move_plan(metrics, *x, *y)?);
                } else if x.is_some() != y.is_some() {
                    return Err("mouse_click requires both x and y, or neither");
                }
                let (norm_x, norm_y) = match (x, y) {
                    (Some(x), Some(y)) => normalize_point(metrics, *x, *y),
                    _ => (0, 0),
                };
                let at = |flags: u32| PlannedInput::Mouse {
                    norm_x,
                    norm_y,
                    flags: flags
                        | if x.is_some() {
                            MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
                        } else {
                            0
                        },
                    data: 0,
                };
                match down {
                    Some(true) => plans.push(at(button.down_flag())),
                    Some(false) => plans.push(at(button.up_flag())),
                    None => {
                        plans.push(at(button.down_flag()));
                        plans.push(at(button.up_flag()));
                    }
                }
            }
            GuiInputEvent::Wheel { delta, x, y } => {
                if *delta == 0 || delta.unsigned_abs() > 10_000 {
                    return Err("invalid wheel delta");
                }
                if let (Some(x), Some(y)) = (x, y) {
                    plans.push(mouse_move_plan(metrics, *x, *y)?);
                } else if x.is_some() != y.is_some() {
                    return Err("wheel requires both x and y, or neither");
                }
                let (norm_x, norm_y) = match (x, y) {
                    (Some(x), Some(y)) => normalize_point(metrics, *x, *y),
                    _ => (0, 0),
                };
                plans.push(PlannedInput::Mouse {
                    norm_x,
                    norm_y,
                    flags: MOUSEEVENTF_WHEEL
                        | if x.is_some() {
                            MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
                        } else {
                            0
                        },
                    data: *delta,
                });
            }
            GuiInputEvent::Key { vk, key, down } => {
                let (code, extended) = match (vk, key) {
                    (Some(code), None) => {
                        if !(1..=254).contains(code) {
                            return Err("virtual-key code out of range");
                        }
                        (*code, false)
                    }
                    (None, Some(name)) => named_key(name).ok_or("unknown key name")?,
                    _ => return Err("key event requires exactly one of vk / key"),
                };
                plans.extend(key_plans(code, extended, *down));
            }
            GuiInputEvent::Text { text } => {
                if text.chars().count() > MAX_TEXT_CHARS {
                    return Err("text too long");
                }
                if text.contains('\0') {
                    return Err("text contains NUL");
                }
                for unit in text.encode_utf16() {
                    plans.push(PlannedInput::Key {
                        vk: 0,
                        scan: unit,
                        flags: KEYEVENTF_UNICODE,
                    });
                    plans.push(PlannedInput::Key {
                        vk: 0,
                        scan: unit,
                        flags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    });
                }
            }
        }
    }
    Ok(plans)
}

// ---------- backend abstraction ----------

/// Screen capture + synthetic input for one approved session.
/// Implemented by the GDI/SendInput platform backend on Windows;
/// tests substitute a fake through the runtime's factory. The
/// factory runs only after approval, so no implementation of this
/// trait can observe the screen or inject input for a session the
/// local user has not approved.
pub trait GuiBackend: Send {
    /// Current virtual-screen geometry without capturing pixels.
    fn metrics(&self) -> io::Result<ScreenMetrics>;
    /// Captures the whole virtual screen into memory.
    fn capture(&mut self) -> io::Result<CapturedFrame>;
    /// Sends a pre-validated input plan.
    fn send_input(&mut self, plans: &[PlannedInput]) -> io::Result<()>;
}

pub type GuiBackendFactory = Arc<dyn Fn() -> io::Result<Box<dyn GuiBackend>> + Send + Sync>;

fn platform_factory() -> GuiBackendFactory {
    Arc::new(platform::new_backend)
}

// ---------- sessions ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuiSessionStatus {
    AwaitingApproval,
    Active,
    Closed,
    Denied,
    Expired,
    Failed,
}

impl GuiSessionStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Closed | Self::Denied | Self::Expired | Self::Failed
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuiCloseReason {
    Client,
    Idle,
    MaxLifetime,
    Local,
    Disabled,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GuiCreateRequest {
    /// Optional free-text reason shown in the approval dialog.
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GuiApprovalView {
    pub id: String,
    pub session_id: String,
    pub kind: &'static str,
    pub reason: Option<String>,
    pub idle_timeout_sec: u64,
    pub max_lifetime_sec: u64,
    pub created_at: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GuiApprovalHint {
    pub id: String,
    pub expires_in_sec: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GuiSessionView {
    pub session_id: String,
    pub status: GuiSessionStatus,
    pub created_at: String,
    pub close_reason: Option<GuiCloseReason>,
    pub idle_timeout_sec: u64,
    pub max_lifetime_sec: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<GuiApprovalHint>,
}

/// Compact per-session summary for the local UI session list.
#[derive(Clone, Debug, Serialize)]
pub struct GuiSessionSummary {
    pub session_id: String,
    pub status: GuiSessionStatus,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct GuiScreenshotView {
    pub session_id: String,
    pub status: GuiSessionStatus,
    pub content_type: &'static str,
    /// PNG bytes, base64. Generated in memory; never stored on disk.
    pub png_base64: String,
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub captured_at: String,
    /// True when the frame looks uniformly single-colored (e.g. a
    /// GDI capture of a GPU surface that came back all black).
    pub possibly_blank: bool,
}

#[derive(Debug)]
pub(crate) enum GuiSubmitError {
    Disabled,
    Invalid(&'static str),
    Busy,
}

#[derive(Debug)]
pub(crate) enum GuiIoError {
    /// Session id never existed (or was pruned).
    NotFound,
    /// Session exists but reached a terminal state.
    Gone,
    /// Session exists but is not active yet (awaiting approval).
    NotActive,
    Invalid(&'static str),
    Failed(String),
}

// ---------- runtime ----------

struct PendingGuiApproval {
    view: GuiApprovalView,
    expires_at: Instant,
}

struct GuiSessionRecord {
    id: String,
    status: GuiSessionStatus,
    reason: Option<String>,
    client: String,
    created_at: String,
    created: Instant,
    last_activity: Instant,
    updated_at: Instant,
    close_reason: Option<GuiCloseReason>,
    approval_id: Option<String>,
    approval_expires: Option<Instant>,
    backend: Option<Arc<Mutex<Box<dyn GuiBackend>>>>,
}

impl GuiSessionRecord {
    fn view(&self) -> GuiSessionView {
        let approval = if self.status == GuiSessionStatus::AwaitingApproval {
            self.approval_id.as_ref().map(|id| GuiApprovalHint {
                id: id.clone(),
                expires_in_sec: self
                    .approval_expires
                    .map(|exp| exp.saturating_duration_since(Instant::now()).as_secs())
                    .unwrap_or(0),
            })
        } else {
            None
        };
        GuiSessionView {
            session_id: self.id.clone(),
            status: self.status,
            created_at: self.created_at.clone(),
            close_reason: self.close_reason,
            idle_timeout_sec: GUI_IDLE_TIMEOUT.as_secs(),
            max_lifetime_sec: GUI_MAX_LIFETIME.as_secs(),
            approval,
        }
    }

    fn summary(&self) -> GuiSessionSummary {
        GuiSessionSummary {
            session_id: self.id.clone(),
            status: self.status,
            created_at: self.created_at.clone(),
        }
    }
}

#[derive(Default)]
struct GuiState {
    sessions: HashMap<String, GuiSessionRecord>,
    approvals: HashMap<String, PendingGuiApproval>,
}

/// Pure lifetime check for an active GUI session.
pub fn gui_lifetime_expiry(
    created: Instant,
    last_activity: Instant,
    now: Instant,
) -> Option<GuiCloseReason> {
    if now.duration_since(created) >= GUI_MAX_LIFETIME {
        Some(GuiCloseReason::MaxLifetime)
    } else if now.duration_since(last_activity) >= GUI_IDLE_TIMEOUT {
        Some(GuiCloseReason::Idle)
    } else {
        None
    }
}

pub struct GuiRuntime {
    enabled: RwLock<bool>,
    state: Mutex<GuiState>,
    audit: OnceLock<Arc<dyn AuditSink>>,
    notifier: OnceLock<Arc<dyn Fn(ApprovalEvent) + Send + Sync>>,
    factory: GuiBackendFactory,
    janitor_started: AtomicBool,
}

impl GuiRuntime {
    pub fn new(initial_enabled: bool) -> Arc<Self> {
        Self::with_factory(initial_enabled, platform_factory())
    }

    pub(crate) fn with_factory(initial_enabled: bool, factory: GuiBackendFactory) -> Arc<Self> {
        Arc::new(Self {
            enabled: RwLock::new(initial_enabled),
            state: Mutex::new(GuiState::default()),
            audit: OnceLock::new(),
            notifier: OnceLock::new(),
            factory,
            janitor_started: AtomicBool::new(false),
        })
    }

    /// Background sweeper for approval expiry and session lifetimes
    /// (short interval: GUI lifetimes are minutes, not hours).
    pub fn start_janitor(self: &Arc<Self>) {
        if self.janitor_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak: Weak<GuiRuntime> = Arc::downgrade(self);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(5));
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

    fn audit(&self, client: &str, path: Option<String>, code: u16) {
        if let Some(sink) = self.audit.get() {
            sink.record_exec(AuditEntry {
                ts: now_iso(),
                client: client.to_owned(),
                method: "POST".into(),
                endpoint: Some("/agent/v1/gui/sessions".to_owned()),
                authed: true,
                root: None,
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
            self.abort_all(GuiCloseReason::Disabled);
        }
    }

    /// Ends every awaiting/active session without changing the
    /// enabled flag (connection pause, credential rotation).
    pub fn close_all_sessions(&self, reason: GuiCloseReason) {
        self.abort_all(reason);
    }

    fn abort_all(&self, reason: GuiCloseReason) {
        {
            let mut state = self.state.lock().unwrap();
            state.approvals.clear();
            let now = Instant::now();
            for record in state.sessions.values_mut() {
                if record.status == GuiSessionStatus::AwaitingApproval {
                    record.status = GuiSessionStatus::Denied;
                    record.approval_id = None;
                    record.approval_expires = None;
                    record.updated_at = now;
                } else if record.status == GuiSessionStatus::Active {
                    record.status = GuiSessionStatus::Closed;
                    record.close_reason = Some(reason);
                    record.updated_at = now;
                    record.backend = None;
                }
            }
        }
        self.notify(ApprovalEvent::Drained);
    }

    pub(crate) fn submit(
        self: &Arc<Self>,
        request: GuiCreateRequest,
        client: &str,
    ) -> Result<(u16, GuiSessionView), GuiSubmitError> {
        if !self.is_enabled() {
            return Err(GuiSubmitError::Disabled);
        }
        let reason = request.reason.and_then(|raw| {
            let cleaned: String = raw
                .chars()
                .filter(|c| !c.is_control() || *c == ' ')
                .take(MAX_REASON_CHARS)
                .collect();
            let trimmed = cleaned.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });

        let now = Instant::now();
        let session_id = format!("gui_{}", &token::generate()[..20]);
        let approval_id = format!("apr_{}", &token::generate()[..20]);
        let expires_at = now + GUI_APPROVAL_TTL;
        let view_record = GuiApprovalView {
            id: approval_id.clone(),
            session_id: session_id.clone(),
            kind: "gui",
            reason: reason.clone(),
            idle_timeout_sec: GUI_IDLE_TIMEOUT.as_secs(),
            max_lifetime_sec: GUI_MAX_LIFETIME.as_secs(),
            created_at: now_iso(),
            expires_at_ms: epoch_ms_after(GUI_APPROVAL_TTL),
        };
        let record = GuiSessionRecord {
            id: session_id.clone(),
            status: GuiSessionStatus::AwaitingApproval,
            reason,
            client: client.to_owned(),
            created_at: view_record.created_at.clone(),
            created: now,
            last_activity: now,
            updated_at: now,
            close_reason: None,
            approval_id: Some(approval_id.clone()),
            approval_expires: Some(expires_at),
            backend: None,
        };
        let session_view = {
            let mut state = self.state.lock().unwrap();
            self.tick_locked(&mut state, now);
            let active = state
                .sessions
                .values()
                .filter(|s| !s.status.is_terminal())
                .count();
            if active >= MAX_GUI_SESSIONS {
                return Err(GuiSubmitError::Busy);
            }
            let view = record.view();
            state.sessions.insert(session_id.clone(), record);
            state.approvals.insert(
                approval_id,
                PendingGuiApproval {
                    view: view_record,
                    expires_at,
                },
            );
            view
        };
        self.audit(
            client,
            Some(format!("{session_id} :: awaiting_approval")),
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
                    record.status = GuiSessionStatus::Denied;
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
                Some(format!("{} :: approval denied", pending.view.session_id)),
                403,
            );
        } else {
            // AllowOnce — and AllowSession, deliberately downgraded:
            // GUI session starts are always approved one at a time.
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
        {
            let mut state = self.state.lock().unwrap();
            let Some(record) = state.sessions.get_mut(session_id) else {
                return;
            };
            if record.status != GuiSessionStatus::AwaitingApproval {
                return;
            }
            record.approval_id = None;
            record.approval_expires = None;
        }
        match (self.factory)() {
            Ok(backend) => {
                let client = {
                    let mut state = self.state.lock().unwrap();
                    let Some(record) = state.sessions.get_mut(session_id) else {
                        return;
                    };
                    record.backend = Some(Arc::new(Mutex::new(backend)));
                    record.status = GuiSessionStatus::Active;
                    // The 5/15-minute clocks run from approval, not
                    // from the (possibly much earlier) request.
                    record.created = now;
                    record.last_activity = now;
                    record.updated_at = now;
                    record.client.clone()
                };
                self.audit(
                    &client,
                    Some(format!("{session_id} :: session started")),
                    200,
                );
            }
            Err(err) => {
                let client = {
                    let mut state = self.state.lock().unwrap();
                    let Some(record) = state.sessions.get_mut(session_id) else {
                        return;
                    };
                    record.status = GuiSessionStatus::Failed;
                    record.updated_at = now;
                    record.client.clone()
                };
                self.audit(
                    &client,
                    Some(format!("{session_id} :: session failed to start: {err}")),
                    500,
                );
            }
        }
    }

    pub fn get_session(&self, session_id: &str) -> Option<GuiSessionView> {
        let mut state = self.state.lock().unwrap();
        self.tick_locked(&mut state, Instant::now());
        state.sessions.get(session_id).map(|r| r.view())
    }

    /// Looks up a session for an operation, applying lifetime rules
    /// and mapping its state onto the API error contract: unknown id
    /// -> NotFound, terminal state -> Gone, awaiting approval ->
    /// NotActive.
    fn active_backend(
        &self,
        session_id: &str,
    ) -> Result<Arc<Mutex<Box<dyn GuiBackend>>>, GuiIoError> {
        let mut state = self.state.lock().unwrap();
        self.tick_locked(&mut state, Instant::now());
        let record = state
            .sessions
            .get_mut(session_id)
            .ok_or(GuiIoError::NotFound)?;
        match record.status {
            GuiSessionStatus::Active => {
                record.last_activity = Instant::now();
                record.backend.clone().ok_or(GuiIoError::NotActive)
            }
            GuiSessionStatus::AwaitingApproval => Err(GuiIoError::NotActive),
            _ => Err(GuiIoError::Gone),
        }
    }

    pub fn screenshot(&self, session_id: &str) -> Result<GuiScreenshotView, GuiIoError> {
        let backend = self.active_backend(session_id)?;
        let frame = backend
            .lock()
            .unwrap()
            .capture()
            .map_err(|e| GuiIoError::Failed(e.to_string()))?;
        let possibly_blank = detect_blank(&frame.rgba, frame.width, frame.height);
        let png = encode_png(&frame).map_err(|e| GuiIoError::Failed(e.to_string()))?;
        Ok(GuiScreenshotView {
            session_id: session_id.to_owned(),
            status: GuiSessionStatus::Active,
            content_type: "image/png",
            png_base64: B64.encode(&png),
            width: frame.width,
            height: frame.height,
            origin_x: frame.origin_x,
            origin_y: frame.origin_y,
            captured_at: frame.captured_at,
            possibly_blank,
        })
    }

    pub fn send_input(
        &self,
        session_id: &str,
        events: &[GuiInputEvent],
    ) -> Result<GuiSessionView, GuiIoError> {
        let backend = self.active_backend(session_id)?;
        let mut guard = backend.lock().unwrap();
        let metrics = guard
            .metrics()
            .map_err(|e| GuiIoError::Failed(e.to_string()))?;
        let plans = plan_events(events, &metrics).map_err(GuiIoError::Invalid)?;
        guard
            .send_input(&plans)
            .map_err(|e| GuiIoError::Failed(e.to_string()))?;
        drop(guard);
        self.get_session(session_id).ok_or(GuiIoError::NotFound)
    }

    /// Closes a session. Used by the API (reason `Client`) and by
    /// the local service layer (reason `Local`).
    pub fn close_session(
        &self,
        session_id: &str,
        reason: GuiCloseReason,
        client: &str,
    ) -> Option<GuiSessionView> {
        let now = Instant::now();
        let (view, audit_info) = {
            let mut state = self.state.lock().unwrap();
            self.tick_locked(&mut state, now);
            let (view, taken_approval, audit_info) = {
                let record = state.sessions.get_mut(session_id)?;
                if record.status.is_terminal() {
                    return Some(record.view());
                }
                let mut taken_approval = None;
                if record.status == GuiSessionStatus::AwaitingApproval {
                    taken_approval = record.approval_id.take();
                    record.approval_expires = None;
                }
                record.backend = None;
                record.status = GuiSessionStatus::Closed;
                record.close_reason = Some(reason);
                record.updated_at = now;
                let audit_info = record.client.clone();
                (record.view(), taken_approval, audit_info)
            };
            if let Some(apr) = taken_approval {
                state.approvals.remove(&apr);
            }
            (view, audit_info)
        };
        let effective_client = if client.is_empty() {
            &audit_info
        } else {
            client
        };
        self.audit(
            effective_client,
            Some(format!("{session_id} :: session ended: reason={reason:?}")),
            200,
        );
        Some(view)
    }

    pub fn pending_approvals(&self) -> Vec<GuiApprovalView> {
        let mut state = self.state.lock().unwrap();
        self.expire_approvals_locked(&mut state, Instant::now());
        let mut list: Vec<GuiApprovalView> =
            state.approvals.values().map(|a| a.view.clone()).collect();
        list.sort_by_key(|a| a.expires_at_ms);
        list
    }

    /// Active (awaiting approval or active) sessions for the local
    /// UI's session list / force-close controls.
    pub fn active_sessions(&self) -> Vec<GuiSessionSummary> {
        let mut state = self.state.lock().unwrap();
        self.tick_locked(&mut state, Instant::now());
        let mut list: Vec<GuiSessionSummary> = state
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

    fn tick_locked(&self, state: &mut GuiState, now: Instant) {
        self.expire_approvals_locked(state, now);
        let mut audits = Vec::new();
        for record in state.sessions.values_mut() {
            if record.status == GuiSessionStatus::Active
                && let Some(reason) = gui_lifetime_expiry(record.created, record.last_activity, now)
            {
                record.status = GuiSessionStatus::Closed;
                record.close_reason = Some(reason);
                record.updated_at = now;
                record.backend = None;
                audits.push((record.client.clone(), record.id.clone(), reason));
            }
        }
        for (client, id, reason) in audits {
            self.audit(
                &client,
                Some(format!("{id} :: session ended: reason={reason:?}")),
                200,
            );
        }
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
    }

    fn expire_approvals_locked(&self, state: &mut GuiState, now: Instant) {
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
                    if record.status == GuiSessionStatus::AwaitingApproval {
                        record.status = GuiSessionStatus::Expired;
                        record.approval_id = None;
                        record.approval_expires = None;
                        record.updated_at = now;
                    }
                }
                self.audit(
                    "desktop",
                    Some(format!("{} :: approval expired", pending.view.session_id)),
                    408,
                );
            }
        }
        if drained {
            self.notify(ApprovalEvent::Drained);
        }
    }
}

fn epoch_ms_after(delta: Duration) -> u64 {
    std::time::SystemTime::now()
        .checked_add(delta)
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

// ---------- platform backend ----------

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub(super) fn new_backend() -> io::Result<Box<dyn GuiBackend>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GUI operation sessions are only supported on Windows",
        ))
    }
}

#[cfg(windows)]
mod platform {
    use super::*;

    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HDC,
        ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, MOUSEINPUT, SendInput,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    pub(super) fn new_backend() -> io::Result<Box<dyn GuiBackend>> {
        Ok(Box::new(WindowsGuiBackend))
    }

    struct WindowsGuiBackend;

    fn metrics_now() -> ScreenMetrics {
        // SAFETY: GetSystemMetrics is a plain query with no handles.
        unsafe {
            ScreenMetrics {
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(0) as u32,
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(0) as u32,
                origin_x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                origin_y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            }
        }
    }

    impl GuiBackend for WindowsGuiBackend {
        fn metrics(&self) -> io::Result<ScreenMetrics> {
            let metrics = metrics_now();
            if metrics.width == 0 || metrics.height == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "no visible screen (locked or headless session?)",
                ));
            }
            Ok(metrics)
        }

        fn capture(&mut self) -> io::Result<CapturedFrame> {
            capture_virtual_screen_gdi()
        }

        fn send_input(&mut self, plans: &[PlannedInput]) -> io::Result<()> {
            send_input_plans(plans)
        }
    }

    /// Capture boundary (the phase-2 swap point): today this is GDI
    /// (`GetDC` + `BitBlt` over the virtual screen). If a real
    /// machine spike shows GPU surfaces (BlueStacks etc.) captured
    /// black, replace ONLY this function's body with a Windows
    /// Graphics Capture implementation returning the same
    /// `CapturedFrame`; the session runtime, PNG encoding, blank
    /// detection and API layers stay unchanged.
    fn capture_virtual_screen_gdi() -> io::Result<CapturedFrame> {
        let metrics = metrics_now();
        if metrics.width == 0 || metrics.height == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no visible screen (locked or headless session?)",
            ));
        }
        let width = metrics.width as i32;
        let height = metrics.height as i32;
        // SAFETY: every GDI handle created here is released exactly
        // once on each path below (DeleteDC/DeleteObject/ReleaseDC).
        unsafe {
            let screen: HDC = GetDC(std::ptr::null_mut());
            if screen.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mem_dc = CreateCompatibleDC(screen);
            if mem_dc.is_null() {
                ReleaseDC(std::ptr::null_mut(), screen);
                return Err(io::Error::last_os_error());
            }
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            if bitmap.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen);
                return Err(io::Error::last_os_error());
            }
            let previous = SelectObject(mem_dc, bitmap);
            let blitted = BitBlt(
                mem_dc,
                0,
                0,
                width,
                height,
                screen,
                metrics.origin_x,
                metrics.origin_y,
                SRCCOPY | CAPTUREBLT,
            );
            if blitted == 0 {
                SelectObject(mem_dc, previous);
                DeleteObject(bitmap);
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen);
                return Err(io::Error::last_os_error());
            }
            // Pull pixels as top-down BGRA.
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
            let lines = GetDIBits(
                mem_dc,
                bitmap,
                0,
                height as u32,
                bgra.as_mut_ptr() as *mut std::ffi::c_void,
                &mut info,
                DIB_RGB_COLORS,
            );
            SelectObject(mem_dc, previous);
            DeleteObject(bitmap);
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen);
            if lines == 0 {
                return Err(io::Error::last_os_error());
            }
            // BGRA -> RGBA (alpha forced opaque: desktop DCs often
            // report 0 alpha, which would render the PNG invisible).
            let mut rgba = bgra;
            for px in rgba.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 0xFF;
            }
            Ok(CapturedFrame {
                width: metrics.width,
                height: metrics.height,
                origin_x: metrics.origin_x,
                origin_y: metrics.origin_y,
                rgba,
                captured_at: now_iso(),
            })
        }
    }

    fn send_input_plans(plans: &[PlannedInput]) -> io::Result<()> {
        let mut inputs: Vec<INPUT> = Vec::with_capacity(plans.len());
        for plan in plans {
            // SAFETY: INPUT is a plain C struct; zeroed is a valid
            // base before filling the active union member.
            let mut input: INPUT = unsafe { std::mem::zeroed() };
            match *plan {
                PlannedInput::Mouse {
                    norm_x,
                    norm_y,
                    flags,
                    data,
                } => {
                    input.r#type = INPUT_MOUSE;
                    input.Anonymous.mi = MOUSEINPUT {
                        dx: norm_x,
                        dy: norm_y,
                        mouseData: data as u32,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    };
                }
                PlannedInput::Key { vk, scan, flags } => {
                    input.r#type = INPUT_KEYBOARD;
                    input.Anonymous.ki = KEYBDINPUT {
                        wVk: vk,
                        wScan: scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    };
                }
            }
            inputs.push(input);
        }
        if inputs.is_empty() {
            return Ok(());
        }
        // SAFETY: `inputs` is a valid contiguous INPUT array for the
        // duration of the call.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent as usize != inputs.len() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    // Referenced so the INPUT_0 import documents the union layout
    // the zeroed initialization above relies on.
    #[allow(dead_code)]
    fn _input_union_marker(_: INPUT_0) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    fn metrics() -> ScreenMetrics {
        ScreenMetrics {
            width: 1920,
            height: 1080,
            origin_x: -1920,
            origin_y: 0,
        }
    }

    #[test]
    fn normalize_maps_corners_and_center() {
        let m = metrics();
        assert_eq!(normalize_point(&m, 0, 0), (0, 0));
        assert_eq!(normalize_point(&m, 1919, 1079), (65535, 65535));
        let (cx, cy) = normalize_point(&m, 960, 540);
        assert!((32768 - 40..=32768 + 40).contains(&cx));
        assert!((32768 - 40..=32768 + 40).contains(&cy));
    }

    #[test]
    fn plan_rejects_out_of_bounds_and_bad_events() {
        let m = metrics();
        assert!(plan_events(&[], &m).is_err());
        assert!(plan_events(&[GuiInputEvent::MouseMove { x: 1920, y: 0 }], &m).is_err());
        assert!(plan_events(&[GuiInputEvent::MouseMove { x: -1, y: 0 }], &m).is_err());
        assert!(
            plan_events(
                &[GuiInputEvent::Wheel {
                    delta: 0,
                    x: None,
                    y: None
                }],
                &m
            )
            .is_err()
        );
        assert!(
            plan_events(
                &[GuiInputEvent::Key {
                    vk: Some(0),
                    key: None,
                    down: None
                }],
                &m
            )
            .is_err()
        );
        assert!(
            plan_events(
                &[GuiInputEvent::Key {
                    vk: Some(13),
                    key: Some("enter".into()),
                    down: None
                }],
                &m
            )
            .is_err()
        );
        assert!(
            plan_events(
                &[GuiInputEvent::Key {
                    vk: None,
                    key: Some("hyper".into()),
                    down: None
                }],
                &m
            )
            .is_err()
        );
    }

    #[test]
    fn plan_click_includes_move_down_up() {
        let m = metrics();
        let plans = plan_events(
            &[GuiInputEvent::MouseClick {
                button: MouseButton::Left,
                x: Some(100),
                y: Some(50),
                down: None,
            }],
            &m,
        )
        .unwrap();
        assert_eq!(plans.len(), 3);
        let PlannedInput::Mouse { flags, .. } = plans[0] else {
            panic!("first plan must be the move");
        };
        assert!(flags & MOUSEEVENTF_MOVE != 0);
        assert!(flags & MOUSEEVENTF_ABSOLUTE != 0);
        assert!(flags & MOUSEEVENTF_VIRTUALDESK != 0);
        let PlannedInput::Mouse { flags, .. } = plans[1] else {
            panic!();
        };
        assert!(flags & MOUSEEVENTF_LEFTDOWN != 0);
        let PlannedInput::Mouse { flags, .. } = plans[2] else {
            panic!();
        };
        assert!(flags & MOUSEEVENTF_LEFTUP != 0);
        // Press-only variant.
        let plans = plan_events(
            &[GuiInputEvent::MouseClick {
                button: MouseButton::Right,
                x: None,
                y: None,
                down: Some(true),
            }],
            &m,
        )
        .unwrap();
        assert_eq!(plans.len(), 1);
        let PlannedInput::Mouse { flags, .. } = plans[0] else {
            panic!();
        };
        assert!(flags & MOUSEEVENTF_RIGHTDOWN != 0);
        assert!(flags & MOUSEEVENTF_ABSOLUTE == 0);
    }

    #[test]
    fn plan_named_keys_and_text_unicode() {
        let m = metrics();
        assert_eq!(named_key("enter"), Some((0x0D, false)));
        assert_eq!(named_key("Arrow_Up"), Some((0x26, true)));
        assert_eq!(named_key("F5"), Some((0x74, false)));
        assert_eq!(named_key("a"), Some((0x41, false)));
        assert_eq!(named_key("bogus"), None);
        let plans = plan_events(
            &[
                GuiInputEvent::Key {
                    vk: None,
                    key: Some("enter".into()),
                    down: None,
                },
                GuiInputEvent::Text { text: "あ".into() },
            ],
            &m,
        )
        .unwrap();
        assert_eq!(plans.len(), 4);
        let PlannedInput::Key { vk, flags, .. } = plans[0] else {
            panic!();
        };
        assert_eq!(vk, 0x0D);
        assert!(flags & KEYEVENTF_KEYUP == 0);
        let PlannedInput::Key { vk, scan, flags } = plans[2] else {
            panic!();
        };
        assert_eq!(vk, 0);
        assert_eq!(scan, "あ".encode_utf16().next().unwrap());
        assert!(flags & KEYEVENTF_UNICODE != 0);
        let PlannedInput::Key { flags, .. } = plans[3] else {
            panic!();
        };
        assert!(flags & KEYEVENTF_KEYUP != 0);
    }

    #[test]
    fn blank_detection_uniform_vs_varied() {
        let black = vec![0u8; 100 * 100 * 4];
        assert!(detect_blank(&black, 100, 100));
        let mut varied = vec![0u8; 100 * 100 * 4];
        varied[4] = 255;
        assert!(!detect_blank(&varied, 100, 100));
        assert!(detect_blank(&[], 0, 0));
    }

    #[test]
    fn lifetime_rules_idle_before_max() {
        let start = Instant::now();
        assert_eq!(gui_lifetime_expiry(start, start, start), None);
        assert_eq!(
            gui_lifetime_expiry(start, start, start + GUI_IDLE_TIMEOUT),
            Some(GuiCloseReason::Idle)
        );
        assert_eq!(
            gui_lifetime_expiry(start, start + GUI_MAX_LIFETIME, start + GUI_MAX_LIFETIME),
            Some(GuiCloseReason::MaxLifetime)
        );
    }

    struct FakeBackend {
        captures: Arc<AtomicUsize>,
        inputs: Arc<Mutex<Vec<PlannedInput>>>,
    }

    impl GuiBackend for FakeBackend {
        fn metrics(&self) -> io::Result<ScreenMetrics> {
            Ok(metrics())
        }
        fn capture(&mut self) -> io::Result<CapturedFrame> {
            self.captures.fetch_add(1, AtomicOrdering::SeqCst);
            let mut rgba = vec![0u8; 4 * 4 * 4];
            rgba[0] = 10;
            Ok(CapturedFrame {
                width: 4,
                height: 4,
                origin_x: -1920,
                origin_y: 0,
                rgba,
                captured_at: now_iso(),
            })
        }
        fn send_input(&mut self, plans: &[PlannedInput]) -> io::Result<()> {
            self.inputs.lock().unwrap().extend_from_slice(plans);
            Ok(())
        }
    }

    fn runtime_with_fake() -> (
        Arc<GuiRuntime>,
        Arc<AtomicUsize>,
        Arc<Mutex<Vec<PlannedInput>>>,
    ) {
        let captures = Arc::new(AtomicUsize::new(0));
        let inputs = Arc::new(Mutex::new(Vec::new()));
        let factory: GuiBackendFactory = {
            let captures = captures.clone();
            let inputs = inputs.clone();
            Arc::new(move || {
                Ok(Box::new(FakeBackend {
                    captures: captures.clone(),
                    inputs: inputs.clone(),
                }) as Box<dyn GuiBackend>)
            })
        };
        (GuiRuntime::with_factory(true, factory), captures, inputs)
    }

    #[test]
    fn runtime_flow_requires_approval_then_serves() {
        let (gui, captures, inputs) = runtime_with_fake();
        let (code, view) = gui.submit(GuiCreateRequest::default(), "test").unwrap();
        assert_eq!(code, 202);
        assert_eq!(view.status, GuiSessionStatus::AwaitingApproval);
        let approval_id = view.approval.unwrap().id;
        // Nothing can happen before approval.
        assert!(matches!(
            gui.screenshot(&view.session_id),
            Err(GuiIoError::NotActive)
        ));
        assert_eq!(captures.load(AtomicOrdering::SeqCst), 0);

        assert!(
            gui.resolve_approval(&approval_id, ApprovalDecision::AllowOnce)
                .unwrap()
        );
        let shot = gui.screenshot(&view.session_id).unwrap();
        assert_eq!(shot.width, 4);
        assert!(!shot.possibly_blank);
        assert!(shot.png_base64.len() > 20);
        assert_eq!(captures.load(AtomicOrdering::SeqCst), 1);

        let view_after = gui
            .send_input(
                &view.session_id,
                &[GuiInputEvent::MouseMove { x: 10, y: 10 }],
            )
            .unwrap();
        assert_eq!(view_after.status, GuiSessionStatus::Active);
        assert_eq!(inputs.lock().unwrap().len(), 1);

        let closed = gui
            .close_session(&view.session_id, GuiCloseReason::Client, "test")
            .unwrap();
        assert_eq!(closed.status, GuiSessionStatus::Closed);
        assert!(matches!(
            gui.screenshot(&view.session_id),
            Err(GuiIoError::Gone)
        ));
        assert!(matches!(
            gui.screenshot("gui_missing"),
            Err(GuiIoError::NotFound)
        ));
    }

    #[test]
    fn runtime_denied_never_creates_backend() {
        let (gui, captures, _inputs) = runtime_with_fake();
        let (_, view) = gui.submit(GuiCreateRequest::default(), "test").unwrap();
        let approval_id = view.approval.unwrap().id;
        assert!(
            gui.resolve_approval(&approval_id, ApprovalDecision::Deny)
                .unwrap()
        );
        assert_eq!(captures.load(AtomicOrdering::SeqCst), 0);
        assert!(matches!(
            gui.screenshot(&view.session_id),
            Err(GuiIoError::Gone)
        ));
        let after = gui.get_session(&view.session_id).unwrap();
        assert_eq!(after.status, GuiSessionStatus::Denied);
    }

    #[test]
    fn png_encoding_produces_png_signature() {
        let frame = CapturedFrame {
            width: 2,
            height: 2,
            origin_x: 0,
            origin_y: 0,
            rgba: vec![255; 16],
            captured_at: now_iso(),
        };
        let png = encode_png(&frame).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
