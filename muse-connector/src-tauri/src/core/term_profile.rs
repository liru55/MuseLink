//! Windows Terminal default-profile resolution for terminal sessions
//! (docs/term-gui-design.md, phase 1b).
//!
//! The default shell for a new terminal session follows the default
//! profile of Windows Terminal instead of being hard-coded to
//! PowerShell: read `settings.json`, take `defaultProfile`, find the
//! matching entry in `profiles.list` and use its `commandline`.
//! When anything in that chain cannot be resolved, the caller falls
//! back to PowerShell and must surface that fact (approval dialog,
//! start response and audit log all carry the shell source).
//!
//! Everything except `load_default_shell` / `settings_candidates` is a
//! pure function so the JSONC tolerance and GUID resolution can be
//! unit-tested with fixture documents on any platform.

use std::path::PathBuf;

use serde::Serialize;

/// Where the shell command for a session came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ShellSource {
    /// Resolved from the Windows Terminal default profile. `name` is
    /// the profile's display name when the profile carries one.
    TerminalProfile { name: Option<String> },
    /// Explicitly requested by the API client (`shell` field).
    Explicit,
    /// Windows Terminal settings were missing or unresolvable, so the
    /// documented PowerShell fallback is in use.
    Fallback,
}

impl ShellSource {
    /// Short human-readable label used in the approval dialog, the
    /// start response and the audit log.
    pub fn label(&self) -> String {
        match self {
            ShellSource::TerminalProfile { name } => match name {
                Some(name) => format!("Windows Terminal profile \"{name}\""),
                None => "Windows Terminal default profile".to_owned(),
            },
            ShellSource::Explicit => "requested by client".to_owned(),
            ShellSource::Fallback => {
                "fallback (Windows Terminal default profile unresolved)".to_owned()
            }
        }
    }
}

/// A resolved shell invocation: program plus argument list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ResolvedShell {
    pub program: String,
    pub args: Vec<String>,
    pub source: ShellSource,
}

impl ResolvedShell {
    /// Full command line as shown in the approval dialog.
    pub fn display_commandline(&self) -> String {
        let mut parts = vec![quote_if_needed(&self.program)];
        parts.extend(self.args.iter().map(|a| quote_if_needed(a)));
        parts.join(" ")
    }

    pub fn fallback() -> Self {
        Self {
            program: "powershell.exe".to_owned(),
            args: Vec::new(),
            source: ShellSource::Fallback,
        }
    }
}

fn quote_if_needed(part: &str) -> String {
    if part.is_empty() || part.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", part.replace('"', "\\\""))
    } else {
        part.to_owned()
    }
}

/// One profile entry from Windows Terminal settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WtProfile {
    pub guid: Option<String>,
    pub name: Option<String>,
    pub commandline: Option<String>,
    pub source: Option<String>,
    pub hidden: bool,
}

/// The parts of `settings.json` this module needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WtSettings {
    pub default_profile: Option<String>,
    pub profiles: Vec<WtProfile>,
}

/// Strips JSONC extensions Windows Terminal allows in settings.json:
/// `//` and `/* */` comments (outside string literals) and trailing
/// commas before `}` or `]`.
pub fn strip_jsonc(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => {
                in_string = true;
                out.push(b);
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b',' => {
                // Look ahead past whitespace: drop the comma when the
                // next significant token closes an object or array.
                let mut j = i + 1;
                while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                    j += 1;
                }
                if matches!(bytes.get(j), Some(b'}') | Some(b']')) {
                    i += 1;
                } else {
                    out.push(b);
                    i += 1;
                }
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses Windows Terminal settings (JSONC tolerant). Returns `None`
/// when the document is not a JSON object at all.
pub fn parse_settings(text: &str) -> Option<WtSettings> {
    let value: serde_json::Value = serde_json::from_str(&strip_jsonc(text)).ok()?;
    let root = value.as_object()?;
    let default_profile = root
        .get("defaultProfile")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let mut profiles = Vec::new();
    let list = match root.get("profiles") {
        // Current schema: { "profiles": { "list": [...], "defaults": {...} } }
        Some(serde_json::Value::Object(map)) => map
            .get("list")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default(),
        // Legacy schema: { "profiles": [...] }
        Some(serde_json::Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    for item in &list {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let text_field = |key: &str| {
            obj.get(key)
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .filter(|s| !s.trim().is_empty())
        };
        profiles.push(WtProfile {
            guid: text_field("guid"),
            name: text_field("name"),
            commandline: text_field("commandline"),
            source: text_field("source"),
            hidden: obj.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false),
        });
    }
    Some(WtSettings {
        default_profile,
        profiles,
    })
}

/// Normalizes a profile GUID for comparison: case-insensitive and
/// indifferent to surrounding braces.
pub fn normalize_guid(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .to_ascii_lowercase()
}

/// Well-known command lines for the profiles Windows Terminal ships
/// out of the box; those entries typically carry no `commandline`.
fn builtin_commandline(profile: &WtProfile) -> Option<String> {
    if let Some(guid) = profile.guid.as_deref().map(normalize_guid).as_deref() {
        match guid {
            // Windows PowerShell
            "61c54bbd-c2c6-5271-96e7-009a87ff44bf" => return Some("powershell.exe".to_owned()),
            // Command Prompt
            "0caa0dad-35be-5f56-a8ff-afceeeaa6101" => {
                return Some("%SystemRoot%\\System32\\cmd.exe".to_owned());
            }
            _ => {}
        }
    }
    if let Some(source) = profile.source.as_deref() {
        match source {
            "Windows.Terminal.PowershellCore" => return Some("pwsh.exe".to_owned()),
            "Windows.Terminal.Wsl" => return Some("wsl.exe".to_owned()),
            _ => {}
        }
    }
    let name = profile.name.as_deref()?.to_ascii_lowercase();
    if name.contains("powershell") {
        if name.contains("core") || name.contains("7") {
            Some("pwsh.exe".to_owned())
        } else {
            Some("powershell.exe".to_owned())
        }
    } else if name.contains("command prompt") || name == "cmd" {
        Some("%SystemRoot%\\System32\\cmd.exe".to_owned())
    } else if name.contains("ubuntu") || name.contains("debian") || name.contains("wsl") {
        Some("wsl.exe".to_owned())
    } else {
        None
    }
}

/// Splits a Windows command line into program + arguments, honoring
/// double quotes (with `\"` escapes) the way `CommandLineToArgvW`
/// does for the common cases found in profile `commandline` values.
pub fn split_commandline(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_content = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
                has_content = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                has_content = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_content || !current.is_empty() {
                    parts.push(std::mem::take(&mut current));
                    has_content = false;
                }
            }
            _ => {
                current.push(c);
                has_content = true;
            }
        }
    }
    if has_content || !current.is_empty() {
        parts.push(current);
    }
    parts
}

/// Resolves the default profile of parsed settings into a shell
/// invocation. `None` means "unresolvable; use the fallback".
pub fn resolve_default_profile(settings: &WtSettings) -> Option<ResolvedShell> {
    let default_guid = settings.default_profile.as_deref().map(normalize_guid)?;
    let profile = settings
        .profiles
        .iter()
        .find(|p| p.guid.as_deref().map(normalize_guid).as_deref() == Some(&default_guid))
        .filter(|p| !p.hidden)?;
    let commandline = profile
        .commandline
        .clone()
        .or_else(|| builtin_commandline(profile))?;
    let mut parts = split_commandline(&commandline).into_iter();
    let program = parts.next().filter(|p| !p.is_empty())?;
    Some(ResolvedShell {
        program,
        args: parts.collect(),
        source: ShellSource::TerminalProfile {
            name: profile.name.clone(),
        },
    })
}

/// Builds a shell invocation from an explicit client request. The
/// value is a command line (a bare program name is the common case).
pub fn resolve_explicit_shell(raw: &str) -> Option<ResolvedShell> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let mut parts = split_commandline(trimmed).into_iter();
    let program = parts.next().filter(|p| !p.is_empty())?;
    Some(ResolvedShell {
        program,
        args: parts.collect(),
        source: ShellSource::Explicit,
    })
}

/// Candidate `settings.json` locations under a LOCALAPPDATA base, in
/// priority order: unpackaged install, packaged Stable, packaged
/// Preview.
pub fn settings_candidates(local_app_data: &std::path::Path) -> Vec<PathBuf> {
    vec![
        local_app_data
            .join("Microsoft")
            .join("Windows Terminal")
            .join("settings.json"),
        local_app_data
            .join("Packages")
            .join("Microsoft.WindowsTerminal_8wekyb3d8bbwe")
            .join("LocalState")
            .join("settings.json"),
        local_app_data
            .join("Packages")
            .join("Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe")
            .join("LocalState")
            .join("settings.json"),
    ]
}

/// Loads the Windows Terminal default shell from disk. Any failure
/// (no settings file, unparseable, unresolvable profile) yields the
/// PowerShell fallback with `ShellSource::Fallback` so the caller can
/// surface it. On non-Windows hosts this always returns the fallback.
pub fn load_default_shell() -> ResolvedShell {
    resolve_from_candidates(&local_app_data_candidates()).unwrap_or_else(ResolvedShell::fallback)
}

fn local_app_data_candidates() -> Vec<PathBuf> {
    let Some(base) = dirs::data_local_dir() else {
        return Vec::new();
    };
    settings_candidates(&base)
}

fn resolve_from_candidates(candidates: &[PathBuf]) -> Option<ResolvedShell> {
    for path in candidates {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let Some(settings) = parse_settings(&text) else {
            continue;
        };
        if let Some(shell) = resolve_default_profile(&settings) {
            return Some(shell);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
        // Windows Terminal settings (JSONC on purpose)
        "$schema": "https://aka.ms/terminal-profiles-schema",
        "defaultProfile": "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}",
        "profiles": {
            "defaults": { "font": { "face": "Cascadia Mono", }, },
            "list": [
                {
                    "guid": "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}",
                    "name": "Windows PowerShell",
                    "commandline": "%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
                    "hidden": false,
                },
                {
                    "guid": "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}",
                    "name": "Command Prompt",
                    "commandline": "%SystemRoot%\\System32\\cmd.exe /k",
                    "hidden": false
                },
                /* block comment */ {
                    "guid": "{574e775e-4f2a-5b96-ac1e-a2962a402336}",
                    "name": "PowerShell",
                    "source": "Windows.Terminal.PowershellCore",
                    "hidden": false
                },
            ],
        },
    }"#;

    #[test]
    fn jsonc_comments_and_trailing_commas_are_tolerated() {
        let settings = parse_settings(FIXTURE).expect("fixture must parse");
        assert_eq!(
            settings.default_profile.as_deref(),
            Some("{61c54bbd-c2c6-5271-96e7-009a87ff44bf}")
        );
        assert_eq!(settings.profiles.len(), 3);
    }

    #[test]
    fn default_profile_resolves_to_its_commandline() {
        let settings = parse_settings(FIXTURE).unwrap();
        let shell = resolve_default_profile(&settings).expect("must resolve");
        assert_eq!(
            shell.program,
            "%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"
        );
        assert!(shell.args.is_empty());
        assert_eq!(
            shell.source,
            ShellSource::TerminalProfile {
                name: Some("Windows PowerShell".into())
            }
        );
    }

    #[test]
    fn guid_matching_ignores_case_and_braces() {
        let mut settings = parse_settings(FIXTURE).unwrap();
        settings.default_profile = Some("0CAA0DAD-35BE-5F56-A8FF-AFCEEAAA6101".into());
        let shell = resolve_default_profile(&settings).expect("must resolve");
        assert_eq!(shell.program, "%SystemRoot%\\System32\\cmd.exe");
        assert_eq!(shell.args, vec!["/k".to_string()]);
    }

    #[test]
    fn profile_without_commandline_uses_builtin_mapping() {
        let mut settings = parse_settings(FIXTURE).unwrap();
        settings.default_profile = Some("{574e775e-4f2a-5b96-ac1e-a2962a402336}".into());
        let shell = resolve_default_profile(&settings).expect("must resolve");
        assert_eq!(shell.program, "pwsh.exe");
    }

    #[test]
    fn unknown_or_hidden_default_profile_is_unresolvable() {
        let mut settings = parse_settings(FIXTURE).unwrap();
        settings.default_profile = Some("{deadbeef-0000-0000-0000-000000000000}".into());
        assert!(resolve_default_profile(&settings).is_none());

        let mut settings = parse_settings(FIXTURE).unwrap();
        settings.profiles[0].hidden = true;
        assert!(resolve_default_profile(&settings).is_none());
    }

    #[test]
    fn legacy_flat_profiles_array_is_supported() {
        let text = r#"{
            "defaultProfile": "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}",
            "profiles": [
                { "guid": "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}", "name": "cmd" }
            ]
        }"#;
        let settings = parse_settings(text).unwrap();
        let shell = resolve_default_profile(&settings).expect("must resolve");
        assert_eq!(shell.program, "%SystemRoot%\\System32\\cmd.exe");
    }

    #[test]
    fn split_commandline_handles_quotes_and_args() {
        assert_eq!(
            split_commandline(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#),
            vec![
                r"C:\Program Files\PowerShell\7\pwsh.exe".to_string(),
                "-NoLogo".to_string()
            ]
        );
        assert_eq!(split_commandline("cmd.exe"), vec!["cmd.exe".to_string()]);
        assert!(split_commandline("   ").is_empty());
    }

    #[test]
    fn explicit_shell_validation() {
        let shell = resolve_explicit_shell("pwsh.exe -NoLogo").unwrap();
        assert_eq!(shell.program, "pwsh.exe");
        assert_eq!(shell.source, ShellSource::Explicit);
        assert!(resolve_explicit_shell("").is_none());
        assert!(resolve_explicit_shell("bad\nshell").is_none());
    }

    #[test]
    fn fallback_is_powershell_and_labeled() {
        let shell = ResolvedShell::fallback();
        assert_eq!(shell.program, "powershell.exe");
        assert_eq!(shell.source, ShellSource::Fallback);
        assert!(shell.source.label().contains("fallback"));
    }

    #[test]
    fn candidate_paths_cover_unpackaged_stable_and_preview() {
        let base = PathBuf::from(r"C:\Users\test\AppData\Local");
        let candidates = settings_candidates(&base);
        assert_eq!(candidates.len(), 3);
        assert!(candidates[0].to_string_lossy().contains("Windows Terminal"));
        assert!(
            candidates[1]
                .to_string_lossy()
                .contains("Microsoft.WindowsTerminal_8wekyb3d8bbwe")
        );
        assert!(
            candidates[2]
                .to_string_lossy()
                .contains("Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe")
        );
    }

    #[test]
    fn garbage_document_is_rejected() {
        assert!(parse_settings("not json").is_none());
        assert!(parse_settings("[1,2,3]").is_none());
    }
}
