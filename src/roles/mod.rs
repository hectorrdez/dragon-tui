pub mod pool;
pub mod prompts;

use crate::config::LaunchOverride;

/// Roles from the CLAUDE.md "Roles" section. Only `Orquestador` is unique.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Orquestador,
    Refinador,
    Programador,
    Tester,
    Desplegador,
}

impl Role {
    /// Id prefix used for instances, e.g. `programador` gives `programador-1`.
    pub fn slug(self) -> &'static str {
        match self {
            Role::Orquestador => "orquestador",
            Role::Refinador => "refinador",
            Role::Programador => "programador",
            Role::Tester => "tester",
            Role::Desplegador => "desplegador",
        }
    }

    pub fn is_singleton(self) -> bool {
        matches!(self, Role::Orquestador)
    }

    pub fn prompt(self) -> &'static str {
        prompts::for_role(self)
    }
}

/// One live session with a role. `id` is `<role>-<n>`, unique and never reused in a pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleInstance {
    pub id: String,
    pub role: Role,
    pub agent_kind: String,
    pub model: String,
    /// Launch overrides (orchestrator only); `None` = adapter config alone.
    pub launch: Option<LaunchOverride>,
    pub feature: Option<String>,
    pub session_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_orquestador_is_singleton() {
        assert!(Role::Orquestador.is_singleton());
        assert!(!Role::Refinador.is_singleton());
        assert!(!Role::Programador.is_singleton());
        assert!(!Role::Tester.is_singleton());
        assert!(!Role::Desplegador.is_singleton());
    }

    #[test]
    fn every_prompt_is_non_empty() {
        for role in [
            Role::Orquestador,
            Role::Refinador,
            Role::Programador,
            Role::Tester,
            Role::Desplegador,
        ] {
            assert!(!role.prompt().trim().is_empty(), "{role:?} prompt empty");
        }
    }

    #[test]
    fn orquestador_prompt_forbids_writing_code() {
        let prompt = Role::Orquestador.prompt().to_lowercase();
        assert!(prompt.contains("no escribes código"), "{prompt}");
    }
}
