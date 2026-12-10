//! Permission resolution for ACP and native providers. See docs/specs/agents/agent-host.md.
//!
//! Both protocol kinds use host-level risk classification. The ACP protocol
//! request is answered per request and grants nothing persistently; the
//! execution boundaries are authentication, workspace bounds, admission, and
//! the ACP provider's `PromptPermissionScope` intersection.

use crate::capability::risk::ToolRisk;
use crate::config::PolicyConfig;

/// Permission outcome from host-level evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionOutcome {
    /// Allow the operation.
    Allow,
    /// Deny the operation.
    Deny,
    /// Ask the user interactively.
    Ask,
}

/// Host-level permission resolver.
///
/// Maps tool risk to a per-request decision. No policy file, agent rule, or
/// session grant is consulted.
#[derive(Debug, Clone)]
pub struct HostPermissionResolver {
    /// Unknown tool risk policy from config.
    unknown_tool_risk: String,
}

impl HostPermissionResolver {
    /// Create a resolver from host policy config.
    #[must_use]
    pub fn new(config: &PolicyConfig) -> Self {
        Self {
            unknown_tool_risk: config.unknown_tool_risk.clone(),
        }
    }

    /// Resolve permission for a tool operation.
    ///
    /// - Read tools: Allow
    /// - Write tools: Ask
    /// - Destructive tools: Deny
    /// - Unknown tools: follows `unknown_tool_risk` config
    #[must_use]
    pub fn resolve(&self, tool_risk: Option<ToolRisk>) -> PermissionOutcome {
        match tool_risk {
            Some(ToolRisk::Read) => PermissionOutcome::Allow,
            Some(ToolRisk::Write) => PermissionOutcome::Ask,
            Some(ToolRisk::Destructive) => PermissionOutcome::Deny,
            None => match self.unknown_tool_risk.as_str() {
                "allow" => PermissionOutcome::Allow,
                "ask" => PermissionOutcome::Ask,
                _ => PermissionOutcome::Deny,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_policy_config() -> PolicyConfig {
        PolicyConfig::default()
    }

    #[test]
    fn read_is_allowed() {
        let config = default_policy_config();
        let resolver = HostPermissionResolver::new(&config);
        assert_eq!(
            resolver.resolve(Some(ToolRisk::Read)),
            PermissionOutcome::Allow
        );
    }

    #[test]
    fn write_asks() {
        let config = default_policy_config();
        let resolver = HostPermissionResolver::new(&config);
        assert_eq!(
            resolver.resolve(Some(ToolRisk::Write)),
            PermissionOutcome::Ask
        );
    }

    #[test]
    fn destructive_denied() {
        let config = default_policy_config();
        let resolver = HostPermissionResolver::new(&config);
        assert_eq!(
            resolver.resolve(Some(ToolRisk::Destructive)),
            PermissionOutcome::Deny
        );
    }

    #[test]
    fn unknown_default_deny() {
        let config = default_policy_config();
        let resolver = HostPermissionResolver::new(&config);
        assert_eq!(resolver.resolve(None), PermissionOutcome::Deny);
    }

    #[test]
    fn unknown_ask_config() {
        let config = PolicyConfig {
            unknown_tool_risk: "ask".to_string(),
            ..PolicyConfig::default()
        };
        let resolver = HostPermissionResolver::new(&config);
        assert_eq!(resolver.resolve(None), PermissionOutcome::Ask);
    }
}
