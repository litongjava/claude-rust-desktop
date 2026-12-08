use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::Utc;
use deepseek_code_core::{
    db::session_store::Stores,
    native_engine::{provider_manager::ProviderManager, NativeEngine},
    runtime::RuntimePaths,
};
use serde_json::{json, Value};
use tokio::sync::{broadcast, Mutex};

use crate::account::AccountService;
use crate::companion::CompanionStore;
use crate::proot::ProotExtension;

/// Wire frame pushed to `session/follow` subscribers.
#[derive(Debug, Clone)]
pub enum FollowPush {
    Event(Value),
    AssistantStream(Value),
}

/// Wire frame pushed to `$events` subscribers.
#[derive(Debug, Clone)]
pub struct HostPush {
    pub payload: Value,
}

#[derive(Debug, Clone)]
pub struct SelectedModel {
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
}

pub struct SessionRecord {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub running: bool,
    pub turn_counter: u64,
    pub selected_model: Option<SelectedModel>,
    /// Durable `dsh_client` log events (`{"seq": ..., "time": ..., "type": ..., "data": ...}`).
    pub events: Vec<Value>,
    /// Chat history in `deepseek-code-core` `ChatRequest.messages` format.
    pub core_messages: Vec<Value>,
    /// Broadcast channel for live `session/follow` subscribers.
    pub follow_tx: broadcast::Sender<FollowPush>,
    /// Monotonic revision for `assistant-stream` frames.
    pub stream_revision: Arc<AtomicU64>,
}

impl SessionRecord {
    pub fn new(id: String, cwd: String, selected_model: Option<SelectedModel>) -> Self {
        let now = Utc::now().timestamp_millis();
        let (follow_tx, _) = broadcast::channel(512);
        Self {
            id,
            cwd,
            title: None,
            created_at_ms: now,
            updated_at_ms: now,
            running: false,
            turn_counter: 0,
            selected_model,
            events: Vec::new(),
            core_messages: Vec::new(),
            follow_tx,
            stream_revision: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn last_seq(&self) -> i64 {
        if self.events.is_empty() {
            -1
        } else {
            (self.events.len() as i64) - 1
        }
    }

    pub fn append_event(&mut self, event_type: &str, data: Value) -> (i64, Value) {
        let seq = self.events.len() as i64;
        let now = Utc::now().timestamp_millis();
        self.updated_at_ms = now;
        let ev = json!({
            "seq": seq,
            "time": now,
            "type": event_type,
            "data": data,
        });
        self.events.push(ev.clone());
        let _ = self.follow_tx.send(FollowPush::Event(ev.clone()));
        (seq, ev)
    }

    pub fn next_stream_revision(&self) -> u64 {
        self.stream_revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_stream_revision(&self) -> u64 {
        self.stream_revision.load(Ordering::SeqCst)
    }

    pub fn projections_json(&self) -> Value {
        let mut values = serde_json::Map::new();
        if let Some(title) = &self.title {
            values.insert("title".to_string(), json!(title));
        }
        values.insert(
            "sessionListMetadata".to_string(),
            json!({ "blank": self.events.is_empty() }),
        );
        if let Some(sel) = &self.selected_model {
            let mut m = json!({
                "provider": sel.provider,
                "model": sel.model,
            });
            if let Some(eff) = &sel.reasoning_effort {
                m["reasoningEffort"] = json!(eff);
            }
            values.insert(
                "modelSelection".to_string(),
                json!({ "next": m, "lastUsed": m }),
            );
        }
        values.insert(
            "permissions".to_string(),
            json!({ "currentValue": "auto" }),
        );
        json!({
            "asOfSeq": self.last_seq(),
            "values": Value::Object(values),
        })
    }

    pub fn summary_json(&self) -> Value {
        json!({
            "sessionId": self.id,
            "updatedAt": self.updated_at_ms,
            "running": self.running,
            "blank": self.events.is_empty(),
            "agentAvailable": true,
            "cwd": self.cwd,
            "projections": self.projections_json(),
        })
    }

    pub fn header_json(&self) -> Value {
        json!({
            "id": self.id,
            "version": 4,
            "createdAt": self.created_at_ms,
            "isSeeded": false,
            "cwd": self.cwd,
        })
    }
}

#[derive(Clone)]
pub struct AppState {
    pub launch_token: String,
    pub default_authority: String,
    pub home_dir: PathBuf,
    pub default_cwd: PathBuf,
    pub paths: RuntimePaths,
    pub stores: Arc<Stores>,
    pub provider_manager: Arc<Mutex<ProviderManager>>,
    pub engine: Arc<NativeEngine>,
    pub default_model: Arc<Mutex<Option<SelectedModel>>>,
    pub sessions: Arc<Mutex<HashMap<String, Arc<Mutex<SessionRecord>>>>>,
    pub archived_sessions: Arc<Mutex<HashSet<String>>>,
    pub pinned_sessions: Arc<Mutex<Vec<String>>>,
    pub proot: Arc<ProotExtension>,
    pub account: Arc<AccountService>,
    pub companion: Arc<CompanionStore>,
    pub host_tx: broadcast::Sender<HostPush>,
}

impl AppState {
    pub fn emit_host_event(&self, event: Value) {
        let _ = self.host_tx.send(HostPush { payload: event });
    }
}
