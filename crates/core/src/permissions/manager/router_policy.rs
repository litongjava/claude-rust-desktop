//! The Router publishes its actual policy under the execution lease. Readers
//! pin its session incarnation and install one immutable policy per admission.
use super::*;
use crate::db::session_store::{settings::ROUTER_POLICY, SessionDb};
use crate::services::session_messages::ExecutionLease;
use anyhow::{ensure, Context, Result};
use std::sync::Weak;

type Rules = HashMap<String, PermissionAction>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct RouterPolicy {
    mode: PermissionMode,
    flags: Rules,
    launch: Rules,
    saved: Rules,
    runtime: Vec<Rules>,
    ruleset: PermissionRuleset,
    tools: HashMap<String, ToolPermission>,
    bash: bool,
    edits: bool,
    full_access: bool,
}

#[cfg(test)]
thread_local! {
    static POLICY_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl RouterPolicy {
    #[cfg(test)]
    pub(crate) fn read_count() -> usize {
        POLICY_READS.get()
    }

    pub fn read(router: &SessionDb) -> Result<Option<Self>> {
        #[cfg(test)]
        POLICY_READS.set(POLICY_READS.get() + 1);
        router.read(|r| r.setting(ROUTER_POLICY))
    }

    fn restore(&self, manager: &PermissionManager, session: &str) -> Result<()> {
        for pattern in self
            .saved
            .keys()
            .chain(self.runtime.iter().flat_map(|layer| layer.keys()))
        {
            crate::permissions::patterns::validate(pattern)?;
        }
        manager.set_launch_rules(session, self.launch.clone())?;
        manager.set_session_rules(session, self.saved.clone());
        manager.set_runtime_rules(session, self.runtime.clone());
        *manager.ruleset.lock().unwrap() = self.ruleset.clone();
        *manager.tool_permissions.lock().unwrap() = self.tools.clone();
        manager.set_mode(self.mode);
        Ok(())
    }

    fn apply_grants(&self, manager: &PermissionManager, session: &str) {
        manager.set_edit_session_allowed(session, self.edits);
        manager.set_bash_session_allowed(session, self.bash);
    }
}

pub(super) struct Publication {
    router: SessionDb,
    lease: Weak<ExecutionLease>,
    flags: Rules,
    previous: Option<RouterPolicy>,
}

pub(super) struct MemberPolicy {
    policy: RouterPolicy,
    manager: Arc<PermissionManager>,
}

impl MemberPolicy {
    pub(super) fn decide(
        &self,
        local: PermissionDecision,
        context: &PermissionContext,
        plan: bool,
        memory: bool,
    ) -> PermissionDecision {
        let router = self
            .manager
            .static_decision(
                context,
                self.policy.mode,
                plan,
                memory,
                self.policy.full_access,
                false,
            )
            .in_mode(self.policy.mode);
        fn rank(decision: &PermissionDecision) -> (u8, bool, bool) {
            (
                match decision.result {
                    PermissionResult::Denied(_) => 2,
                    PermissionResult::RequiresConfirmation(_) => 1,
                    PermissionResult::Granted => 0,
                },
                matches!(
                    decision.origin,
                    DecisionOrigin::ExplicitRule | DecisionOrigin::ToolSetting
                ),
                !decision.classifier_eligible,
            )
        }
        if rank(&local) > rank(&router) {
            local
        } else {
            router
        }
    }
}

impl PermissionManager {
    fn router_snapshot(&self, owner: &Publication) -> RouterPolicy {
        let _revision = self.policy_revision.lock().unwrap();
        let id = owner.router.id();
        RouterPolicy {
            mode: self.get_mode(),
            flags: owner.flags.clone(),
            launch: self.launch_rules(id),
            saved: self
                .session_rules
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .unwrap_or_default(),
            runtime: self
                .runtime_rules
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .unwrap_or_default(),
            ruleset: self.ruleset.lock().unwrap().clone(),
            tools: self.tool_permissions.lock().unwrap().clone(),
            bash: self.bash_session_allowed(id),
            edits: self.edit_session_allowed(id),
            full_access: self.full_access_available()
                && self.get_mode() == PermissionMode::BypassPermissions,
        }
    }

    /// Opening a frontend only restores state. An owning turn or explicit
    /// policy edit subsequently takes the execution lease to publish.
    pub fn configure_router(&self, router: SessionDb, flags: Rules) -> Result<()> {
        let mut owners = self
            .publication
            .get_or_init(Default::default)
            .lock()
            .unwrap();
        if owners
            .get(router.id())
            .is_some_and(|owner| owner.router.address() == router.address())
        {
            return Ok(());
        }
        let previous = RouterPolicy::read(&router)?;
        let mut flags = flags;
        if let Some(policy) = &previous {
            // A former Router may have received SDK restrictions as an Agent
            // before being switched back. Preserve those session rules too.
            let id = router.id();
            let current = self.runtime_rules.lock().unwrap().get(id).cloned();
            let plan = self.get_mode() == PermissionMode::PlanMode;
            policy.restore(self, id)?;
            if let Some(current) = current {
                self.update_runtime_rules(id, true, |layers| {
                    for (layer, extra) in layers.iter_mut().zip(current) {
                        layer.extend(extra);
                    }
                    Ok(())
                })?;
            }
            if plan {
                self.set_mode(PermissionMode::PlanMode);
            }
            for (name, action) in &policy.flags {
                if action == &PermissionAction::Deny || !flags.contains_key(name) {
                    flags.insert(name.clone(), action.clone());
                }
            }
        }
        let publication = Publication {
            router,
            flags,
            previous,
            lease: Weak::new(),
        };
        owners.insert(publication.router.id().into(), publication);
        Ok(())
    }

    pub fn has_router_policy(&self, id: &str) -> bool {
        self.publication
            .get()
            .is_some_and(|p| p.lock().unwrap().contains_key(id))
    }

    pub fn router_launch_flags(&self, id: &str) -> Option<Rules> {
        self.publication
            .get()?
            .lock()
            .unwrap()
            .get(id)
            .map(|p| p.flags.clone())
    }

    pub fn published_router_mode(&self, id: &str) -> Option<PermissionMode> {
        self.publication
            .get()?
            .lock()
            .unwrap()
            .get(id)?
            .previous
            .as_ref()
            .map(|p| p.mode)
    }

    pub fn own_router_policy(&self, router: &SessionDb, lease: &Arc<ExecutionLease>) -> Result<()> {
        self.own_router_policy_with(router, lease, |_| Ok(()))
    }

    /// Read launch settings and saved rules only after taking ownership and
    /// rebasing on any changes made while this frontend was observing.
    pub fn own_router_policy_with(
        &self,
        router: &SessionDb,
        lease: &Arc<ExecutionLease>,
        initialize: impl FnOnce(Rules) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            lease.address.as_ref() == Some(&router.address()),
            "Router policy requires its session execution lease"
        );
        self.configure_router(router.clone(), Rules::new())?;
        let mut owners = self.publication.get().unwrap().lock().unwrap();
        let owner = owners.get_mut(router.id()).unwrap();
        ensure!(
            owner.router.address() == router.address(),
            "Router permission session changed"
        );
        if owner.lease.ptr_eq(&Arc::downgrade(lease)) {
            return Ok(());
        }
        self.restore_router_changes(owner)?;
        initialize(owner.flags.clone())?;
        self.publish_router(owner)?;
        owner.lease = Arc::downgrade(lease);
        Ok(())
    }

    fn restore_router_changes(&self, owner: &mut Publication) -> Result<()> {
        let latest = RouterPolicy::read(&owner.router)?;
        if latest != owner.previous {
            let policy = latest
                .as_ref()
                .context("Published Router permission policy is missing")?;
            let id = owner.router.id();
            policy.restore(self, id)?;
            policy.apply_grants(self, id);
            for (name, action) in &policy.flags {
                if action == &PermissionAction::Deny || !owner.flags.contains_key(name) {
                    owner.flags.insert(name.clone(), action.clone());
                }
            }
            let mut launch = policy.launch.clone();
            for (name, action) in &owner.flags {
                if action == &PermissionAction::Deny || !launch.contains_key(name) {
                    launch.insert(name.clone(), action.clone());
                }
            }
            self.set_launch_rules(id, launch)?;
            owner.previous = latest;
        }
        Ok(())
    }

    fn publish_router(&self, owner: &mut Publication) -> Result<()> {
        let policy = self.router_snapshot(owner);
        if owner.previous.as_ref() != Some(&policy) {
            owner.router.write(|w| {
                w.set_setting(ROUTER_POLICY, &policy)?;
                if owner.previous.as_ref().map(|p| p.mode) != Some(policy.mode) {
                    w.set_agent_mode_from(
                        policy.mode,
                        owner.previous.as_ref().map_or(policy.mode, |p| p.mode),
                        self.bypass_available(),
                    )?;
                }
                Ok(())
            })?;
            owner.previous = Some(policy);
        }
        Ok(())
    }

    pub fn change_policy<T>(&self, session: &str, change: impl FnOnce() -> Result<T>) -> Result<T> {
        let Some(binding) = self.publication.get() else {
            return change();
        };
        let mut owners = binding.lock().unwrap();
        let Some(owner) = owners.get_mut(session) else {
            drop(owners);
            return change();
        };
        let _lease = match owner.lease.upgrade() {
            Some(active) => active,
            None => {
                let lease = Arc::new(owner.router.acquire_execution()?);
                self.restore_router_changes(owner)?;
                lease
            }
        };
        let value = change()?;
        if let Err(error) = self.publish_router(owner) {
            // A failed write leaves the old SQLite row authoritative.
            if let Some(previous) = &owner.previous {
                previous.restore(self, session)?;
                previous.apply_grants(self, session);
            }
            return Err(error.context("Publishing Router permission policy"));
        }
        Ok(value)
    }

    pub(crate) fn refresh_member_policy(&self, router: &SessionDb, member: &str) -> Result<bool> {
        let slot = self.member_policy.get_or_init(Default::default);
        let mut installed = slot.lock().unwrap();
        let policy = RouterPolicy::read(router)?
            .context("No policy published by the Router execution owner")?;
        if installed
            .get(member)
            .is_some_and(|old| old.policy == policy)
        {
            return Ok(false);
        }
        let manager = crate::runtime::default_permissions();
        policy.restore(&manager, member)?;
        policy.apply_grants(&manager, member);
        // Preserve explicit local Plan entry. Other launch modes are inherited
        // and must follow even an SDK-only mode transition on the Router.
        if self.get_mode() != PermissionMode::PlanMode
            || installed
                .get(member)
                .is_some_and(|old| old.policy.mode == PermissionMode::PlanMode)
        {
            self.set_mode(policy.mode);
        }
        installed.insert(member.to_owned(), MemberPolicy { policy, manager });
        let mut revision = self.policy_revision.lock().unwrap();
        *revision = revision.wrapping_add(1);
        Ok(true)
    }

    pub(crate) fn router_mode(&self, session: &str) -> Option<PermissionMode> {
        self.member_policy
            .get()?
            .lock()
            .unwrap()
            .get(session)
            .map(|p| p.policy.mode)
    }
}
