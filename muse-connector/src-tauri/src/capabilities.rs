//! 文件工具的能力说明，以及预留的 MCP 默认拒绝边界。
use serde::Serialize;
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub enum CredentialClass {
    File,
    Agent,
}
#[derive(Debug, Clone, Serialize)]
pub struct CapabilityBoundary {
    pub protocol: &'static str,
    pub enabled: bool,
    pub tools: Vec<&'static str>,
}
pub fn boundary() -> CapabilityBoundary {
    CapabilityBoundary {
        protocol: "reserved",
        enabled: false,
        tools: vec![],
    }
}
pub fn file_tools_boundary(
    enabled: bool,
    exec_enabled: bool,
    term_enabled: bool,
    gui_enabled: bool,
) -> CapabilityBoundary {
    if enabled {
        let mut tools = vec![
            "roots", "desktop", "search", "list", "read", "write", "mkdir",
        ];
        if exec_enabled {
            tools.push("exec");
        }
        // Terminal / GUI tools are listed only while their independent
        // local opt-in switches are on (docs/term-gui-design.md).
        if term_enabled {
            tools.push("term");
        }
        if gui_enabled {
            tools.push("gui");
        }
        CapabilityBoundary {
            protocol: "agent-file-v1",
            enabled: true,
            tools,
        }
    } else {
        boundary()
    }
}
pub fn authorize(_credential: CredentialClass, _tool: &str) -> Result<(), &'static str> {
    Err("Agent/MCP 能力尚未启用")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_token_can_invoke_unimplemented_tools() {
        for class in [CredentialClass::File, CredentialClass::Agent] {
            assert!(authorize(class, "shell").is_err());
        }
        assert!(boundary().tools.is_empty());
    }

    #[test]
    fn term_gui_tools_listed_only_when_independently_enabled() {
        let base = file_tools_boundary(true, false, false, false);
        assert!(base.enabled);
        assert!(!base.tools.contains(&"term"));
        assert!(!base.tools.contains(&"gui"));

        let term_only = file_tools_boundary(true, false, true, false);
        assert!(term_only.tools.contains(&"term"));
        assert!(!term_only.tools.contains(&"gui"));

        let both = file_tools_boundary(true, true, true, true);
        assert!(both.tools.contains(&"exec"));
        assert!(both.tools.contains(&"term"));
        assert!(both.tools.contains(&"gui"));

        // Nothing is advertised while the agent boundary itself is off.
        let off = file_tools_boundary(false, true, true, true);
        assert!(!off.enabled);
        assert!(off.tools.is_empty());
    }
}
