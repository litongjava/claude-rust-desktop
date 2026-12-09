//! Ownership-specific settings. S methods always participate in the caller's transaction.
use super::*;
use crate::permissions::PermissionMode;
use crate::services::{
    goal_proposals, permission_authority, session_goals, session_permission_mode,
};
use rusqlite::params;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy)]
pub enum GlobalSetting<'a> {
    MachinePreference(&'a str),
    AgentDefinition(&'a str),
    LearningRecord(&'a str),
    ProjectConfiguration(&'a str),
    TeamConfiguration(&'a str),
}
impl<'a> GlobalSetting<'a> {
    pub(super) fn parts(self) -> [&'a str; 2] {
        match self {
            Self::MachinePreference(k) => ["machine", k],
            Self::AgentDefinition(k) => ["agent", k],
            Self::LearningRecord(k) => ["learning", k],
            Self::ProjectConfiguration(k) => ["project", k],
            Self::TeamConfiguration(k) => ["team", k],
        }
    }
    fn raw(self, c: &Connection) -> Result<Option<String>> {
        Ok(c.query_row(
            "SELECT value FROM deepseek_code_global_settings WHERE domain=?1 AND name=?2",
            self.parts(),
            |r| r.get(0),
        )
        .optional()?)
    }

    pub(crate) fn read<T: DeserializeOwned>(self, c: &Connection) -> Result<Option<T>> {
        self.raw(c)?
            .map(|s| Ok(serde_json::from_str(&s)?))
            .transpose()
    }

    pub(crate) fn write_raw(self, c: &Connection, raw: &str) -> Result<()> {
        let [domain, name] = self.parts();
        c.execute("INSERT INTO deepseek_code_global_settings VALUES(?1,?2,?3) ON CONFLICT(domain,name) DO UPDATE SET value=excluded.value WHERE value<>excluded.value",
            [domain, name, raw])?;
        Ok(())
    }
}
impl GlobalDb {
    pub fn setting<T: DeserializeOwned>(&self, key: GlobalSetting<'_>) -> Result<Option<T>> {
        let raw = self.read(|c| key.raw(c))?;
        raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
    }
    pub fn set_setting<T: Serialize>(&self, key: GlobalSetting<'_>, value: &T) -> Result<()> {
        layout::allow_entry()?;
        let raw = serde_json::to_string(value)?;
        self.write("save global setting", key.parts()[1], false, |c| {
            key.write_raw(c, &raw)
        })
    }
    /// Import a preference once without replacing a concurrent explicit edit.
    pub(crate) fn initialize_setting<T: Serialize + DeserializeOwned>(
        &self,
        key: GlobalSetting<'_>,
        initial: &T,
    ) -> Result<T> {
        layout::allow_entry()?;
        let [domain, name] = key.parts();
        let raw = serde_json::to_string(initial)?;
        self.write("initialize global setting", name, false, |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO deepseek_code_global_settings(domain,name,value) VALUES(?1,?2,?3)",
                [domain, name, &raw],
            )?;
            let chosen: String = tx.query_row(
                "SELECT value FROM deepseek_code_global_settings WHERE domain=?1 AND name=?2",
                [domain, name],
                |r| r.get(0),
            )?;
            Ok(serde_json::from_str(&chosen)?)
        })
    }
    pub fn summary(&self, id: &str) -> Result<Option<Projection>> {
        self.read_directory_row(id, |c| {
            Ok(c.query_row(
                "SELECT content_revision,message_count,updated_at,last_turn_status,first_prompt,latest_prompt,
                 transcript_bytes,git_branch,request_count,input_tokens,output_tokens,total_tokens FROM deepseek_code_conversations WHERE id=?1",
                [id], Projection::from_row,
            ).optional()?)
        })
    }
}

pub(super) fn local(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT value FROM deepseek_code_peripheral_settings WHERE key=?1",
        [key],
        |r| r.get(0),
    )
    .optional()?)
}
pub(super) fn set_local(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute("INSERT INTO deepseek_code_peripheral_settings VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE value<>excluded.value",[key,value])?;
    Ok(())
}
fn session_id(c: &Connection) -> Result<String> {
    Ok(c.query_row("SELECT id FROM deepseek_code_manifest", [], |r| r.get(0))?)
}

impl SessionRead<'_> {
    pub fn goal(&self) -> Result<Option<session_goals::Goal>> {
        session_goals::active_conn(self.0, &session_id(self.0)?)
    }
    pub fn goal_proposals(&self) -> Result<goal_proposals::ProposalState> {
        goal_proposals::read(self.0, &session_id(self.0)?)
    }
    pub fn agent_mode(&self) -> Result<Option<PermissionMode>> {
        local(
            self.0,
            &format!("cli.permission-mode.{}", session_id(self.0)?),
        )?
        .map(|s| session_permission_mode::parse(&s))
        .transpose()
    }
    pub fn plan_returns_to_bypass(&self, bypass_available: bool) -> Result<bool> {
        Ok(bypass_available
            && self.agent_mode()? == Some(PermissionMode::PlanMode)
            && local(
                self.0,
                &format!("plan.return-bypass.{}", session_id(self.0)?),
            )?
            .as_deref()
                == Some("true"))
    }
    pub fn git_branch(&self) -> Result<Option<String>> {
        local(self.0, "git.branch")
    }
    pub fn edit_tool_profile(&self) -> Result<Option<crate::services::customization::EditToolProfile>> {
        Ok(local(self.0, "session.edit_tool_profile")?
            .as_deref()
            .and_then(crate::services::customization::EditToolProfile::parse))
    }
    pub fn approved_plan_boundary(&self) -> Result<Option<String>> {
        Ok(self.0.query_row("SELECT m.id FROM deepseek_code_messages m JOIN deepseek_code_approved_plan_boundaries b ON b.message_id=m.id ORDER BY sort_order DESC,m.rowid DESC LIMIT 1",[],|r|r.get(0)).optional()?)
    }
    pub fn message_metadata(&self, id: &str) -> Result<Option<Value>> {
        read_metadata(self.0, "deepseek_code_message_metadata", "message_id", id)
    }
    pub fn request_metadata(&self, id: &str) -> Result<Option<Value>> {
        read_metadata(self.0, "deepseek_code_request_metadata", "request_id", id)
    }
}
impl SessionDb {
    /// Returns this session's locked edit tool profile.
    ///
    /// - If already stored in `deepseek_code_peripheral_settings`, returns it unchanged
    ///   (preserving behavior across resume, model switches, and forks).
    /// - If absent and the session already has prior model requests or assistant
    ///   messages, treats it as a resumed legacy session (`Legacy`) without changing it.
    /// - If absent on a fresh session, locks `EditToolProfile::from_model(model)`.
    pub fn resolve_edit_tool_profile(
        &self,
        model: &str,
        current_assistant_id: Option<&str>,
    ) -> Result<crate::services::customization::EditToolProfile> {
        use crate::services::customization::EditToolProfile;
        if let Some(existing) = self.read(|r| r.edit_tool_profile())? {
            return Ok(existing);
        }
        let has_prior_turn = self.read(|r| {
            let has_req: bool = r
                .0
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM deepseek_code_model_requests LIMIT 1)",
                    [],
                    |row| row.get(0),
                )?;
            if has_req {
                return Ok(true);
            }
            // Exclude the current turn's own placeholder assistant message (inserted
            // before `prepare_turn` runs on fresh CLI/Desktop turns).
            let has_assistant: bool = r.0.query_row(
                "SELECT EXISTS(SELECT 1 FROM deepseek_code_messages WHERE role='assistant' AND (?1 IS NULL OR id != ?1) LIMIT 1)",
                [current_assistant_id],
                |row| row.get(0),
            )?;
            Ok(has_assistant)
        })?;
        if has_prior_turn {
            return Ok(EditToolProfile::Legacy);
        }
        let profile = EditToolProfile::from_model(model);
        self.write_named("save edit tool profile", |w| {
            if local(w.0, "session.edit_tool_profile")?.is_none() {
                set_local(w.0, "session.edit_tool_profile", profile.as_str())?;
            }
            Ok(())
        })?;
        Ok(self
            .read(|r| r.edit_tool_profile())?
            .unwrap_or(profile))
    }

    pub fn approve_plan(&self, content: &str) -> Result<String> {
        let _locks = self.hold_incarnation()?;
        let memory = crate::services::memory_files::prompt::Admission::session(self)?;
        self.write_locked("approve plan", |w| {
            let message = w.plan_marker(content, &memory)?;
            permission_authority::record_conn(
                w.0,
                w.1,
                permission_authority::Source::ApprovedPlan,
                &Value::String(content.into()),
            )?;
            Ok(message)
        })
    }
}

impl SessionWrite<'_> {
    pub fn set_goal(&self, condition: &str) -> Result<session_goals::Goal> {
        session_goals::set_conn(self.0, self.1, condition)
    }
    pub fn clear_goal(&self) -> Result<bool> {
        session_goals::clear_conn(self.0, self.1)
    }
    pub fn save_goal_proposals(
        &self,
        expected: &goal_proposals::ProposalState,
        state: &goal_proposals::ProposalState,
    ) -> Result<()> {
        ensure!(
            goal_proposals::read(self.0, self.1)? == *expected,
            "Goal proposal state changed"
        );
        goal_proposals::save_state(self.0, self.1, state)
    }
    pub fn set_agent_mode(&self, mode: PermissionMode) -> Result<()> {
        self.set_agent_mode_from(mode, PermissionMode::AskPermissions, true)
    }
    /// Include the host's effective mode and capability when they differ from persisted state.
    pub fn set_agent_mode_from(
        &self,
        mode: PermissionMode,
        effective: PermissionMode,
        bypass_available: bool,
    ) -> Result<()> {
        save_agent_mode(self.0,self.1,mode,effective,bypass_available)
    }
    pub fn set_git_branch(&self, branch: Option<&str>) -> Result<()> {
        match branch {
            Some(name) => set_local(self.0, "git.branch", name)?,
            None => {
                self.0
                    .execute("DELETE FROM deepseek_code_peripheral_settings WHERE key='git.branch'", [])?;
            }
        }
        self.2.set(true);
        Ok(())
    }
    pub(super) fn plan_marker(
        &self,
        content: &str,
        memory: &crate::services::memory_files::prompt::Admission,
    ) -> Result<String> {
        self.0.execute("DELETE FROM deepseek_code_approved_plan_boundaries", [])?;
        let message = boundary::create(
            self.0,
            self.1,
            self.next_order()?,
            content,
            boundary::Kind::ApprovedPlan,
            boundary::Storage::Shard(memory),
        )?;
        self.2.set(true);
        self.0.execute(
            "INSERT INTO deepseek_code_approved_plan_boundaries VALUES(?1)",
            [&message],
        )?;
        Ok(message)
    }
    pub fn set_message_metadata(&self, id: &str, value: &Value) -> Result<()> {
        let mut value = value.clone();
        if let Some(object) = value.as_object_mut() {
            if !object.contains_key("promptOrigin") {
                if let Some(origin) = message_origin(self.0, id)? {
                    object.insert("promptOrigin".into(), Value::String(origin));
                }
            }
        }
        save_metadata(self.0, "deepseek_code_message_metadata", "message_id", id, &value)
    }
    pub fn set_request_metadata(&self, id: &str, value: &Value) -> Result<()> {
        save_metadata(self.0, "deepseek_code_request_metadata", "request_id", id, value)
    }
}
pub(crate) fn message_origin(c: &Connection, id: &str) -> Result<Option<String>> {
    let meta = read_metadata(c, "deepseek_code_message_metadata", "message_id", id)?;
    Ok(meta
        .as_ref()
        .and_then(|v| v["promptOrigin"].as_str())
        .map(|s| if s == "user" { "typed" } else { s }.to_owned()))
}

fn read_metadata(c: &Connection, table: &str, key: &str, id: &str) -> Result<Option<Value>> {
    let raw: Option<String> = c
        .query_row(
            &format!("SELECT value FROM {table} WHERE {key}=?1"),
            [id],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
}
fn save_metadata(c: &Connection, table: &str, key: &str, id: &str, value: &Value) -> Result<()> {
    c.execute(&format!("INSERT INTO {table} VALUES(?1,?2) ON CONFLICT({key}) DO UPDATE SET value=excluded.value WHERE value<>excluded.value"),params![id,serde_json::to_string(value)?])?;
    Ok(())
}

fn stamp(metadata: std::fs::Metadata) -> Result<(String, String)> {
    Ok((
        metadata
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
            .to_string(),
        metadata.len().to_string(),
    ))
}

/// One captured Read: the canonical path, the metadata stamp and the SHA-256
/// of exactly the bytes handed to the renderer. Plain data, so committing it
/// never holds a database guard or file handle across an await.
#[derive(Debug, Clone)]
pub(crate) struct FileReadStamp {
    pub(crate) path: PathBuf,
    modified_ns: String,
    size: String,
    digest: Vec<u8>,
}

impl FileReadStamp {
    /// Hex SHA-256 of the captured bytes, for the PDF cache key and worker.
    pub(crate) fn sha256_hex(&self) -> String {
        use std::fmt::Write;
        self.digest.iter().fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
    }
}
impl SessionDb {
    /// Evidence for exactly the bytes returned to the caller. A Read commits
    /// this only after its result is successful; see [`Self::commit_file_read`].
    pub fn read_tracked_file(&self, path: &Path) -> Result<Vec<u8>> {
        let (bytes, stamp) = self.capture_tracked_file(path)?;
        self.commit_file_read(&stamp)?;
        Ok(bytes)
    }
    /// Reads and stamps a file without recording the Read yet. The caller
    /// commits the stamp only after the tool result is successful.
    pub(crate) fn capture_tracked_file(&self, path: &Path) -> Result<(Vec<u8>, FileReadStamp)> {
        use std::io::Read;
        layout::allow_entry()?;
        let path = path.canonicalize()?;
        let mut file = std::fs::File::open(&path)?;
        let before = stamp(file.metadata()?)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        ensure!(
            before == stamp(file.metadata()?)? && before == stamp(path.metadata()?)?,
            "File changed during read"
        );
        let digest = Sha256::digest(&bytes).to_vec();
        Ok((
            bytes,
            FileReadStamp {
                path,
                modified_ns: before.0,
                size: before.1,
                digest,
            },
        ))
    }
    /// Records one successful Read. No guard or file handle spans a caller's
    /// await: this is a single synchronous write.
    pub(crate) fn commit_file_read(&self, stamp: &FileReadStamp) -> Result<()> {
        layout::allow_entry()?;
        self.write_named("record file read",|w|{
            w.0.execute("INSERT INTO deepseek_code_file_read_stamps(path,modified_ns,size,digest) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO UPDATE SET modified_ns=excluded.modified_ns,size=excluded.size,digest=excluded.digest WHERE modified_ns<>excluded.modified_ns OR size<>excluded.size OR digest IS NOT excluded.digest",
                params![stamp.path.as_os_str().as_encoded_bytes(),stamp.modified_ns,stamp.size,&stamp.digest[..]])?;
            Ok(())
        })?;
        Ok(())
    }
    pub(crate) fn render_tracked_file<T>(
        &self,
        path: &Path,
        render: impl FnOnce(Vec<u8>) -> Result<T>,
    ) -> Result<T> {
        let (bytes, stamp) = self.capture_tracked_file(path)?;
        let result = render(bytes)?;
        self.commit_file_read(&stamp)?;
        Ok(result)
    }
    pub fn check_file_write(&self, path: &Path) -> Result<()> {
        layout::allow_entry()?;
        let path = match path.canonicalize() {
            Ok(path) => path,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return self.read(|_| Ok(())),
            Err(e) => return Err(e.into()),
        };
        let (modified, size, digest): (String, String, Option<Vec<u8>>) = self.read(|r| {
            r.0.query_row(
                "SELECT modified_ns,size,digest FROM deepseek_code_file_read_stamps WHERE path=?1",
                [path.as_os_str().as_encoded_bytes()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .context("File has not been read yet. Call Read on this file in this session before retrying.")
        })?;
        let expected = (modified, size);
        let mut file = std::fs::File::open(&path)?;
        ensure!(
            expected == stamp(file.metadata()?)?,
            "File has been modified since read"
        );
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash)?;
        ensure!(
            digest.as_deref() == Some(&hash.finalize()[..])
                && expected == stamp(file.metadata()?)?
                && expected == stamp(path.metadata()?)?,
            "File has been modified since read"
        );
        Ok(())
    }
}

pub(super) fn save_agent_mode(c:&Connection,session:&str,mode:PermissionMode,effective:PermissionMode,bypass_available:bool)->Result<()> {
        let key = format!("cli.permission-mode.{}", session);
        if mode == PermissionMode::PlanMode {
            let previous = local(c, &key)?;
            if previous.as_deref() != Some("plan") {
                let bypass = bypass_available
                    && (effective == PermissionMode::BypassPermissions
                        || previous.as_deref() == Some("bypass"));
                set_local(
                    c,
                    &format!("plan.return-bypass.{}", session),
                    if bypass { "true" } else { "false" },
                )?;
            }
        }
        set_local(c, &key, session_permission_mode::name(mode))
}

pub trait GlobalPreferences {
    fn global_preference<T: DeserializeOwned>(&self, key: GlobalSetting<'_>) -> Result<Option<T>>;
    fn save_global_preference<T: Serialize>(&self, key: GlobalSetting<'_>, value:&T) -> Result<()>;
}
impl GlobalPreferences for Stores {
    fn global_preference<T: DeserializeOwned>(&self,key: GlobalSetting<'_>)->Result<Option<T>> {
        self.global().setting(key)
    }
    fn save_global_preference<T: Serialize>(&self,key: GlobalSetting<'_>,value:&T)->Result<()> {
        self.global().set_setting(key,value)
    }
}
impl GlobalPreferences for crate::db::DbManager {
    fn global_preference<T: DeserializeOwned>(&self,key: GlobalSetting<'_>)->Result<Option<T>> {
        let raw=self.with_conn(|c|local(c,key.parts()[1]))??;
        raw.map(|raw|Ok(serde_json::from_str(&raw)?)).transpose()
    }
    fn save_global_preference<T: Serialize>(&self,key: GlobalSetting<'_>,value:&T)->Result<()> {
        let raw=serde_json::to_string(value)?;
        self.with_conn(|c| crate::db::write_tx(c,"save global setting",crate::db::STARTUP_WRITE_DEADLINE,
            |tx|set_local(tx,key.parts()[1],&raw)))?
    }
}

#[cfg(test)]
mod edit_tool_profile_tests {
    use super::*;
    use crate::services::customization::EditToolProfile;

    fn fresh_session(root: &std::path::Path) -> (std::sync::Arc<Stores>, SessionDb, String) {
        let paths = crate::runtime::RuntimePaths::new(root.join("data")).unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let stores = std::sync::Arc::new(paths.open_stores().unwrap());
        let store = crate::runtime::SessionStore::new(stores.clone());
        let id = uuid::Uuid::new_v4().to_string();
        store.create_with_id(&workspace, "test", "test", &id).unwrap();
        let session = stores.open_session(&id).unwrap();
        (stores, session, id)
    }

    fn insert_assistant_message(session: &SessionDb, conv_id: &str, msg_id: &str) {
        session
            .write_named("insert assistant placeholder", |w| {
                w.0.execute(
                    "INSERT INTO deepseek_code_messages (id, conversation_id, role, content, created_at, sort_order) VALUES (?1, ?2, 'assistant', '', 1, 1)",
                    rusqlite::params![msg_id, conv_id],
                )?;
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn fresh_session_with_placeholder_assistant_locks_profile_by_model() {
        let dir = tempfile::tempdir().unwrap();
        let (_store, gpt_session, gpt_id) = fresh_session(&dir.path().join("gpt"));
        let placeholder = uuid::Uuid::new_v4().to_string();
        insert_assistant_message(&gpt_session, &gpt_id, &placeholder);

        assert_eq!(
            gpt_session
                .resolve_edit_tool_profile("gpt-6.2-astra", Some(&placeholder))
                .unwrap(),
            EditToolProfile::ApplyPatch
        );
        // Locked profile persists even if model changes later.
        assert_eq!(
            gpt_session
                .resolve_edit_tool_profile("deepseek-v4.1-flash", None)
                .unwrap(),
            EditToolProfile::ApplyPatch
        );

        let (_store2, ds_session, ds_id) = fresh_session(&dir.path().join("ds"));
        let ds_placeholder = uuid::Uuid::new_v4().to_string();
        insert_assistant_message(&ds_session, &ds_id, &ds_placeholder);
        assert_eq!(
            ds_session
                .resolve_edit_tool_profile("deepseek-v4.1-flash", Some(&ds_placeholder))
                .unwrap(),
            EditToolProfile::EditWrite
        );
    }

    #[test]
    fn resumed_session_with_prior_assistant_message_stays_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let (_store, session, id) = fresh_session(dir.path());
        let prior = uuid::Uuid::new_v4().to_string();
        let current = uuid::Uuid::new_v4().to_string();
        insert_assistant_message(&session, &id, &prior);
        insert_assistant_message(&session, &id, &current);

        assert_eq!(
            session
                .resolve_edit_tool_profile("gpt-6.2-astra", Some(&current))
                .unwrap(),
            EditToolProfile::Legacy
        );
        assert_eq!(session.read(|r| r.edit_tool_profile()).unwrap(), None);
    }
}
