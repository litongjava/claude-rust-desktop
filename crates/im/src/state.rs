//! Atomic persistent state store for `deepseek-code-im`.
//!
//! Stores channel accounts, long-poll cursors, conversation→session bindings,
//! outbound quote cache, deduplication LRU, pending notifications, quota ledger,
//! and channel settings in a single `0o600` JSON file written atomically via
//! temp-file + rename under an async mutex.

use crate::channel::ChatTarget;
use crate::{ImError, ImResult};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;

pub const STATE_SCHEMA_VERSION: u32 = 1;
pub const MAX_SENT_CACHE_PER_CONV: usize = 40;
pub const MAX_SEEN_IDS_PER_CHANNEL: usize = 512;
pub const MAX_PENDING_NOTIFICATIONS: usize = 20;
pub const PENDING_NOTIFICATION_MAX_AGE_HOURS: i64 = 24;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountRecord {
    pub channel_id: String,
    pub account_id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// Channel-specific credential & endpoint payload (e.g. WeChat bot_token, baseurl).
    pub data: Value,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionBinding {
    pub conversation_key: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<PathBuf>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SentMessageRecord {
    pub message_id: String,
    pub text: String,
    pub sent_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingNotification {
    pub id: String,
    pub target: ChatTarget,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<PathBuf>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuotaEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default)]
    pub used: u32,
    #[serde(default)]
    pub warned: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountPolicy {
    /// Optional default workspace for sessions created by this account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_workspace: Option<PathBuf>,
    /// Optional list of allowed canonical workspace roots for `/workspace`.
    /// Empty means any valid local directory (subject to global rules).
    #[serde(default)]
    pub allowed_workspace_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImSettings {
    #[serde(default = "default_merge_window_ms")]
    pub attachment_merge_window_ms: u64,
    #[serde(default = "default_max_reply_chars")]
    pub max_reply_chars: usize,
    #[serde(default = "default_true")]
    pub group_require_mention: bool,
    #[serde(default = "default_true")]
    pub allow_cross_session_notify: bool,
    #[serde(default)]
    pub auto_start: bool,
    /// When `true` (default), each `(channel_id, account_id)` can only list and
    /// switch to sessions it owns — two WeChat users never see each other's sessions.
    #[serde(default = "default_true")]
    pub strict_account_isolation: bool,
    /// Optional per-channel sender allowlist (`channel_id -> [sender_id]`). Empty = allow all.
    #[serde(default)]
    pub allowed_senders: HashMap<String, Vec<String>>,
    /// Per-account workspace policy keyed by `"{channel_id}:{account_id}"`.
    #[serde(default)]
    pub account_policies: HashMap<String, AccountPolicy>,
    /// Default workspace for newly created IM sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_workspace: Option<PathBuf>,
}

fn default_merge_window_ms() -> u64 {
    10_000
}
fn default_max_reply_chars() -> usize {
    4_000
}
fn default_true() -> bool {
    true
}

impl Default for ImSettings {
    fn default() -> Self {
        Self {
            attachment_merge_window_ms: default_merge_window_ms(),
            max_reply_chars: default_max_reply_chars(),
            group_require_mention: true,
            allow_cross_session_notify: true,
            auto_start: false,
            strict_account_isolation: true,
            allowed_senders: HashMap::new(),
            account_policies: HashMap::new(),
            default_workspace: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImStateSnapshot {
    #[serde(default = "default_version")]
    pub version: u32,
    /// Keyed by `"{channel_id}:{account_id}"`.
    #[serde(default)]
    pub accounts: HashMap<String, AccountRecord>,
    /// Keyed by `"{channel_id}:{account_id}"`.
    #[serde(default)]
    pub cursors: HashMap<String, String>,
    /// Keyed by `conversation_key`.
    #[serde(default)]
    pub context_tokens: HashMap<String, String>,
    /// Keyed by `conversation_key`.
    #[serde(default)]
    pub bindings: HashMap<String, SessionBinding>,
    /// Strict isolation ownership map: `session_id -> "{channel_id}:{account_id}"`.
    #[serde(default)]
    pub session_owners: HashMap<String, String>,
    /// Keyed by `conversation_key`.
    #[serde(default)]
    pub sent_messages: HashMap<String, VecDeque<SentMessageRecord>>,
    /// Keyed by `channel_id`.
    #[serde(default)]
    pub seen_message_ids: HashMap<String, VecDeque<String>>,
    #[serde(default)]
    pub pending_notifications: Vec<PendingNotification>,
    /// Keyed by `conversation_key`.
    #[serde(default)]
    pub quotas: HashMap<String, QuotaEntry>,
    #[serde(default)]
    pub settings: ImSettings,
}

fn default_version() -> u32 {
    STATE_SCHEMA_VERSION
}

impl Default for ImStateSnapshot {
    fn default() -> Self {
        Self {
            version: STATE_SCHEMA_VERSION,
            accounts: HashMap::new(),
            cursors: HashMap::new(),
            context_tokens: HashMap::new(),
            bindings: HashMap::new(),
            session_owners: HashMap::new(),
            sent_messages: HashMap::new(),
            seen_message_ids: HashMap::new(),
            pending_notifications: Vec::new(),
            quotas: HashMap::new(),
            settings: ImSettings::default(),
        }
    }
}

pub struct ImStateStore {
    path: PathBuf,
    inner: Mutex<ImStateSnapshot>,
    last_mtime: Mutex<Option<std::time::SystemTime>>,
}

impl ImStateStore {
    /// Load state from `path` (creating an empty snapshot if it doesn't exist yet).
    pub fn open(path: impl Into<PathBuf>) -> ImResult<Self> {
        let path = path.into();
        let (snapshot, mtime) = if path.exists() {
            let mtime = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
            let raw = std::fs::read_to_string(&path)?;
            let snap = serde_json::from_str::<ImStateSnapshot>(&raw)
                .map_err(|e| ImError::Protocol(format!("corrupt IM state file {}: {e}", path.display())))?;
            (snap, mtime)
        } else {
            (ImStateSnapshot::default(), None)
        };
        Ok(Self {
            path,
            inner: Mutex::new(snapshot),
            last_mtime: Mutex::new(mtime),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn read<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&ImStateSnapshot) -> R,
    {
        let guard = self.inner.lock().await;
        f(&guard)
    }

    /// Merge any accounts added/updated on disk by another process (e.g. `dcl im login wechat`
    /// while `dcl im run` is already running). Returns `true` if `accounts` changed.
    pub async fn sync_accounts_from_disk(&self) -> ImResult<bool> {
        let disk_mtime = std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| m.modified().ok());
        let mut last_mtime = self.last_mtime.lock().await;
        if disk_mtime.is_none() || disk_mtime == *last_mtime {
            return Ok(false);
        }
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return Ok(false);
        };
        let Ok(disk_snap) = serde_json::from_str::<ImStateSnapshot>(&raw) else {
            return Ok(false);
        };
        let mut guard = self.inner.lock().await;
        let mut changed = false;
        for (k, v) in disk_snap.accounts {
            let should_update = match guard.accounts.get(&k) {
                None => true,
                Some(cur) => v.updated_at > cur.updated_at,
            };
            if should_update {
                guard.accounts.insert(k, v);
                changed = true;
            }
        }
        *last_mtime = disk_mtime;
        Ok(changed)
    }

    /// Mutate the snapshot and persist atomically to disk.
    pub async fn update<F, R>(&self, f: F) -> ImResult<R>
    where
        F: FnOnce(&mut ImStateSnapshot) -> R,
    {
        // Before mutating & writing, pull any newer accounts written by `dcl im login` so we never clobber them.
        let _ = self.sync_accounts_from_disk().await;
        let mut guard = self.inner.lock().await;
        let result = f(&mut guard);
        self.persist_locked(&guard)?;
        if let Ok(m) = std::fs::metadata(&self.path).and_then(|m| m.modified()) {
            *self.last_mtime.lock().await = Some(m);
        }
        Ok(result)
    }

    fn persist_locked(&self, snapshot: &ImStateSnapshot) -> ImResult<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(snapshot)
            .map_err(|e| ImError::Protocol(format!("failed to serialize IM state: {e}")))?;
        let tmp = self.path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, &json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    // ---- Convenience helpers ----

    pub fn account_key(channel_id: &str, account_id: &str) -> String {
        format!("{channel_id}:{account_id}")
    }

    pub async fn save_account(&self, record: AccountRecord) -> ImResult<()> {
        let key = Self::account_key(&record.channel_id, &record.account_id);
        self.update(|s| {
            s.accounts.insert(key, record);
        })
        .await
    }

    pub async fn remove_account(&self, channel_id: &str, account_id: &str) -> ImResult<Option<AccountRecord>> {
        let key = Self::account_key(channel_id, account_id);
        self.update(|s| s.accounts.remove(&key)).await
    }

    pub async fn get_account(&self, channel_id: &str, account_id: &str) -> Option<AccountRecord> {
        let key = Self::account_key(channel_id, account_id);
        self.read(|s| s.accounts.get(&key).cloned()).await
    }

    pub async fn list_channel_accounts(&self, channel_id: &str) -> Vec<AccountRecord> {
        self.read(|s| {
            let mut list: Vec<_> = s
                .accounts
                .values()
                .filter(|a| a.channel_id == channel_id)
                .cloned()
                .collect();
            list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            list
        })
        .await
    }

    pub async fn get_cursor(&self, channel_id: &str, account_id: &str) -> Option<String> {
        let key = Self::account_key(channel_id, account_id);
        self.read(|s| s.cursors.get(&key).cloned()).await
    }

    pub async fn set_cursor(&self, channel_id: &str, account_id: &str, cursor: String) -> ImResult<()> {
        let key = Self::account_key(channel_id, account_id);
        self.update(|s| {
            s.cursors.insert(key, cursor);
        })
        .await
    }

    pub async fn get_context_token(&self, conv_key: &str) -> Option<String> {
        self.read(|s| s.context_tokens.get(conv_key).cloned()).await
    }

    pub async fn set_context_token(&self, conv_key: &str, token: String) -> ImResult<()> {
        self.update(|s| {
            s.context_tokens.insert(conv_key.to_string(), token);
        })
        .await
    }

    pub async fn get_binding(&self, conv_key: &str) -> Option<SessionBinding> {
        self.read(|s| s.bindings.get(conv_key).cloned()).await
    }

    pub async fn set_binding(&self, binding: SessionBinding) -> ImResult<()> {
        self.update(|s| {
            s.bindings.insert(binding.conversation_key.clone(), binding);
        })
        .await
    }

    /// Record which `"{channel_id}:{account_id}"` owns `session_id`.
    pub async fn record_session_owner(&self, session_id: &str, owner_scope: &str) -> ImResult<()> {
        self.update(|s| {
            s.session_owners
                .insert(session_id.to_string(), owner_scope.to_string());
        })
        .await
    }

    /// Check whether `session_id` belongs to `owner_scope`.
    pub async fn is_session_owned_by(&self, session_id: &str, owner_scope: &str) -> bool {
        self.read(|s| {
            s.session_owners
                .get(session_id)
                .map(|o| o == owner_scope)
                .unwrap_or(false)
        })
        .await
    }

    /// Record a message_id; returns `true` if it was ALREADY seen (duplicate).
    pub async fn mark_seen(&self, channel_id: &str, message_id: &str) -> ImResult<bool> {
        if message_id.is_empty() {
            return Ok(false);
        }
        self.update(|s| {
            let queue = s
                .seen_message_ids
                .entry(channel_id.to_string())
                .or_default();
            if queue.iter().any(|id| id == message_id) {
                return true;
            }
            queue.push_back(message_id.to_string());
            while queue.len() > MAX_SEEN_IDS_PER_CHANNEL {
                queue.pop_front();
            }
            false
        })
        .await
    }

    pub async fn record_sent(&self, conv_key: &str, message_id: String, text: String) -> ImResult<()> {
        self.update(|s| {
            let queue = s.sent_messages.entry(conv_key.to_string()).or_default();
            queue.push_back(SentMessageRecord {
                message_id,
                text,
                sent_at: Utc::now(),
            });
            while queue.len() > MAX_SENT_CACHE_PER_CONV {
                queue.pop_front();
            }
        })
        .await
    }

    pub async fn lookup_sent(&self, conv_key: &str, message_id: &str) -> Option<SentMessageRecord> {
        self.read(|s| {
            s.sent_messages
                .get(conv_key)
                .and_then(|q| q.iter().find(|r| r.message_id == message_id).cloned())
        })
        .await
    }

    pub async fn enqueue_pending_notification(&self, notif: PendingNotification) -> ImResult<()> {
        self.update(|s| {
            let cutoff = Utc::now() - Duration::hours(PENDING_NOTIFICATION_MAX_AGE_HOURS);
            s.pending_notifications.retain(|n| n.created_at >= cutoff);
            s.pending_notifications.push(notif);
            if s.pending_notifications.len() > MAX_PENDING_NOTIFICATIONS {
                let excess = s.pending_notifications.len() - MAX_PENDING_NOTIFICATIONS;
                s.pending_notifications.drain(0..excess);
            }
        })
        .await
    }

    pub async fn drain_pending_for(&self, target: &ChatTarget) -> ImResult<Vec<PendingNotification>> {
        self.update(|s| {
            let cutoff = Utc::now() - Duration::hours(PENDING_NOTIFICATION_MAX_AGE_HOURS);
            let mut due = Vec::new();
            let mut keep = Vec::new();
            for n in s.pending_notifications.drain(..) {
                if n.created_at < cutoff {
                    continue;
                }
                if &n.target == target {
                    due.push(n);
                } else {
                    keep.push(n);
                }
            }
            s.pending_notifications = keep;
            due
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn atomic_roundtrip_and_dedupe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("im_state.json");
        let store = ImStateStore::open(&path).unwrap();

        assert!(!store.mark_seen("wechat", "m1").await.unwrap());
        assert!(store.mark_seen("wechat", "m1").await.unwrap());
        store.set_cursor("wechat", "acc1", "buf-42".into()).await.unwrap();

        let reopened = ImStateStore::open(&path).unwrap();
        assert_eq!(reopened.get_cursor("wechat", "acc1").await.as_deref(), Some("buf-42"));
        assert!(reopened.mark_seen("wechat", "m1").await.unwrap());
    }
}
