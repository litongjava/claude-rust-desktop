//! Durable session role: a session is a normal Agent unless the user makes it a
//! Router. The role never changes the permission mode.
#[cfg(test)]
use crate::db::DbManager;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// A regular Agent session, which is what every existing session is.
    #[default]
    Agent,
    /// A Super Agent Router: it schedules work and does not edit business code.
    Router,
}

impl Role {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "agent" => Ok(Self::Agent),
            "router" => Ok(Self::Router),
            other => bail!("Unknown role: {other}. Use agent or router"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Router => "router",
        }
    }

    pub fn is_router(self) -> bool {
        self == Self::Router
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Role for one task member session. Membership is recorded by the task, not
/// chosen by the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberRole {
    Coder,
    Reviewer,
    Tester,
}

impl MemberRole {
    pub fn parse(role: &str) -> Result<Self> {
        match role {
            "coder" => Ok(Self::Coder),
            "reviewer" => Ok(Self::Reviewer),
            "tester" => Ok(Self::Tester),
            _ => bail!("Unknown task member role: {role}"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coder => "coder",
            Self::Reviewer => "reviewer",
            Self::Tester => "tester",
        }
    }
}

pub fn load(db: &impl crate::db::session_store::SessionAccess, session: &str) -> Result<Role> {
    db.select_session(session)?.role()
}

pub fn set(
    db: &impl crate::db::session_store::SessionAccess,
    session: &str,
    role: Role,
) -> Result<()> {
    anyhow::ensure!(!session.trim().is_empty(), "Session is required");
    db.select_session(session)?
        .set_role(role)
        .context("Saving session role")
}

/// Only the task directory can grant a member tool access to a task.
pub fn membership(
    db: &impl crate::db::session_store::TaskMembership,
    session: &str,
) -> Result<Option<(String, MemberRole)>> {
    db.member_session(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::RuntimePaths;

    fn fixture() -> (tempfile::TempDir, std::sync::Arc<crate::db::session_store::Stores>) {
        let temp = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(temp.path().join("data")).unwrap();
        let db = paths.open_database().unwrap();
        (temp, db)
    }

    #[test]
    fn role_defaults_to_agent_and_is_durable_per_session() {
        let (temp, db) = fixture();
        let sessions = crate::runtime::SessionStore::new(db.clone());
        let first = sessions.create(temp.path(), "fixture", "fixture").unwrap();
        let second = sessions.create(temp.path(), "fixture", "fixture").unwrap();
        assert_eq!(load(&db, &first).unwrap(), Role::Agent);
        set(&db, &first, Role::Router).unwrap();
        assert_eq!(load(&db, &first).unwrap(), Role::Router);
        assert_eq!(load(&db, &second).unwrap(), Role::Agent);
        // Reopening the database keeps the persisted role.
        let reopened = RuntimePaths::new(temp.path().join("data"))
            .unwrap()
            .open_database()
            .unwrap();
        assert_eq!(load(&reopened, &first).unwrap(), Role::Router);
        set(&db, &first, Role::Agent).unwrap();
        assert_eq!(load(&db, &first).unwrap(), Role::Agent);
        assert!(Role::parse("router").unwrap().is_router());
        assert!(Role::parse("supervisor").is_err());
        assert!(set(&db, "  ", Role::Router).is_err());
    }

    #[test]
    fn membership_comes_from_the_task_record_only() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let db = std::sync::Arc::new(crate::db::session_store::Stores::open(&data).unwrap());
        let store = crate::super_agent::TaskStore::new(db.clone(), data.clone());
        let sessions = crate::runtime::SessionStore::new(db.clone());
        let router = sessions.create(temp.path(), "fixture", "fixture").unwrap();
        let coder = sessions.create(temp.path(), "fixture", "fixture").unwrap();
        let outsider = sessions.create(temp.path(), "fixture", "fixture").unwrap();
        let spec = crate::super_agent::TaskSpec {
            title: "Member".into(),
            workspace: temp.path().to_path_buf(),
            targets: vec![temp.path().to_string_lossy().into_owned()],
            goal: "test".into(),
            requirements: vec![],
            acceptance_criteria: vec![],
            constraints: vec![],
            out_of_scope: vec![],
            target_branch: None,
            repository_target_branches: Default::default(),
        };
        let task = store.create_task(&router, spec, "create").unwrap();
        store
            .set_sessions(&task.task_id, Some(&coder), None)
            .unwrap();
        assert_eq!(
            membership(&db, &coder).unwrap(),
            Some((task.task_id.clone(), MemberRole::Coder))
        );
        assert_eq!(membership(&db, &outsider).unwrap(), None);
        assert_eq!(membership(&db, &router).unwrap(), None);
        set(&db, &coder, Role::Router).unwrap();
        assert_eq!(load(&db, &coder).unwrap(), Role::Router);
        db.open_session(&coder).unwrap().delete().unwrap();
        db.create_code_session(temp.path(), "fixture", "fixture", &coder)
            .unwrap();
        assert_eq!(membership(&db, &coder).unwrap(), None);
        assert_eq!(load(&db, &coder).unwrap(), Role::Agent);
    }

    #[test]
    fn tester_membership_backend_matrix() -> Result<()> {
        use crate::db::session_store::{Stores, TaskMembership, WorkerDirectory};
        use crate::super_agent::store::TaskDatabase;
        use crate::super_agent::{
            AgentStatus, EventType, NewEvent, StatePolicy, TaskSpec, TaskStore,
        };
        use std::sync::Arc;

        fn check<D: TaskDatabase + TaskMembership>(
            store: &TaskStore<D>,
            generation: &str,
        ) -> Result<String> {
            let task = store.create_task(
                "router",
                TaskSpec {
                    title: "Membership".into(),
                    workspace: store.data_dir().into(),
                    targets: vec![],
                    goal: "bind an admitted Tester".into(),
                    requirements: vec![],
                    acceptance_criteria: vec![],
                    constraints: vec![],
                    out_of_scope: vec![],
                    target_branch: None,
                    repository_target_branches: Default::default(),
                },
                "create",
            )?;
            assert_eq!(task.tester.agent_status, AgentStatus::Idle);
            assert!(task.tester.session_id.is_none());
            let bind = |role, id, token| store.bind_member(&task.task_id, role, id, token);
            assert!(bind(MemberRole::Tester, "child", "stale").is_err());
            assert!(bind(MemberRole::Tester, "router", generation).is_err());
            assert!(bind(MemberRole::Tester, "missing", generation).is_err());
            bind(MemberRole::Tester, "child", generation)?;
            bind(MemberRole::Tester, "child", generation)?;
            assert!(bind(MemberRole::Reviewer, "child", generation).is_err());
            assert!(store
                .set_sessions(&task.task_id, Some("child"), None)
                .is_err());
            assert!(store.replace_coder_session(&task.task_id, "child").is_err());
            let foreign = store.create_task("other", task.spec.clone(), "foreign")?;
            assert!(store
                .bind_member(&foreign.task_id, MemberRole::Tester, "child", generation)
                .is_err());
            let second = store.create_task("router", task.spec.clone(), "second")?;
            assert!(store
                .bind_member(&second.task_id, MemberRole::Tester, "child", generation)
                .is_err());
            assert_eq!(
                membership(store.db(), "child")?,
                Some((task.task_id.clone(), MemberRole::Tester))
            );
            store.apply_event(
                &task.task_id,
                NewEvent {
                    session_id: Some("child".into()),
                    run_id: None,
                    event_type: EventType::SessionInterrupted,
                    causation_id: None,
                    operation_id: "interrupt".into(),
                    payload: serde_json::json!({}),
                },
                &StatePolicy::default(),
            )?;
            let saved = store.get_task(&task.task_id)?.unwrap();
            assert_eq!(saved.tester.session_id.as_deref(), Some("child"));
            assert_eq!(saved.tester.agent_status, AgentStatus::Interrupted);
            assert_eq!(saved.reviewer.agent_status, AgentStatus::Idle);
            Ok(task.task_id)
        }

        let tmp = tempfile::tempdir()?;
        let split = Arc::new(Stores::open(tmp.path())?);
        let router = split.create("router", Default::default())?;
        split.create("other", Default::default())?;
        let child = split.create("child", Default::default())?;
        split.task_write("fixture owner", |tx| {
            tx.execute(
                "INSERT INTO deepseek_code_child_owners VALUES(?1,?2,'{}')",
                [child.incarnation(), router.incarnation()],
            )?;
            Ok(())
        })?;
        let tasks = TaskStore::new(split.clone(), tmp.path().into());
        let id = check(&tasks, child.incarnation())?;
        child.set_archived(true)?;
        assert_eq!(membership(&split, "child")?, None);
        assert!(tasks
            .bind_member(&id, MemberRole::Tester, "child", child.incarnation())
            .is_err());
        child.delete()?;
        let new = split.create("child", Default::default())?;
        split.task_write("fixture new owner", |tx| {
            tx.execute(
                "INSERT INTO deepseek_code_child_owners VALUES(?1,?2,'{}')",
                [new.incarnation(), router.incarnation()],
            )?;
            Ok(())
        })?;
        assert_eq!(membership(&split, "child")?, None);
        assert!(tasks
            .bind_member(&id, MemberRole::Tester, "child", new.incarnation())
            .is_err());

        let path = tmp.path().join("shared.db");
        let db = Arc::new(DbManager::new(path.clone())?);
        db.init()?;
        let insert = "INSERT INTO deepseek_code_conversations(id,created_at,updated_at) VALUES(?1,'now','now')";
        db.task_write("fixture", |tx| {
            for id in ["router", "child", "other"] {
                tx.execute(insert, [id])?;
            }
            Ok(())
        })?;
        let owner = crate::native_engine::child_session::ChildOwnership {
            parent_session_id: "router".into(),
            agent_type: "fixture".into(),
            description: "test".into(),
            mode: "background".into(),
            status: "starting".into(),
            job_id: None,
            created_at: "now".into(),
            updated_at: "now".into(),
            last_error: None,
        };
        let pair = db.worker_pair("router", "child")?;
        db.save_child_owner(&pair, &owner)?;
        let generation = pair.child_incarnation();
        let tasks = TaskStore::new(db.clone(), tmp.path().into());
        let id = check(&tasks, generation)?;
        drop(tasks);
        drop(db);
        let db = Arc::new(DbManager::new(path)?);
        db.init()?;
        assert_eq!(
            membership(&db, "child")?,
            Some((id.clone(), MemberRole::Tester))
        );
        db.task_write("archive", |tx| {
            tx.execute(
                "UPDATE deepseek_code_conversations SET archived=1 WHERE id='child'",
                [],
            )?;
            Ok(())
        })?;
        assert_eq!(membership(&db, "child")?, None);
        let new: String = db.task_write("replace child", |tx| {
            tx.execute(
                "DELETE FROM deepseek_code_conversations WHERE id='child'",
                [],
            )?;
            tx.execute(insert, ["child"])?;

            Ok(tx.query_row(
                "SELECT incarnation FROM deepseek_code_conversations WHERE id='child'",
                [],
                |r| r.get(0),
            )?)
        })?;
        assert_ne!(generation, new);
        assert!(db.save_child_owner(&pair, &owner).is_err());
        db.save_child_owner(&db.worker_pair("router", "child")?, &owner)?;
        assert_eq!(membership(&db, "child")?, None);
        let tasks = TaskStore::new(db, tmp.path().into());
        assert!(tasks
            .bind_member(&id, MemberRole::Tester, "child", &new)
            .is_err());
        tasks.db().task_write("replace Router", |tx| {
            tx.execute(
                "DELETE FROM deepseek_code_conversations WHERE id='router'",
                [],
            )?;
            tx.execute(insert, ["router"])?;
            Ok(())
        })?;
        let fresh = tasks.create_task(
            "router",
            tasks.get_task(&id)?.unwrap().spec,
            "new-router-task",
        )?;
        assert!(tasks
            .bind_member(&fresh.task_id, MemberRole::Tester, "child", &new)
            .is_err());
        Ok(())
    }

    #[test]
    fn set_waits_for_another_writer_instead_of_failing() {
        use std::time::{Duration, Instant};
        let (_temp, db) = fixture();
        let session = uuid::Uuid::new_v4().to_string();
        db.create(&session, Default::default()).unwrap();
        let path = db
            .data_dir()
            .join("data/sessions")
            .join(&session)
            .join("session.db");
        let (holder, release) = crate::db::test_support::hold_write_lock(path);
        let releaser =
            crate::db::test_support::release_after(release, holder, Duration::from_secs(6));
        let started = Instant::now();
        set(&db, &session, Role::Router).unwrap();
        assert!(
            started.elapsed() >= Duration::from_secs(5),
            "set returned after {:?}",
            started.elapsed()
        );
        releaser.join().unwrap();
        assert_eq!(load(&db, &session).unwrap(), Role::Router);
    }
}
