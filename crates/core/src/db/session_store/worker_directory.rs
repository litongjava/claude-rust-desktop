//! Directory registrations spanning an IPC wait retain both session identities.
use super::{SessionAccess, Stores};
use crate::{
    db::{conversation_repo::ConversationRow, DbManager},
    native_engine::child_session::{ChildOwnership, OWNER_KEY_PREFIX},
    runtime::SessionStore,
    services::session_parking::ParkedSession,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct WorkerPair {
    parent: String,
    child: String,
    store_uuid: Option<String>,
    parent_incarnation: String,
    child_incarnation: String,
}

pub trait WorkerDirectory: SessionAccess {
    fn worker_pair(&self, parent: &str, child: &str) -> Result<WorkerPair>;
    fn save_child_owner(&self, pair: &WorkerPair, record: &ChildOwnership) -> Result<()>;
    fn child_owner(&self, child: &str) -> Result<Option<ChildOwnership>>;
    fn park_worker(&self, pair: &WorkerPair, record: &ParkedSession) -> Result<()>;
    fn parked_workers(&self, parent: &str) -> Result<Vec<ParkedSession>>;
    fn parked_metadata(&self, id: &str) -> Result<Option<ConversationRow>>;
    fn parking_workspace(
        self: &Arc<Self>,
        parent: &str,
        child: &str,
        root: &Path,
    ) -> Result<PathBuf>;
}

impl WorkerPair {
    pub(crate) fn hold_for_resume(&self, stores: &Stores) -> Result<impl Drop> {
        let (parent, child) = (&self.parent_incarnation, &self.child_incarnation);
        // Opening an old shard needs its exclusive lifecycle lock. Upgrade each
        // recorded incarnation separately, then verify both under the shared pair.
        stores.open_recorded(&self.parent, parent)?;
        stores.open_recorded(&self.child, child)?;
        self.hold(stores)
    }

    pub(crate) fn hold(&self, stores: &Stores) -> Result<impl Drop> {
        let parent = super::layout::storage_key(&self.parent)?;
        let child = super::layout::storage_key(&self.child)?;
        let guards = stores.group_access(vec![(&parent, false, false), (&child, false, false)])?;
        stores
            .global()
            .read(|c| self.verify(stores, c).map(|_| ()))?;
        Ok(guards)
    }

    pub fn child_incarnation(&self) -> &str {
        &self.child_incarnation
    }

    fn verify<'a>(&'a self, stores: &Stores, tx: &Connection) -> Result<(&'a str, &'a str)> {
        ensure!(
            self.store_uuid.as_deref() == Some(stores.global().store_uuid()),
            "Worker data root changed"
        );
        self.verify_sessions(tx)
    }

    fn verify_sessions(&self, tx: &Connection) -> Result<(&str, &str)> {
        let (parent, child) = (&self.parent_incarnation, &self.child_incarnation);
        let current: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM deepseek_code_conversations p, deepseek_code_conversations c
            WHERE p.id=?1 AND c.id=?2 AND p.incarnation=?3 AND c.incarnation=?4 AND p.archived=0 AND c.archived=0)",
            params![self.parent,self.child,parent,child], |r| r.get(0))?;
        ensure!(
            current,
            "Parent or child session incarnation changed or was archived during registration"
        );
        Ok((parent, child))
    }
}

fn worker_pair(
    conn: &Connection,
    parent: &str,
    child: &str,
    store_uuid: Option<String>,
) -> Result<WorkerPair> {
    Ok(conn.query_row(
        "SELECT p.incarnation,c.incarnation FROM deepseek_code_conversations p, deepseek_code_conversations c
         WHERE p.id=?1 AND c.id=?2 AND p.archived=0 AND c.archived=0",
        [parent, child],
        |row| Ok(WorkerPair {
            parent: parent.into(), child: child.into(), store_uuid,
            parent_incarnation: row.get(0)?, child_incarnation: row.get(1)?,
        }),
    )?)
}

impl WorkerDirectory for Stores {
    fn worker_pair(&self, parent: &str, child: &str) -> Result<WorkerPair> {
        let pair = self
            .global()
            .read(|c| worker_pair(c, parent, child, Some(self.global().uuid.clone())))?;
        self.check_selected(parent, &pair.parent_incarnation)?;
        self.check_selected(child, &pair.child_incarnation)?;
        Ok(pair)
    }
    fn save_child_owner(&self, pair: &WorkerPair, record: &ChildOwnership) -> Result<()> {
        ensure!(
            record.parent_session_id == pair.parent && pair.parent != pair.child,
            "Child ownership mismatch"
        );
        let encoded = serde_json::to_string(record)?;
        self.global().write("record child ownership", &pair.child, false, |tx| {
            let (p,c) = pair.verify(self,tx)?;
            let rows = tx.execute("INSERT INTO deepseek_code_child_owners(child_incarnation,parent_incarnation,record) VALUES(?1,?2,?3)
                ON CONFLICT(child_incarnation) DO UPDATE SET record=excluded.record WHERE parent_incarnation=excluded.parent_incarnation",
                params![c,p,encoded])?;
            ensure!(rows == 1, "Child belongs to another owner");
            Ok(())
        })
    }
    fn child_owner(&self, child: &str) -> Result<Option<ChildOwnership>> {
        let raw: Option<(String,Option<String>)> = self.global().read(|c| Ok(c.query_row("SELECT o.record,p.id FROM deepseek_code_conversations child
            JOIN deepseek_code_child_owners o ON o.child_incarnation=child.incarnation LEFT JOIN deepseek_code_conversations p ON p.incarnation=o.parent_incarnation
            WHERE child.id=?1", [child], |r| Ok((r.get(0)?,r.get(1)?))).optional()?))?;
        raw.map(|(record, parent)| {
            let owner: ChildOwnership = serde_json::from_str(&record)?;
            ensure!(
                parent.as_deref() == Some(&owner.parent_session_id),
                "Child's recorded parent is unavailable"
            );
            Ok(owner)
        })
        .transpose()
    }
    fn park_worker(&self, pair: &WorkerPair, record: &ParkedSession) -> Result<()> {
        ensure!(
            record.parent_session_id == pair.parent && record.session_id == pair.child,
            "Parked session ownership mismatch"
        );
        self.global().write("register parked session", &pair.child, false, |tx| {
            let (p,c)=pair.verify(self,tx)?;
            tx.execute("INSERT INTO deepseek_code_parked_sessions(parent_incarnation,child_incarnation,initial_worker_id,created_at)
                VALUES(?1,?2,?3,?4) ON CONFLICT(parent_incarnation,child_incarnation)
                DO UPDATE SET initial_worker_id=excluded.initial_worker_id,created_at=excluded.created_at",
                params![p,c,record.initial_worker_id,record.created_at])?;
            Ok(())
        })
    }
    fn parked_workers(&self, parent: &str) -> Result<Vec<ParkedSession>> {
        self.global().read(|c|{
            let mut q=c.prepare("SELECT p.id,c.id,s.initial_worker_id,s.created_at FROM deepseek_code_conversations p
                JOIN deepseek_code_parked_sessions s ON s.parent_incarnation=p.incarnation JOIN deepseek_code_conversations c ON c.incarnation=s.child_incarnation
                WHERE p.id=?1 ORDER BY c.id")?;
            let rows=q.query_map([parent],|r|Ok(ParkedSession {parent_session_id:r.get(0)?,session_id:r.get(1)?,initial_worker_id:r.get(2)?,created_at:r.get(3)?}))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
    fn parked_metadata(&self, id: &str) -> Result<Option<ConversationRow>> {
        self.conversation_metadata(id)
    }
    fn parking_workspace(
        self: &Arc<Self>,
        parent: &str,
        child: &str,
        root: &Path,
    ) -> Result<PathBuf> {
        let store = SessionStore::new(self.clone());
        store.resume(parent)?;
        store.resume(child)?;
        store.workspace(child, root)
    }
}

fn save_shared(db: &DbManager, key: &str, encoded: &str) -> Result<()> {
    db.with_conn(|c|crate::db::write_tx(c,"save worker registration",crate::db::STARTUP_WRITE_DEADLINE,|tx|{
        tx.execute("INSERT INTO deepseek_code_peripheral_settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[key,encoded])?;
        Ok(())
    }))?
}

impl WorkerDirectory for DbManager {
    fn worker_pair(&self, parent: &str, child: &str) -> Result<WorkerPair> {
        self.with_conn(|c| worker_pair(c, parent, child, None))?
    }
    fn save_child_owner(&self, pair: &WorkerPair, record: &ChildOwnership) -> Result<()> {
        ensure!(
            record.parent_session_id == pair.parent && pair.parent != pair.child,
            "Child ownership mismatch"
        );
        let key = format!("{OWNER_KEY_PREFIX}{}", pair.child);
        let mut value = serde_json::to_value(record)?;
        value["child_incarnation"] = serde_json::json!(pair.child_incarnation);
        value["parent_incarnation"] = serde_json::json!(pair.parent_incarnation);
        let encoded = serde_json::to_string(&value)?;
        self.with_conn(|c| crate::db::write_tx(c, "record child ownership", crate::db::STARTUP_WRITE_DEADLINE, |tx| {
            pair.verify_sessions(tx)?;
            let changed = tx.execute(
                "INSERT INTO deepseek_code_peripheral_settings(key,value) VALUES(?1,?2)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value
                 WHERE json_extract(value,'$.child_incarnation') IS NOT ?3 OR json_extract(value,'$.parent_incarnation')=?4",
                params![key, encoded, pair.child_incarnation, pair.parent_incarnation],
            )?;
            ensure!(changed == 1, "Child belongs to another owner");
            Ok(())
        }))?
    }
    fn child_owner(&self, child: &str) -> Result<Option<ChildOwnership>> {
        let raw: Option<String> = self.with_conn(|c| {
            c.query_row(
                "SELECT value FROM deepseek_code_peripheral_settings WHERE key=?1",
                [format!("{OWNER_KEY_PREFIX}{child}")],
                |r| r.get(0),
            )
            .optional()
        })??;
        raw.map(|v| Ok(serde_json::from_str(&v)?)).transpose()
    }
    fn park_worker(&self, pair: &WorkerPair, record: &ParkedSession) -> Result<()> {
        ensure!(
            record.parent_session_id == pair.parent && record.session_id == pair.child,
            "Parked session ownership mismatch"
        );
        save_shared(
            self,
            &format!("parked-session:{}:{}", pair.parent, pair.child),
            &serde_json::to_string(record)?,
        )
    }
    fn parked_workers(&self, parent: &str) -> Result<Vec<ParkedSession>> {
        let raw = self.with_conn(|c| -> rusqlite::Result<Vec<String>> {
            let mut q =
                c.prepare("SELECT value FROM deepseek_code_peripheral_settings WHERE key LIKE ?1 ORDER BY key")?;
            let rows = q.query_map([format!("parked-session:{parent}:%")], |r| r.get(0))?;
            rows.collect()
        })??;
        raw.iter().map(|v| Ok(serde_json::from_str(v)?)).collect()
    }
    fn parked_metadata(&self, id: &str) -> Result<Option<ConversationRow>> {
        self.conversation_metadata(id)
    }
    fn parking_workspace(
        self: &Arc<Self>,
        parent: &str,
        child: &str,
        root: &Path,
    ) -> Result<PathBuf> {
        let store = SessionStore::new(self.clone());
        store.resume(parent)?;
        store.resume(child)?;
        store.workspace(child, root)
    }
}

#[derive(serde::Deserialize)]
pub struct AgentChild {
    pub parent_session_id: String,
    pub agent_type: String,
    #[serde(default)]
    pub description: String,
}

impl Stores {
    /// A registered worker or a foreground execution child with its own delegation progress.
    pub fn agent_children(&self, parent: Option<&str>) -> Result<Vec<(String, String, AgentChild)>> {
        let candidates = self.global().read(|c| {
            let mut query = c.prepare("SELECT c.id,c.incarnation,p.id,o.record FROM deepseek_code_child_owners o
                JOIN deepseek_code_conversations p ON p.incarnation=o.parent_incarnation
                JOIN deepseek_code_conversations c ON c.incarnation=o.child_incarnation
                WHERE (?1 IS NULL OR p.id=?1) AND p.archived=0 AND c.archived=0
                UNION ALL SELECT c.id,c.incarnation,p.id,NULL FROM deepseek_code_session_execution_parents e
                JOIN deepseek_code_conversations p ON (p.id,p.incarnation)=(e.parent_id,e.parent_incarnation)
                JOIN deepseek_code_conversations c ON c.id=e.child_id
                WHERE (?1 IS NULL OR p.id=?1) AND p.archived=0 AND c.archived=0
                AND NOT EXISTS (SELECT 1 FROM deepseek_code_child_owners o WHERE o.child_incarnation=c.incarnation)
                ORDER BY 1")?;
            let rows = query.query_map([parent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let mut children = Vec::new();
        for (id, incarnation, parent, record) in candidates {
            let agent: AgentChild = if let Some(raw) = record {
                serde_json::from_str(&raw)?
            } else {
                let Some(child) = self.selected_child(&id, &incarnation)? else { continue };
                let Some(progress) = child.read(|r| r.setting(super::settings::CHILD_PROGRESS))? else { continue };
                if progress.get("session_id").and_then(|id| id.as_str()) != Some(&id) { continue }
                let mut agent: AgentChild = serde_json::from_value(serde_json::Value::Object(progress))?;
                if let Some(description) = child.read(|r| r.setting(super::settings::AGENT_DESCRIPTION))? {
                    agent.description = description;
                }
                agent
            };
            ensure!(agent.parent_session_id == parent, "Child ownership mismatch");
            children.push((id, incarnation, agent));
        }
        Ok(children)
    }

    pub(crate) fn hold_job_participants(
        &self,
        parent: (&str, &str),
        execution: (&str, &str),
        child: Option<&(String, String)>,
    ) -> Result<Vec<std::fs::File>> {
        let mut keys = vec![
            super::layout::storage_key(parent.0)?,
            super::layout::storage_key(execution.0)?,
        ];
        if let Some((id, _)) = child {
            keys.push(super::layout::storage_key(id)?);
        }
        keys.sort();
        keys.dedup();
        let guards =
            self.group_access(keys.iter().map(|k| (k.as_str(), false, false)).collect())?;
        self.check_job_participants(parent, execution, child)?;
        Ok(guards)
    }

    pub(crate) fn check_job_participants(
        &self,
        parent: (&str, &str),
        target: (&str, &str),
        child: Option<&(String, String)>,
    ) -> Result<()> {
        self.global().read(|c| {
            let snapshot = c.unchecked_transaction()?;
            let mut visible = snapshot
                .prepare_cached("SELECT 1 FROM deepseek_code_conversations WHERE id=?1 AND incarnation=?2")?;
            ensure!(
                visible.exists([parent.0, parent.1])?,
                "Task belongs to another session incarnation"
            );
            ensure!(
                visible.exists([target.0, target.1])?,
                "Task execution session has changed"
            );
            if let Some((id, incarnation)) = child {
                ensure!(
                    visible.exists([id, incarnation])?,
                    "Owned child has changed"
                );
            }
            Ok(())
        })
    }

    pub(crate) fn recorded_child_jobs(
        &self,
        parent: &str,
        incarnation: &str,
    ) -> Result<Vec<(String, String, ChildOwnership)>> {
        self.global().read(|c| {
            let mut q = c.prepare(
                "SELECT child.id, child.incarnation, owner.record FROM deepseek_code_child_owners owner
                 JOIN deepseek_code_conversations child ON child.incarnation=owner.child_incarnation
                 WHERE owner.parent_incarnation=?1",
            )?;
            let mut rows = q.query([incarnation])?;
            let mut jobs = Vec::new();
            while let Some(row) = rows.next()? {
                let owner: ChildOwnership = serde_json::from_str(&row.get::<_, String>(2)?)?;
                ensure!(
                    owner.parent_session_id == parent,
                    "Descendant has conflicting parent identity"
                );
                jobs.push((row.get(0)?, row.get(1)?, owner));
            }
            Ok(jobs)
        })
    }
}
impl DbManager {
    pub(crate) fn child_jobs(&self, parent: &str) -> Result<Vec<(String, ChildOwnership)>> {
        let rows = self.with_conn(|c| -> rusqlite::Result<Vec<(String, String)>> {
            let mut q = c.prepare(
                "SELECT key,value FROM deepseek_code_peripheral_settings WHERE key LIKE 'child-owner.%'",
            )?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        })??;
        let mut found = Vec::new();
        for (key, raw) in rows {
            let owner: ChildOwnership = serde_json::from_str(&raw)?;
            if owner.parent_session_id == parent {
                found.push((
                    key.strip_prefix(OWNER_KEY_PREFIX)
                        .context("Invalid child owner key")?
                        .into(),
                    owner,
                ));
            }
        }
        Ok(found)
    }
}

impl Stores {
    pub(crate) fn workspace_sessions(&self) -> Result<Vec<(String, String, String)>> {
        self.global().read(|c| {
            let mut q = c.prepare("SELECT id, incarnation, workspace_path FROM deepseek_code_conversations WHERE workspace_path IS NOT NULL
                UNION SELECT c.id,c.incarnation,coalesce(w.path,p.workspace_path) FROM deepseek_code_conversations c
                JOIN deepseek_code_projects p ON p.id=c.project_id LEFT JOIN deepseek_code_conversation_worktrees w ON w.conversation_id=c.id AND w.project_id=p.id
                WHERE coalesce(w.path,p.workspace_path) IS NOT NULL
                UNION SELECT c.id,c.incarnation,f.path FROM deepseek_code_conversations c
                JOIN deepseek_code_project_folders f ON f.project_id=c.project_id WHERE f.sort_order>0")?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    pub(crate) fn cleanup_members(
        &self,
        task: &crate::super_agent::model::TaskRecord,
    ) -> Result<Vec<(String, String)>> {
        self.global().read(|c| {
            let mut q = c.prepare("SELECT incarnation FROM deepseek_code_sa_member_sessions WHERE task_id=?1 AND role=?2 AND session_id=?3")?;
            let mut members = Vec::new();
            for (role, id) in [("coder", &task.coder.session_id), ("reviewer", &task.reviewer.session_id), ("tester", &task.tester.session_id)] {
                if let Some(id) = id {
                    let incarnation = q.query_row([&task.task_id, role, id], |r| r.get(0))
                        .with_context(|| format!("Missing recorded {role} incarnation for {id}"))?;
                    members.push((id.clone(), incarnation));
                }
            }
            Ok(members)
        })
    }
}
impl Stores {
    pub(crate) fn register_background_agent(
        &self,
        job: &str,
        record: &serde_json::Value,
    ) -> Result<()> {
        let text = |key: &str| {
            record[key]
                .as_str()
                .context("Missing background registration field")
        };
        self.global().write("register background agent",job,false,|tx|{
            ensure!(tx.execute("INSERT INTO deepseek_code_background_agents(job,parent_incarnation,child_incarnation,agent_type,description,started_at)
                SELECT ?1,p.incarnation,c.incarnation,?4,?5,?6 FROM deepseek_code_child_owners o
                JOIN deepseek_code_conversations p ON p.incarnation=o.parent_incarnation JOIN deepseek_code_conversations c ON c.incarnation=o.child_incarnation
                WHERE p.id=?2 AND c.id=?3 AND json_extract(o.record,'$.job_id')=?1",params![job,text("parent")?,text("session_id")?,text("agent_type")?,text("description")?,text("started_at")?])?==1,"Background worker registration changed");
            Ok(())
        })
    }
    pub fn background_agents(
        &self,
        job: Option<&str>,
        child: Option<&str>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        self.global().read(|c|{
            let mut q=c.prepare("SELECT a.job,p.id,c.id,a.agent_type,a.description,a.started_at FROM deepseek_code_background_agents a
                JOIN deepseek_code_conversations p ON p.incarnation=a.parent_incarnation JOIN deepseek_code_conversations c ON c.incarnation=a.child_incarnation
                WHERE (?1 IS NULL OR a.job=?1) AND (?2 IS NULL OR c.id=?2) ORDER BY a.started_at,a.job")?;
            let rows=q.query_map(params![job,child],|r|Ok((r.get(0)?,serde_json::json!({"parent":r.get::<_,String>(1)?,"session_id":r.get::<_,String>(2)?,"agent_type":r.get::<_,String>(3)?,"description":r.get::<_,String>(4)?,"started_at":r.get::<_,String>(5)?}))))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
    pub fn background_agent(&self, job: &str) -> Result<Option<serde_json::Value>> {
        Ok(self
            .background_agents(Some(job), None)?
            .pop()
            .map(|(_, r)| r))
    }
}
impl DbManager {
    pub(crate) fn register_background_agent(
        &self,
        job: &str,
        record: &serde_json::Value,
    ) -> Result<()> {
        save_shared(
            self,
            &format!("background-agent.{job}"),
            &serde_json::to_string(record)?,
        )
    }
    pub fn background_agents(
        &self,
        job: Option<&str>,
        child: Option<&str>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let rows=self.with_conn(|c|->rusqlite::Result<Vec<(String,String)>>{
            let mut q=c.prepare("SELECT substr(key,18),value FROM deepseek_code_peripheral_settings WHERE key LIKE 'background-agent.%' AND (?1 IS NULL OR key='background-agent.'||?1) ORDER BY rowid")?;
            let rows=q.query_map([job],|r|Ok((r.get(0)?,r.get(1)?)))?;rows.collect()
        })??;
        let mut result = Vec::new();
        for (job, raw) in rows {
            let value: serde_json::Value = serde_json::from_str(&raw)?;
            if child.is_none_or(|c| value["session_id"] == c) {
                result.push((job, value));
            }
        }
        Ok(result)
    }
    pub fn background_agent(&self, job: &str) -> Result<Option<serde_json::Value>> {
        Ok(self
            .background_agents(Some(job), None)?
            .pop()
            .map(|(_, r)| r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::RuntimePaths;

    #[test]
    fn worker_pair_and_save_child_owner_use_prefixed_conversations_table() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
        let stores = paths.open_database().unwrap();
        let session_store = SessionStore::new(stores.clone());
        let parent = session_store.create(&workspace, "test-model", "test-provider").unwrap();
        let child = session_store.create(&workspace, "test-model", "test-provider").unwrap();

        let pair = stores.worker_pair(&parent, &child).unwrap();
        let _guard = pair.hold(&stores).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        let ownership = ChildOwnership {
            parent_session_id: parent.clone(),
            agent_type: "explore".into(),
            description: "check todos".into(),
            mode: "background".into(),
            status: "starting".into(),
            job_id: None,
            created_at: now.clone(),
            updated_at: now,
            last_error: None,
        };
        stores.save_child_owner(&pair, &ownership).unwrap();

        let loaded = stores.child_owner(&child).unwrap().expect("child owner saved");
        assert_eq!(loaded.parent_session_id, parent);
        assert_eq!(loaded.agent_type, "explore");
    }
}
