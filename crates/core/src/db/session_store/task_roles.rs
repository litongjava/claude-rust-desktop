//! Router role is a local setting. Membership is granted by G to one incarnation.
use super::{owned::Backend, settings, SessionRepository, Stores};
use crate::{
    db::DbManager,
    super_agent::{role::MemberRole, Role},
};
use anyhow::{Context, Result};
use rusqlite::OptionalExtension;
use std::sync::Arc;

impl SessionRepository<'_> {
    pub(crate) fn role(&self) -> Result<Role> {
        match &self.0 {
            Backend::Admitted(s) => s.read(|r| {
                Ok(r.setting(settings::ROLE).context("Unknown role in session settings")?.unwrap_or_default())
            }),
            Backend::Shared(_, _) => self.read(|c, id| {
                match super::state::local(c, &format!("super-agent.role.{id}"))?.as_deref() {
                    None | Some("") => Ok(Role::Agent),
                    Some(raw) => Role::parse(raw),
                }
            }),
        }
    }
    pub(crate) fn set_role(&self, role: Role) -> Result<()> {
        let deadline = crate::db::STARTUP_WRITE_DEADLINE;
        match &self.0 {
            Backend::Admitted(s) => {
                let _lock = s.stores.key_lock(&s.key, false, false)?;
                s.write_locked_with_deadline("session role", deadline, |w| {
                    w.set_setting(settings::ROLE, &role)
                })
            }
            Backend::Shared(db, id) => db.with_conn(|c| {
                crate::db::write_tx(c, "session role", deadline, |tx| {
                    super::state::set_local(tx, &format!("super-agent.role.{id}"), role.as_str())
                })
            })?,
        }
    }
}

impl Stores {
    pub(crate) fn member_router(&self, task: &str) -> Result<super::SessionDb> {
        let (id, incarnation): (String, String) = self.global().read(|c| {
            Ok(c.query_row(
                "SELECT session_id,incarnation FROM deepseek_code_sa_member_sessions WHERE task_id=?1 AND role='router'",
                [task], |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })?;
        self.open_recorded(&id, &incarnation)
    }

    pub(crate) fn recorded_task_member(
        &self,
        task: &str,
        role: MemberRole,
        id: &str,
    ) -> Result<String> {
        self.global().read(|conn| {
            Ok(conn.query_row("SELECT incarnation FROM deepseek_code_sa_member_sessions WHERE task_id=?1 AND role=?2 AND session_id=?3",
                [task, role.as_str(), id], |row| row.get(0))?)
        })
    }
}

pub trait TaskMembership {
    fn member_session(&self, id: &str) -> Result<Option<(String, MemberRole)>>;
}
impl<D: TaskMembership> TaskMembership for Arc<D> {
    fn member_session(&self, id: &str) -> Result<Option<(String, MemberRole)>> {
        self.as_ref().member_session(id)
    }
}
fn current_member(
    conn: &rusqlite::Connection,
    id: &str,
    incarnation: Option<&str>,
) -> Result<Option<(String, MemberRole)>> {
    let row = conn.query_row(
        "SELECT m.task_id,m.role FROM deepseek_code_sa_member_sessions m
         JOIN deepseek_code_sa_tasks t ON t.task_id=m.task_id
         JOIN deepseek_code_conversations c ON (c.id,c.incarnation)=(m.session_id,m.incarnation)
         WHERE m.session_id=?1 AND (?2 IS NULL OR m.incarnation=?2) AND (
             (m.role='coder' AND t.coder_session_id=m.session_id) OR
             (m.role='reviewer' AND t.reviewer_session_id=m.session_id) OR
             (m.role='tester' AND t.tester_session_id=m.session_id AND c.archived=0 AND EXISTS(
                 SELECT 1 FROM deepseek_code_sa_member_sessions r JOIN deepseek_code_conversations p
                 ON (p.id,p.incarnation)=(r.session_id,r.incarnation)
                 WHERE r.task_id=t.task_id AND r.role='router' AND p.id=t.router_session_id AND p.archived=0)))
         ORDER BY t.updated_at DESC,t.rowid DESC LIMIT 1",
        rusqlite::params![id, incarnation],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ).optional()?;
    row.map(|(task, role)| Ok((task, MemberRole::parse(&role)?)))
        .transpose()
}

impl TaskMembership for Stores {
    fn member_session(&self, id: &str) -> Result<Option<(String, MemberRole)>> {
        let incarnation = self
            .selected
            .as_ref()
            .filter(|a| a.session == id)
            .map(|a| a.incarnation.as_str());
        self.global()
            .read_directory_row(id, |c| current_member(c, id, incarnation))
    }
}

impl TaskMembership for DbManager {
    fn member_session(&self, id: &str) -> Result<Option<(String, MemberRole)>> {
        self.with_conn(|c| current_member(c, id, None))?
    }
}
