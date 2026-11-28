# Changelog

[简体中文](CHANGELOG.md) · [English](CHANGELOG.en.md) · [Back to README](README.en.md)

This changelog tracks feature updates, security hardening, and bug fixes for MuseLink, kept in sync with repository pushes and releases.

## [Unreleased] - liru55 fork security customization

### Security
- **Tailscale now defaults to Serve (tailnet only)**: Funnel, which exposes the endpoint to the public internet, is now opt-in only. The Connection page gains an Exposure selector, and choosing Funnel shows a strong warning. Existing settings without an exposure value load as Serve.
- **Owner-only DACL on the token file (Windows)**: When the token is saved, inheritance is removed and only the owning user keeps full control. If applying the ACL fails, the token file is deleted and the save fails closed.
- **No folders shared by default**: `BridgeConfig` no longer auto-registers `Documents\MuseBridge`; nothing is shared until the user explicitly picks folders.

### Documentation
- The primary README is now Japanese (`README.md`); the English version is kept as `README.en.md`. Code comments added by this fork are written in English.

### Features
- **Japanese UI localization**: Japanese is now available as a display language and is this fork's first-run default (a saved language preference is still respected). Covers all 581 UI catalog keys, the Rust-side tray menu and file dialog strings, and Japanese connection and rename briefs for Muse.
- **GUI operation extension, full implementation (unreleased, phase 2)**: Screen view and mouse/keyboard operation sessions are now served at `/agent/v1/gui/sessions`. Every start requires local approval (no session grants), and neither capture nor input can happen before approval. Screenshots capture the whole virtual screen via GDI and are PNG-encoded in memory only (never saved on the PC; uses the pure-Rust `png` crate). Uniformly single-colored captures are honestly reported via `possibly_blank`. Input uses `SendInput`; coordinates are converted from screenshot pixels to absolute virtual-desktop coordinates with the origin applied, and named keys plus Unicode text input are supported. Lifetimes: 5 minutes idle, 15 minutes maximum. The file-access page gains the GUI operation opt-in switch (default off, local operation only), a session list with force-close, and a GUI variant of the approval dialog. The audit log records only starts and end reasons — never image or input content. Note: whether GPU surfaces such as BlueStacks render under GDI capture can only be settled by a real-machine spike, so capture sits behind a swappable boundary and the manual checks are collected in `docs/term-gui-verification.md` (unverified on real hardware as of this change).
- **Terminal extension, full implementation (unreleased, phase 1b)**: Interactive ConPTY terminal sessions are now served at `/agent/v1/term/sessions`. Every start requires local approval (exec's session grants never apply); the approval dialog shows the resolved shell, its source (Windows Terminal default profile name / fallback) and the working folder. The default shell follows the Windows Terminal default profile (JSONC-tolerant `settings.json` resolution), falling back to PowerShell with the fallback stated in the start response and the audit log. Output is sequence-numbered chunks in a 1 MiB ring buffer (loss reported via `lost`) with `since_seq` reads and a `wait_ms` long poll; input is base64; resize maps to `ResizePseudoConsole`; closing terminates the whole process tree via a Job Object. Lifetimes: 30 minutes idle, 8 hours maximum. The file-access page gains the terminal opt-in switch (default off, local operation only) plus a list of active sessions with force-close. The audit log records only starts (approval outcome, shell, cwd) and end reasons — never input or output content. Note: live ConPTY sessions still need verification on a real Windows machine / CI and are unverified as of this change.
- **Terminal / GUI operation scaffold (unreleased, phase 1a)**: Added the design document `docs/term-gui-design.md` and independent opt-in switches for terminal and GUI operation (`terminal_enabled` / `gui_enabled`, default off, enabling is local-UI-only). The capabilities tools list gains `term` / `gui` only while the matching switch is on. Added the `/agent/v1/term/sessions` endpoints (create, output, input, resize, close) as stubs: `403 term_disabled` while off and `501 term_not_implemented` while on, until the session engine lands. The ConPTY terminal engine follows in phase 1b and GUI operation in phase 2.

### CI / Release
- Added a tag-triggered Release workflow (`.github/workflows/release.yml`) that builds the Windows app on `windows-latest`, packages the portable zip and NSIS installer, and publishes a GitHub Release with `SHA256SUMS.txt`. Builds are unsigned.
- **Code signing preparation (SignPath Foundation)**: added `CODE_SIGNING_POLICY.md` and wired optional SignPath signing steps into the Release workflow. They are skipped until the `SIGNPATH_ORGANIZATION_ID` repository variable is set, so releases stay unsigned in the meantime. Application and setup steps are documented in `SIGNPATH_SETUP.md`.

## [v0.2.1] - 2026-11-25

### Improvements & Added
- **Full UI/UX redesign & information architecture refresh**:
  - **Component polish**: Updated active `Switch` track color to `#48C52C` with white thumb; switched `Input`, `Select`, and the Overview endpoint URL box to transparent outline-only styling with brighter hover borders; added an inline search icon input on the Logs page; highlighted destructive actions (Revoke token, Revoke session grants) in semantic red; calibrated card and form spacing across all pages.
  - **Connection page & setup guide overhaul**: Added a dedicated top **Setup guide** card, streamlined **Device** name to an inline row, moved **Muse connection instructions** (copy instructions / copy token) into the Connection page, unified primary/secondary button hierarchy, and placed **Copy instructions** and **Copy dedicated token** side by side inside step 3 of the setup guide.
  - **Focused File Access page**: Moved **Save permissions** to the card header, relocated index and token maintenance into Settings, and kept focus strictly on authorized folders/drives and local command execution.
  - **Streamlined Logs page**: Promoted the time-window filter to the primary single-row filter bar alongside result, scope, and icon search input, with a single **Pause sync / Resume sync** action button.
  - **Settings reorganized into General & Data**: Consolidated local data folder, local file index (status, disk usage, clear/rebuild, open index folder), log data (disk usage, clear logs, filterable export, open folder), and local token (revoke, rotate, open folder) under **Data**.
  - **Improved startup & tray behavior**: Autostart is off by default and launches silently to the tray via `--autostart` when enabled; manual launches always open the main window; replaced the startup-minimized toggle with **Minimize to tray on close** (enabled by default; disabling it lets closing the window exit cleanly).
- **Removed Cloudflare quick tunnel**: Removed the `trycloudflare.com` quick tunnel option from both UI and Rust backend after confirming it is unreliable with Muse; MuseLink now focuses on Tailscale Funnel and Cloudflare named tunnels (with automatic fallback to Tailscale Funnel when loading legacy `cloudflare_quick` configs).
- **Real-time long-polling for command approvals and execution status**: `GET /agent/v1/exec/{job_id}` now supports an optional `?wait_ms=` query parameter (defaults to `0` for full compatibility, capped at `25000` ms, recommended `20000` ms). Waiting runs asynchronously without holding request slots or access locks, waking immediately when you click **Allow** or **Deny**, when approval expires, or when the job finishes—no need to reply in chat after approving on Windows.
- **Updated Muse connection instructions (Prompt)**: Updated both English and Chinese connector instructions so Muse keeps polling `GET /agent/v1/exec/<job_id>?wait_ms=20000` continuously until a terminal state instead of stopping for a manual reply, with clear handling for `expired` / `denied` and bounded polling caps (existing users can re-copy and send the updated instructions to Muse).
- **Prevent stale clicks at approval expiry**: Disables approval dialog buttons once the countdown reaches 0 seconds.
- **Filterable log export & log folder shortcut**: Added **Clear logs**, an **Export logs** dialog, and **Open folder** under **Settings → Data → Log data**. Filter by log scope (All / Files / Command execution / All access / Runtime), result, time range, and keyword, then export chronologically as `JSONL` or `CSV` (with UTF-8 BOM and redundant token redaction) through the native save dialog, or jump straight to the rotated 10 MiB log files on disk.
- **MIT open-source license & notices**: Added repository-root [LICENSE](LICENSE) (MIT License), synced `package.json`, `Cargo.toml`, bilingual READMEs, third-party notices, and bundled `LICENSE` in release packages.

### Fixes
- **Fixed jobs hanging in `running` when a detached grandchild holds stdio pipes**: Terminates and drops the per-job Windows `JobObject` right after the primary command exits and before joining the stdout/stderr reader threads, preventing inherited pipe write handles from blocking EOF indefinitely.

## [v0.2.0] - 2026-11-25

### Added
- **Controlled local command execution (off by default)**: Added a toggle with risk confirmation under **File Access → Muse file tools**. When enabled, Muse can run developer tools (`direct` mode) and controlled `powershell` / `cmd` commands inside authorized project subfolders via `/agent/v1/exec`, `/agent/v1/exec/{job_id}`, and `/agent/v1/exec/{job_id}/cancel` (bare drive roots are rejected).
- **Per-workspace Windows write-restricted sandbox**: Uses `CreateRestrictedToken(WRITE_RESTRICTED)` with a unique SHA-256-derived SID per canonical workspace path so writes are restricted strictly to the targeted project subfolder and an isolated per-job temp directory (sibling and parent folders cannot write into each other). Enforces `JobObject` memory, process-count, and timeout limits and fails closed without falling back to unsandboxed execution.
- **3-tier risk model & auto-elevated approval dialog**:
  - Standard read-only and project build/test commands run automatically and return HTTP 200 directly when fast; pure read-only direct commands skip workspace write ACL updates completely.
  - First-time shell usage, dependency mutations, or `git push` in a project wakes and temporarily elevates a local approval dialog (120-second timeout defaults to deny) with **Allow once** or 4-hour per-project **Allow project this session** (revocable anytime under **File Access → Revoke session grants**).
  - Sensitive paths, parent-directory traversal (`..`), force push, recursive/forced deletion, system admin tools, obfuscated scripts, and `unsandboxed` requests always require a single confirmation.
- **Device naming & rename receipts**: Configure distinct device names under **Connection** for multi-computer setups, with copyable rename instructions and Muse confirmation receipts.
- **Execution log filter & in-app Changelog button**: Added **Command execution** filter to the Logs page and a **Changelog** button next to **Open GitHub** on the **About** page.

### Security & Stability
- **Handle-verified file operations**: Reads and atomic writes verify real object paths and attributes through open Windows handles, supporting Windows short-path aliases while defending against symlink/junction escapes and TOCTOU swaps.
- **Layered sensitive-path protection**: Excludes credential directories (`~/.muse-bridge`, `~/.ssh`, `~/.aws`, `~/.gnupg`) by default and write-protects system directories, Startup folders, shell profiles, `.gitconfig`, and the app directory.
- **Clean child process-tree teardown**: Attaches managed `Everything.exe`, `cloudflared`, and command child processes to Windows `JobObject`s so exiting or disabling execution terminates entire process trees with zero orphans.
- **Log redaction & permission preservation**: Automatically redacts `mfa_` tokens in audit/runtime logs; includes `/agent/v1/*` endpoints in default **Files** logs; preserves existing grants when switching between folder and drive modes; enforces the 10 MiB limit on base64 writes; tightens CSP; bumps `url` to address `RUSTSEC-2026-0592`.
- **Structured disabled error code**: Returns HTTP 403 with `{"error": "exec_disabled", "message": "command execution is disabled"}` when command execution is disabled.

### Engineering & CI
- Added Windows GitHub Actions build and test workflow covering formatting, frontend build, Rust tests, symlink/junction escape coverage, and real Windows kernel sandbox tests.

## [v0.1.0] - 2026-11-24

### Initial Release
- **Guided setup & file permissions**: Authorize specific folders or local fixed drives with background Everything filename indexing and on-demand index rebuild.
- **Dedicated Muse token & file API**: Separate `/agent/v1` endpoints and dedicated `agent-token` (issue, copy, reveal, rotate, revoke) supporting search, list, read, write, and mkdir.
- **Public tunnels & tray controls**: Tailscale Funnel by default plus Cloudflare quick and named tunnels, tray start/stop controls, access stats and logs, and English / Simplified Chinese UI.
- **Windows distribution**: Portable ZIP archive, NSIS installer, and `SHA256SUMS.txt`.
