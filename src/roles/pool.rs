use std::collections::HashMap;

use crate::agent::adapter::{AgentAdapter, EventStream};
use crate::config::LaunchOverride;

use super::{Role, RoleInstance};

/// Builds the adapter for an instance. Kept as a trait so tests can inject a FakeAdapter.
pub trait AdapterFactory: Send + Sync {
    fn make(&self, agent_kind: &str, model: &str) -> Box<dyn AgentAdapter>;

    /// `make` with launch overrides. Default ignores them, so fakes stay valid.
    fn make_with(
        &self,
        agent_kind: &str,
        model: &str,
        _launch: Option<&LaunchOverride>,
    ) -> Box<dyn AgentAdapter> {
        self.make(agent_kind, model)
    }
}

/// Pure state for role instances plus the adapter handles of launched ones.
#[derive(Default)]
pub struct RolePool {
    instances: Vec<RoleInstance>,
    next_n: HashMap<Role, u32>,
    assignments: HashMap<String, u32>,
    adapters: HashMap<String, Box<dyn AgentAdapter>>,
}

impl RolePool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new instance with the next id for its role. Ids are never reused.
    pub fn spawn(&mut self, role: Role, agent_kind: &str, model: &str) -> Result<String, String> {
        let active = self.by_role(role);
        if role.is_singleton() && !active.is_empty() {
            return Err(format!(
                "ya hay un {} activo ({})",
                role.slug(),
                active[0].id
            ));
        }
        let n = {
            let counter = self.next_n.entry(role).or_insert(0);
            *counter += 1;
            *counter
        };
        let id = format!("{}-{}", role.slug(), n);
        self.instances.push(RoleInstance {
            id: id.clone(),
            role,
            agent_kind: agent_kind.to_string(),
            model: model.to_string(),
            launch: None,
            feature: None,
            session_id: None,
        });
        Ok(id)
    }

    /// Changes agent, model and launch overrides of an instance that is not
    /// running, so its next launch uses them (orchestrator config on relaunch).
    pub fn set_launch(
        &mut self,
        id: &str,
        agent_kind: &str,
        model: &str,
        launch: Option<LaunchOverride>,
    ) -> Result<(), String> {
        if self.is_launched(id) {
            return Err(format!("{id} ya esta activo"));
        }
        let instance = self
            .instances
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or_else(|| format!("no existe la instancia {id}"))?;
        instance.agent_kind = agent_kind.to_string();
        instance.model = model.to_string();
        instance.launch = launch;
        Ok(())
    }

    pub fn list(&self) -> &[RoleInstance] {
        &self.instances
    }

    pub fn by_role(&self, role: Role) -> Vec<&RoleInstance> {
        self.instances.iter().filter(|i| i.role == role).collect()
    }

    pub fn get(&self, id: &str) -> Option<&RoleInstance> {
        self.instances.iter().find(|i| i.id == id)
    }

    /// Sets the feature an instance works on, replacing any previous one.
    pub fn assign_feature(&mut self, id: &str, feature: &str) -> Result<(), String> {
        let instance = self
            .instances
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or_else(|| format!("no existe la instancia {id}"))?;
        instance.feature = Some(feature.to_string());
        *self.assignments.entry(id.to_string()).or_insert(0) += 1;
        Ok(())
    }

    /// Removes an instance and stops its adapter if it was launched.
    /// The instance is removed even when `stop` fails; that error is returned.
    pub async fn close(&mut self, id: &str) -> Result<RoleInstance, String> {
        let index = self
            .instances
            .iter()
            .position(|i| i.id == id)
            .ok_or_else(|| format!("no existe la instancia {id}"))?;
        let instance = self.instances.remove(index);
        self.assignments.remove(id);
        if let Some(mut adapter) = self.adapters.remove(id) {
            adapter.stop().await?;
        }
        Ok(instance)
    }

    /// Sends `message` to the launched adapter of `id`.
    pub async fn send(&mut self, id: &str, message: String) -> Result<(), String> {
        match self.adapters.get_mut(id) {
            Some(adapter) => adapter.send(message).await,
            None => Err(format!("{id} no esta lanzado")),
        }
    }

    /// Stops the adapter of `id` and drops its handle; the instance stays so it
    /// can be launched again (resume).
    pub async fn stop_adapter(&mut self, id: &str) -> Result<(), String> {
        match self.adapters.remove(id) {
            Some(mut adapter) => adapter.stop().await,
            None => Err(format!("{id} no esta lanzado")),
        }
    }

    /// Refinador for `feature`: the one already assigned to it, else the least-assigned one.
    pub fn route_refinement(&self, feature: &str) -> Option<String> {
        let refiners = || self.instances.iter().filter(|i| i.role == Role::Refinador);
        if let Some(assigned) = refiners().find(|i| i.feature.as_deref() == Some(feature)) {
            return Some(assigned.id.clone());
        }
        refiners()
            .min_by_key(|i| self.assignments.get(&i.id).copied().unwrap_or(0))
            .map(|i| i.id.clone())
    }

    /// Free programador (no feature) in creation order, or None. The caller assigns the feature.
    pub fn route_delegation(&self) -> Option<String> {
        self.instances
            .iter()
            .find(|i| i.role == Role::Programador && i.feature.is_none())
            .map(|i| i.id.clone())
    }

    pub fn is_launched(&self, id: &str) -> bool {
        self.adapters.contains_key(id)
    }

    /// Creates the adapter for an instance, starts it and keeps the handle.
    pub async fn launch(
        &mut self,
        id: &str,
        factory: &dyn AdapterFactory,
    ) -> Result<EventStream, String> {
        if self.is_launched(id) {
            return Err(format!("{id} ya está lanzado"));
        }
        let instance = self
            .get(id)
            .ok_or_else(|| format!("no existe la instancia {id}"))?;
        let mut adapter = factory.make_with(
            &instance.agent_kind,
            &instance.model,
            instance.launch.as_ref(),
        );
        let stream = adapter.start().await?;
        self.adapters.insert(id.to_string(), adapter);
        Ok(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::adapter::FakeAdapter;
    use crate::agent::event::AgentEvent;
    use futures::StreamExt;

    struct FakeFactory;

    impl AdapterFactory for FakeFactory {
        fn make(&self, _agent_kind: &str, _model: &str) -> Box<dyn AgentAdapter> {
            Box::new(FakeAdapter::new(vec![AgentEvent::Text("hola".into())]))
        }
    }

    #[test]
    fn second_orquestador_is_rejected() {
        let mut pool = RolePool::new();
        assert_eq!(
            pool.spawn(Role::Orquestador, "claude", "sonnet").unwrap(),
            "orquestador-1"
        );
        assert!(pool.spawn(Role::Orquestador, "claude", "sonnet").is_err());
    }

    #[test]
    fn multiple_programadores_get_sequential_ids() {
        let mut pool = RolePool::new();
        let ids: Vec<String> = (0..3)
            .map(|_| pool.spawn(Role::Programador, "claude", "haiku").unwrap())
            .collect();
        assert_eq!(ids, ["programador-1", "programador-2", "programador-3"]);
        assert_eq!(pool.by_role(Role::Programador).len(), 3);
        assert!(pool.by_role(Role::Tester).is_empty());
    }

    #[tokio::test]
    async fn ids_are_not_reused_after_close() {
        let mut pool = RolePool::new();
        pool.spawn(Role::Programador, "claude", "haiku").unwrap();
        pool.spawn(Role::Programador, "claude", "haiku").unwrap();
        pool.close("programador-2").await.unwrap();
        assert_eq!(
            pool.spawn(Role::Programador, "claude", "haiku").unwrap(),
            "programador-3"
        );
        assert!(pool.get("programador-2").is_none());
        assert!(pool.close("programador-2").await.is_err());
    }

    #[test]
    fn assign_feature_requires_existing_instance() {
        let mut pool = RolePool::new();
        let id = pool.spawn(Role::Programador, "claude", "haiku").unwrap();
        pool.assign_feature(&id, "019").unwrap();
        assert_eq!(pool.get(&id).unwrap().feature.as_deref(), Some("019"));
        assert!(pool.assign_feature("programador-9", "019").is_err());
    }

    #[tokio::test]
    async fn delegation_targets_free_programador_and_two_instances_coexist() {
        let mut pool = RolePool::new();
        let p1 = pool.spawn(Role::Programador, "claude", "haiku").unwrap();
        let p2 = pool.spawn(Role::Programador, "claude", "haiku").unwrap();

        let first = pool.route_delegation().expect("free programador");
        assert_eq!(first, p1);
        pool.assign_feature(&first, "018").unwrap();

        let second = pool.route_delegation().expect("second free programador");
        assert_eq!(second, p2);
        pool.assign_feature(&second, "019").unwrap();

        assert_eq!(pool.get(&p1).unwrap().feature.as_deref(), Some("018"));
        assert_eq!(pool.get(&p2).unwrap().feature.as_deref(), Some("019"));
        assert!(pool.route_delegation().is_none());
    }

    #[test]
    fn refinement_prefers_assigned_then_least_assigned() {
        let mut pool = RolePool::new();
        assert!(pool.route_refinement("019").is_none());

        let r1 = pool.spawn(Role::Refinador, "claude", "sonnet").unwrap();
        let r2 = pool.spawn(Role::Refinador, "claude", "sonnet").unwrap();

        // Both idle: least-assigned ties, first one wins.
        assert_eq!(pool.route_refinement("019").as_deref(), Some(r1.as_str()));

        pool.assign_feature(&r1, "018").unwrap();
        // Nothing assigned to 019 yet: r2 has fewer assignments.
        assert_eq!(pool.route_refinement("019").as_deref(), Some(r2.as_str()));

        pool.assign_feature(&r2, "019").unwrap();
        // Feature already assigned to r2 wins over counts.
        assert_eq!(pool.route_refinement("019").as_deref(), Some(r2.as_str()));
    }

    #[test]
    fn refinement_ignores_other_roles() {
        let mut pool = RolePool::new();
        pool.spawn(Role::Programador, "claude", "haiku").unwrap();
        assert!(pool.route_refinement("019").is_none());
    }

    #[tokio::test]
    async fn launch_stores_adapter_and_streams_events() {
        let mut pool = RolePool::new();
        let id = pool.spawn(Role::Tester, "claude", "haiku").unwrap();
        assert!(!pool.is_launched(&id));

        let mut stream = pool.launch(&id, &FakeFactory).await.expect("launch");
        assert!(pool.is_launched(&id));
        assert_eq!(stream.next().await, Some(AgentEvent::Text("hola".into())));
        assert!(stream.next().await.is_none());

        assert!(pool.launch(&id, &FakeFactory).await.is_err());
        assert!(pool.launch("tester-9", &FakeFactory).await.is_err());
    }

    #[tokio::test]
    async fn close_drops_launched_adapter() {
        let mut pool = RolePool::new();
        let id = pool.spawn(Role::Desplegador, "claude", "haiku").unwrap();
        let _stream = pool.launch(&id, &FakeFactory).await.expect("launch");
        pool.close(&id).await.expect("close");
        assert!(!pool.is_launched(&id));
        assert!(pool.list().is_empty());
    }
}
