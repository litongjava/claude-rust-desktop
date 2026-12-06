//! `dcl app-server`: the Codex app-server protocol over stdio.
//!
//! Clients written for `codex app-server` (for example ds-harness-remote's
//! CodeX backend) can drive dcl by pointing their codex command at `dcl`.
//! Messages are JSON-RPC lines without the `jsonrpc` field, as in Codex.
//!
//! A thread is a dcl session. Every turn runs one headless `dcl -p` child
//! (see [`crate::headless`]), so sessions are shared with `dcl --resume` and
//! Desktop. Turn output becomes Codex items: text is an `agentMessage`,
//! thinking a `reasoning` item, Bash a `commandExecution`, file edits a
//! `fileChange`, MCP tools an `mcpToolCall` and other tools a
//! `dynamicToolCall`. Tool approvals are sent as
//! `item/commandExecution/requestApproval` or `item/fileChange/requestApproval`.
//!
//! Supported requests: `initialize`, `account/read`, `model/list`,
//! `project/list`, `project/create`, `thread/start`, `thread/resume`,
//! `thread/fork`, `thread/list`, `thread/read`, `thread/turns/list`,
//! `thread/name/set`, `thread/archive`, `thread/unarchive`,
//! `thread/unsubscribe`, `thread/settings/update`, `turn/start`,
//! `turn/steer` and `turn/interrupt`.
use crate::headless::{
    self, configured_default, content_text, qualified, shell_result, Control, Stop, TurnEvent,
    Verdict,
};
use anyhow::Result;
use deepseek_code_core::{
    db::{conversation_repo::ConversationRow, session_store::Projects},
    runtime::RuntimePaths,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, Mutex,
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
};

/// Codex's JSON-RPC error codes.
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INTERNAL_ERROR: i64 = -32603;
/// Reasoning efforts a turn may pick, by Codex name; `none` turns thinking off.
const EFFORTS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
/// The most text a saved reasoning or tool output item replays. A long turn
/// can store hundreds of kilobytes of thinking, which remote clients relay to
/// a phone in one history page; the full text stays in the session.
const HISTORY_TEXT_LIMIT: usize = 8 * 1024;

type RpcResult = Result<Value, (i64, String)>;

struct Thread {
    id: String,
    cwd: PathBuf,
    created_at: i64,
    /// The model reported when the client chose none: the saved model of a
    /// resumed thread, otherwise dcl's configured default.
    default_model: Option<String>,
    state: Mutex<ThreadState>,
    /// The thread's `dcl` child, kept between turns.
    worker: headless::Worker,
}

struct ThreadState {
    /// Chosen by the client and passed as `-m`.
    model: Option<String>,
    /// dcl effort name passed as `--effort`.
    effort: Option<String>,
    /// Codex `AskForApproval` and `SandboxPolicy` values, kept as sent.
    approval: Value,
    sandbox: Value,
    /// The dcl sandbox mode for `--sandbox`, only once the client chose one:
    /// the default leaves the child's own settings in charge.
    sandbox_mode: Option<&'static str>,
    name: Option<String>,
    /// A name set before the first turn saved the session.
    name_pending: bool,
    active: Option<Active>,
    /// Approvals the client has not answered yet.
    waiting: usize,
}

struct Active {
    turn_id: String,
    started_at: i64,
    control: mpsc::UnboundedSender<Control>,
}

struct Server {
    paths: RuntimePaths,
    /// `--permission-mode` given to `dcl app-server`; overrides the client's approval policy.
    permission_mode: Option<String>,
    out: mpsc::UnboundedSender<Value>,
    threads: Mutex<HashMap<String, Arc<Thread>>>,
    /// Responses to requests this server sent to the client (approvals).
    pending: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    next_id: AtomicI64,
}

/// A turn accepted by `turn/start`, started once its response is sent.
struct NewTurn {
    thread: Arc<Thread>,
    turn_id: String,
    started_at: i64,
    content: Value,
    input: Value,
    control: mpsc::UnboundedReceiver<Control>,
}

pub async fn run(paths: RuntimePaths, permission_mode: Option<String>) -> Result<()> {
    let (out, mut rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(value) = rx.recv().await {
            let line = format!("{value}\n");
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });
    let server = Arc::new(Server {
        paths,
        permission_mode,
        out,
        threads: Mutex::default(),
        pending: Mutex::default(),
        next_id: AtomicI64::new(1),
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            server.send(json!({"id":null,"error":{"code":-32700,"message":"Parse error"}}));
            continue;
        };
        if message["method"].is_string() {
            let server = server.clone();
            tokio::spawn(async move { server.dispatch(message).await });
        } else if let Some(id) = message["id"].as_i64() {
            let waiter = server.pending.lock().unwrap().remove(&id);
            if let Some(waiter) = waiter {
                let _ = waiter.send(message);
            }
        }
    }
    // The client closed stdin: interrupt running turns; the writer ends after
    // they have reported their completion.
    for thread in server.threads.lock().unwrap().values() {
        if let Some(active) = &thread.state.lock().unwrap().active {
            let _ = active.control.send(Control::Cancel);
        }
    }
    drop(server);
    let _ = writer.await;
    Ok(())
}

fn invalid(message: impl Into<String>) -> (i64, String) {
    (INVALID_REQUEST, message.into())
}

fn internal(error: impl std::fmt::Display) -> (i64, String) {
    (INTERNAL_ERROR, error.to_string())
}

fn notification(method: &str, params: Value) -> Value {
    json!({"method": method, "params": params})
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn secs(rfc3339: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .map(|t| t.timestamp())
        .unwrap_or(0)
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn thread_id(params: &Value) -> Result<String, (i64, String)> {
    params["threadId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid("threadId is required"))
}

impl Server {
    fn send(&self, value: Value) {
        let _ = self.out.send(value);
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(notification(method, params));
    }

    async fn dispatch(self: Arc<Self>, message: Value) {
        let method = message["method"].as_str().unwrap_or("").to_owned();
        let params = message["params"].clone();
        // Notifications (`initialized`) carry no id and get no response.
        let Some(id) = message.get("id").cloned() else {
            return;
        };
        let respond = |result: RpcResult| match result {
            Ok(value) => json!({"id": id, "result": value}),
            Err((code, message)) => json!({"id": id, "error": {"code": code, "message": message}}),
        };
        if method == "turn/start" {
            match self.accept_turn(&params).await {
                Ok((response, turn)) => {
                    self.send(respond(Ok(response)));
                    self.run_turn(turn).await;
                }
                Err(error) => self.send(respond(Err(error))),
            }
            return;
        }
        let result = match method.as_str() {
            "initialize" => Ok(self.initialize()),
            "account/read" => {
                Ok(json!({"account": null, "userId": null, "requiresOpenaiAuth": false}))
            }
            "model/list" => Ok(self.model_list().await),
            "project/list" => self.project_list().await,
            "project/create" => self.project_create(&params).await,
            "thread/start" => self.thread_start(&params).await,
            "thread/resume" => self.thread_resume(&params).await,
            "thread/fork" => self.thread_fork(&params).await,
            "thread/list" => self.thread_list(&params).await,
            "thread/read" => self.thread_read(&params).await,
            "thread/turns/list" => self.thread_turns_list(&params).await,
            "thread/name/set" => self.thread_name_set(&params).await,
            "thread/archive" => self.thread_archive(&params, true).await,
            "thread/unarchive" => self.thread_archive(&params, false).await,
            "thread/unsubscribe" => Ok(json!({"status": "unsubscribed"})),
            "thread/settings/update" => self.thread_settings_update(&params).await,
            "turn/steer" => self.turn_steer(&params),
            "turn/interrupt" => self.turn_interrupt(&params),
            other => Err((METHOD_NOT_FOUND, format!("method not found: {other}"))),
        };
        self.send(respond(result));
    }

    fn initialize(&self) -> Value {
        json!({
            "userAgent": format!("deepseek-code/{}", env!("CARGO_PKG_VERSION")),
            "codexHome": self.paths.data_dir,
            "platformFamily": if cfg!(windows) { "windows" } else { "unix" },
            "platformOs": std::env::consts::OS,
        })
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(RuntimePaths) -> Result<T> + Send + 'static,
    ) -> Result<T, (i64, String)> {
        let paths = self.paths.clone();
        tokio::task::spawn_blocking(move || work(paths))
            .await
            .map_err(internal)?
            .map_err(|error| internal(format!("{error:#}")))
    }

    async fn model_list(&self) -> Value {
        let (providers, default, effort) = self
            .blocking(|paths| {
                let effort = crate::config::default_effort(&paths).ok().flatten();
                Ok((
                    paths.providers().unwrap_or_default(),
                    configured_default(&paths),
                    effort,
                ))
            })
            .await
            .unwrap_or_default();
        let effort = effort
            .and_then(|effort| serde_json::to_value(effort).ok())
            .and_then(|v| v.as_str().map(codex_effort));
        json!({"data": model_entries(&providers, default.as_deref(), effort.as_deref()), "nextCursor": null})
    }

    /// dcl projects with folders, plus one per session directory outside them,
    /// so every saved thread lies under a listed root.
    async fn project_list(&self) -> RpcResult {
        let (projects, sessions) = self
            .blocking(|paths| {
                let projects = paths.open_stores()?.projects()?;
                Ok((projects, paths.list_published_sessions()?))
            })
            .await?;
        let mut data: Vec<Value> = Vec::new();
        let mut roots: Vec<PathBuf> = Vec::new();
        for project in projects.into_iter().filter(|project| !project.is_archived) {
            let folders: Vec<PathBuf> = project
                .folders
                .iter()
                .map(|folder| PathBuf::from(&folder.path))
                .filter(|p| p.is_absolute())
                .collect();
            if folders.is_empty() {
                continue;
            }
            data.push(project_json(
                &project.id,
                &project.name,
                &folders,
                secs(&project.created_at),
                secs(&project.updated_at),
                data.len(),
            ));
            roots.extend(folders.iter().map(|p| canonical(p)));
        }
        let mut seen = HashSet::new();
        for row in sessions.iter().filter(|row| !row.archived) {
            let Some(cwd) = row
                .workspace_path
                .as_deref()
                .map(Path::new)
                .filter(|p| p.is_absolute())
            else {
                continue;
            };
            let cwd = canonical(cwd);
            if roots.iter().any(|root| cwd.starts_with(root)) || !seen.insert(cwd.clone()) {
                continue;
            }
            let name = cwd
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cwd.display().to_string());
            let updated = secs(&row.updated_at);
            data.push(project_json(
                &format!("cwd:{}", cwd.display()),
                &name,
                &[cwd],
                updated,
                updated,
                data.len(),
            ));
        }
        Ok(json!({"data": data, "nextCursor": null}))
    }

    async fn project_create(&self, params: &Value) -> RpcResult {
        let name = params["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| invalid("name is required"))?
            .to_owned();
        let root = params["roots"][0]["path"]
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .ok_or_else(|| invalid("roots must name one existing absolute directory"))?;
        let root = canonical(&root);
        let project = self
            .blocking(move |paths| {
                let stores = paths.open_stores()?;
                // Creating the same root again returns the existing project.
                let existing = stores.projects()?.into_iter().find(|project| {
                    !project.is_archived
                        && project
                            .folders
                            .iter()
                            .any(|folder| canonical(Path::new(&folder.path)) == root)
                });
                let project = match existing {
                    Some(project) => project,
                    None => stores.create_project(
                        &uuid::Uuid::new_v4().to_string(),
                        &deepseek_code_core::db::session_store::ProjectEdit {
                            name: Some(name),
                            folders: Some(vec![root.display().to_string()]),
                            ..Default::default()
                        },
                    )?,
                };
                // Choosing the folder is the user's trust decision, as when dcl
                // opens a new workspace; an untrusted project would otherwise
                // keep sessions from starting there.
                let folders: Vec<String> = project
                    .folders
                    .iter()
                    .filter(|folder| !folder.trusted && canonical(Path::new(&folder.path)) == root)
                    .map(|folder| folder.path.clone())
                    .collect();
                if folders.is_empty() {
                    Ok(project)
                } else {
                    stores.trust_project(&project.id, &folders)
                }
            })
            .await?;
        let folders: Vec<PathBuf> = project
            .folders
            .iter()
            .map(|folder| PathBuf::from(&folder.path))
            .collect();
        Ok(
            json!({"project": project_json(&project.id, &project.name, &folders, secs(&project.created_at), secs(&project.updated_at), 0)}),
        )
    }

    fn loaded(&self, id: &str) -> Option<Arc<Thread>> {
        self.threads.lock().unwrap().get(id).cloned()
    }

    fn register(&self, thread: Thread) -> Arc<Thread> {
        let thread = Arc::new(thread);
        self.threads
            .lock()
            .unwrap()
            .insert(thread.id.clone(), thread.clone());
        thread
    }

    /// Default approval settings for a new thread.
    fn default_permissions(&self) -> (Value, &'static str) {
        if self.permission_mode.as_deref() == Some("bypass") {
            (json!("never"), "danger-full-access")
        } else {
            (json!("on-request"), "workspace-write")
        }
    }

    fn new_state(&self, cwd: &Path, params: &Value, name: Option<String>) -> ThreadState {
        let (approval, sandbox) = self.default_permissions();
        let mut state = ThreadState {
            model: None,
            effort: None,
            approval,
            sandbox: sandbox_policy(&json!(sandbox), cwd),
            sandbox_mode: None,
            name,
            name_pending: false,
            active: None,
            waiting: 0,
        };
        apply_settings(&mut state, params, cwd);
        state
    }

    async fn thread_start(&self, params: &Value) -> RpcResult {
        let cwd = match params["cwd"].as_str() {
            Some(cwd) => PathBuf::from(cwd),
            None => std::env::current_dir().map_err(internal)?,
        };
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(invalid("cwd must be an existing absolute directory"));
        }
        let default_model = self
            .blocking(|paths| Ok(configured_default(&paths)))
            .await?;
        let state = self.new_state(&cwd, params, None);
        let thread = self.register(Thread {
            id: uuid::Uuid::new_v4().to_string(),
            cwd,
            created_at: now_secs(),
            default_model,
            state: Mutex::new(state),
            worker: Default::default(),
        });
        let response = self.thread_response(&thread, Vec::new(), None);
        self.notify("thread/started", json!({"thread": response["thread"]}));
        Ok(response)
    }

    /// The saved session with its messages, if it exists.
    async fn saved(
        &self,
        id: &str,
    ) -> Result<Option<(ConversationRow, Vec<Value>)>, (i64, String)> {
        let id = id.to_owned();
        let (row, messages) = self
            .blocking(move |paths| paths.open_stores()?.conversation_detail(&id))
            .await?;
        Ok(row.map(|row| (row, messages)))
    }

    /// A loaded thread, or the saved session loaded with `params` applied.
    async fn thread_or_load(
        &self,
        id: &str,
        params: &Value,
    ) -> Result<(Arc<Thread>, Option<Vec<Value>>), (i64, String)> {
        if let Some(thread) = self.loaded(id) {
            let mut state = thread.state.lock().unwrap();
            apply_settings(&mut state, params, &thread.cwd);
            drop(state);
            return Ok((thread, None));
        }
        let (row, messages) = self
            .saved(id)
            .await?
            .ok_or_else(|| invalid(format!("no rollout found for thread id {id}")))?;
        let cwd = params["cwd"]
            .as_str()
            .or(row.workspace_path.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| invalid("the thread has no working directory"))?;
        let saved_model = row
            .model
            .clone()
            .filter(|m| !m.is_empty())
            .map(|m| qualified(row.provider.as_deref(), m));
        let state = self.new_state(
            &cwd,
            params,
            row.title.clone().filter(|t| !t.trim().is_empty()),
        );
        // Another request may have loaded it meanwhile; keep that one.
        let mut threads = self.threads.lock().unwrap();
        let thread = threads
            .entry(id.to_owned())
            .or_insert_with(|| {
                Arc::new(Thread {
                    id: id.to_owned(),
                    cwd,
                    created_at: secs(&row.created_at),
                    default_model: saved_model,
                    state: Mutex::new(state),
                    worker: Default::default(),
                })
            })
            .clone();
        Ok((thread, Some(messages)))
    }

    async fn thread_resume(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let (thread, messages) = self.thread_or_load(&id, params).await?;
        let turns = if params["excludeTurns"].as_bool().unwrap_or(false) {
            Vec::new()
        } else {
            let messages = match messages {
                Some(messages) => messages,
                None => self
                    .saved(&id)
                    .await?
                    .map(|(_, messages)| messages)
                    .unwrap_or_default(),
            };
            self.turns(&thread, &messages)
        };
        let mut response = self.thread_response(&thread, turns, None);
        response["collaborationMode"] = Value::Null;
        response["turnsBackwardsCursor"] = Value::Null;
        response["itemsBackwardsCursor"] = Value::Null;
        Ok(response)
    }

    async fn thread_fork(&self, params: &Value) -> RpcResult {
        let source = thread_id(params)?;
        let (row, _) = self
            .saved(&source)
            .await?
            .ok_or_else(|| invalid(format!("no rollout found for thread id {source}")))?;
        let from = source.clone();
        let id = self
            .blocking(move |paths| paths.open_stores()?.branch_conversation(&from, None, None))
            .await?;
        let cwd = params["cwd"]
            .as_str()
            .or(row.workspace_path.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| invalid("the thread has no working directory"))?;
        let saved_model = row
            .model
            .clone()
            .filter(|m| !m.is_empty())
            .map(|m| qualified(row.provider.as_deref(), m));
        let state = self.new_state(
            &cwd,
            params,
            row.title.clone().filter(|t| !t.trim().is_empty()),
        );
        let thread = self.register(Thread {
            id: id.clone(),
            cwd,
            created_at: now_secs(),
            default_model: saved_model,
            state: Mutex::new(state),
            worker: Default::default(),
        });
        let turns = if params["excludeTurns"].as_bool().unwrap_or(false) {
            Vec::new()
        } else {
            self.saved(&id)
                .await?
                .map(|(_, messages)| self.turns(&thread, &messages))
                .unwrap_or_default()
        };
        let response = self.thread_response(&thread, turns, Some(&source));
        self.notify("thread/started", json!({"thread": response["thread"]}));
        Ok(response)
    }

    fn status(&self, id: &str) -> Value {
        let Some(thread) = self.loaded(id) else {
            return json!({"type": "notLoaded"});
        };
        let state = thread.state.lock().unwrap();
        status_value(&state)
    }

    async fn thread_list(&self, params: &Value) -> RpcResult {
        let rows = self
            .blocking(|paths| paths.list_published_sessions())
            .await?;
        let archived = params["archived"].as_bool().unwrap_or(false);
        let cwds: Option<Vec<PathBuf>> = match &params["cwd"] {
            Value::String(cwd) => Some(vec![canonical(Path::new(cwd))]),
            Value::Array(cwds) => Some(
                cwds.iter()
                    .filter_map(Value::as_str)
                    .map(|cwd| canonical(Path::new(cwd)))
                    .collect(),
            ),
            _ => None,
        };
        let search = params["searchTerm"]
            .as_str()
            .map(str::to_lowercase)
            .filter(|s| !s.is_empty());
        let mut rows: Vec<ConversationRow> = rows
            .into_iter()
            .filter(|row| row.archived == archived)
            .filter(|row| {
                row.workspace_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).is_absolute())
            })
            .filter(|row| {
                cwds.as_ref().is_none_or(|cwds| {
                    let cwd =
                        canonical(Path::new(row.workspace_path.as_deref().unwrap_or_default()));
                    cwds.contains(&cwd)
                })
            })
            .filter(|row| {
                search.as_ref().is_none_or(|search| {
                    row.title
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(search)
                })
            })
            .collect();
        let by_created = params["sortKey"] == "created_at";
        let key = |row: &ConversationRow| {
            secs(if by_created {
                &row.created_at
            } else {
                &row.updated_at
            })
        };
        rows.sort_by(|a, b| key(b).cmp(&key(a)).then_with(|| a.id.cmp(&b.id)));
        if params["sortDirection"] == "asc" {
            rows.reverse();
        }
        let (offset, limit) = page(params)?;
        let total = rows.len();
        let data: Vec<Value> = rows
            .iter()
            .skip(offset)
            .take(limit)
            .map(|row| self.row_thread(row, Vec::new()))
            .collect();
        let next = offset + limit;
        Ok(
            json!({"data": data, "nextCursor": (next < total).then(|| next.to_string()), "backwardsCursor": null}),
        )
    }

    fn row_thread(&self, row: &ConversationRow, turns: Vec<Value>) -> Value {
        let model = row
            .model
            .clone()
            .filter(|m| !m.is_empty())
            .map(|m| qualified(row.provider.as_deref(), m));
        let name = row.title.as_deref().filter(|t| !t.trim().is_empty());
        let loaded = self.loaded(&row.id);
        let (model, effort, name) = match &loaded {
            Some(thread) => {
                let state = thread.state.lock().unwrap();
                (
                    state.model.clone().or(model),
                    state.effort.clone(),
                    state.name.clone().or(name.map(str::to_owned)),
                )
            }
            None => (model, None, name.map(str::to_owned)),
        };
        thread_json(&ThreadView {
            id: &row.id,
            cwd: Path::new(row.workspace_path.as_deref().unwrap_or_default()),
            name: name.as_deref(),
            model: model.as_deref(),
            effort: effort.as_deref(),
            created_at: secs(&row.created_at),
            updated_at: secs(&row.updated_at),
            status: self.status(&row.id),
            forked_from: None,
            turns,
        })
    }

    async fn thread_read(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let include = params["includeTurns"].as_bool().unwrap_or(false);
        match self.saved(&id).await? {
            Some((row, messages)) => {
                let turns = match (include, self.loaded(&id)) {
                    (false, _) => Vec::new(),
                    (true, Some(thread)) => self.turns(&thread, &messages),
                    (true, None) => history_turns(&messages),
                };
                Ok(json!({"thread": self.row_thread(&row, turns)}))
            }
            // Started in this process but not saved by a first turn yet.
            None => match self.loaded(&id) {
                Some(thread) => Ok(json!({"thread": self.thread_value(&thread, Vec::new(), None)})),
                None => Err(invalid(format!("thread not found: {id}"))),
            },
        }
    }

    async fn thread_turns_list(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let mut turns = match self.saved(&id).await? {
            Some((_, messages)) => match self.loaded(&id) {
                Some(thread) => self.turns(&thread, &messages),
                None => history_turns(&messages),
            },
            None if self.loaded(&id).is_some() => Vec::new(),
            None => return Err(invalid(format!("thread not found: {id}"))),
        };
        if params["sortDirection"] != "asc" {
            turns.reverse();
        }
        let (offset, limit) = page(params)?;
        let total = turns.len();
        let data: Vec<Value> = turns.into_iter().skip(offset).take(limit).collect();
        let next = offset + limit;
        Ok(
            json!({"data": data, "nextCursor": (next < total).then(|| next.to_string()), "backwardsCursor": null}),
        )
    }

    /// Saved turns; a running turn is reported with its live id and status.
    fn turns(&self, thread: &Thread, messages: &[Value]) -> Vec<Value> {
        let mut turns = history_turns(messages);
        let state = thread.state.lock().unwrap();
        if let Some(active) = &state.active {
            match turns.last_mut() {
                Some(last) if last["status"] == "inProgress" => last["id"] = json!(active.turn_id),
                _ => turns.push(turn_json(
                    &active.turn_id,
                    Vec::new(),
                    "full",
                    "inProgress",
                    None,
                    Some(active.started_at),
                    None,
                )),
            }
        }
        turns
    }

    async fn thread_name_set(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let name = params["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| invalid("name is required"))?
            .to_owned();
        let saved = headless::saved(&self.paths, &id).await;
        let loaded = self.loaded(&id);
        if !saved && loaded.is_none() {
            return Err(invalid(format!("thread not found: {id}")));
        }
        if let Some(thread) = &loaded {
            let mut state = thread.state.lock().unwrap();
            state.name = Some(name.clone());
            state.name_pending = !saved;
        }
        if saved {
            let (rename, title) = (id.clone(), name.clone());
            self.blocking(move |paths| paths.open_stores()?.rename_session(&rename, &title))
                .await?;
        }
        self.notify(
            "thread/name/updated",
            json!({"threadId": id, "threadName": name}),
        );
        Ok(json!({}))
    }

    async fn thread_archive(&self, params: &Value, archived: bool) -> RpcResult {
        let id = thread_id(params)?;
        let target = id.clone();
        self.blocking(move |paths| {
            paths
                .open_stores()?
                .open_session(&target)?
                .set_archived(archived)
        })
        .await?;
        self.notify(
            if archived {
                "thread/archived"
            } else {
                "thread/unarchived"
            },
            json!({"threadId": id}),
        );
        if archived {
            return Ok(json!({}));
        }
        let (row, _) = self
            .saved(&id)
            .await?
            .ok_or_else(|| invalid(format!("thread not found: {id}")))?;
        Ok(json!({"thread": self.row_thread(&row, Vec::new())}))
    }

    async fn thread_settings_update(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let (thread, _) = self.thread_or_load(&id, params).await?;
        let settings = {
            let state = thread.state.lock().unwrap();
            json!({
                "approvalPolicy": state.approval,
                "sandboxPolicy": state.sandbox,
                "model": state.model.clone().or_else(|| thread.default_model.clone()),
                "reasoningEffort": state.effort.as_deref().map(codex_effort),
            })
        };
        self.notify(
            "thread/settings/updated",
            json!({"threadId": id, "threadSettings": settings}),
        );
        Ok(json!({}))
    }

    fn thread_value(&self, thread: &Thread, turns: Vec<Value>, forked_from: Option<&str>) -> Value {
        let state = thread.state.lock().unwrap();
        let model = state.model.clone().or_else(|| thread.default_model.clone());
        thread_json(&ThreadView {
            id: &thread.id,
            cwd: &thread.cwd,
            name: state.name.as_deref(),
            model: model.as_deref(),
            effort: state.effort.as_deref(),
            created_at: thread.created_at,
            updated_at: now_secs(),
            status: status_value(&state),
            forked_from,
            turns,
        })
    }

    /// The fields shared by the start, resume and fork responses.
    fn thread_response(
        &self,
        thread: &Thread,
        turns: Vec<Value>,
        forked_from: Option<&str>,
    ) -> Value {
        let value = self.thread_value(thread, turns, forked_from);
        let state = thread.state.lock().unwrap();
        json!({
            "thread": value,
            "model": state.model.clone().or_else(|| thread.default_model.clone()).unwrap_or_default(),
            "modelProvider": "deepseek-code",
            "serviceTier": null,
            "disabledPluginIds": [],
            "cwd": thread.cwd,
            "instructionSources": [],
            "approvalPolicy": state.approval,
            "approvalsReviewer": "user",
            "sandbox": state.sandbox,
            "reasoningEffort": state.effort.as_deref().map(codex_effort),
        })
    }

    async fn accept_turn(&self, params: &Value) -> Result<(Value, NewTurn), (i64, String)> {
        let id = thread_id(params)?;
        let input = params["input"].clone();
        let content = sdk_content(&input);
        if content_text(&content).trim().is_empty() && !content.is_array() {
            return Err(invalid("input must not be empty"));
        }
        let (thread, _) = self.thread_or_load(&id, params).await?;
        let (control_tx, control) = mpsc::unbounded_channel();
        let turn_id = uuid::Uuid::new_v4().to_string();
        let started_at = now_secs();
        {
            let mut state = thread.state.lock().unwrap();
            if state.active.is_some() {
                return Err(invalid("thread already has an active turn"));
            }
            state.active = Some(Active {
                turn_id: turn_id.clone(),
                started_at,
                control: control_tx,
            });
        }
        let turn = turn_json(
            &turn_id,
            Vec::new(),
            "notLoaded",
            "inProgress",
            None,
            Some(started_at),
            None,
        );
        Ok((
            json!({"turn": turn}),
            NewTurn {
                thread,
                turn_id,
                started_at,
                content,
                input,
                control,
            },
        ))
    }

    async fn run_turn(self: &Arc<Self>, turn: NewTurn) {
        let NewTurn {
            thread,
            turn_id,
            started_at,
            content,
            input,
            control,
        } = turn;
        let tid = thread.id.clone();
        self.notify(
            "turn/started",
            json!({"threadId": tid, "turn": turn_json(&turn_id, Vec::new(), "notLoaded", "inProgress", None, Some(started_at), None)}),
        );
        self.notify(
            "thread/status/changed",
            json!({"threadId": tid, "status": {"type": "active", "activeFlags": []}}),
        );
        let user = json!({"type": "userMessage", "id": format!("{turn_id}-user"), "clientId": null, "content": input});
        let mut projector = Projector::new(&tid, &turn_id, &thread.cwd);
        for note in projector.whole(user) {
            self.send(note);
        }
        let (model, effort, mode, sandbox) = {
            let state = thread.state.lock().unwrap();
            let mode = self
                .permission_mode
                .clone()
                .unwrap_or_else(|| permission_mode(&state.approval, &state.sandbox).to_owned());
            let sandbox = state.sandbox_mode.map(str::to_owned);
            (state.model.clone(), state.effort.clone(), mode, sandbox)
        };
        let request = headless::TurnRequest {
            data_dir: self.paths.data_dir.clone(),
            cwd: thread.cwd.clone(),
            session_id: tid.clone(),
            resume: headless::saved(&self.paths, &tid).await,
            model,
            effort,
            permission_mode: Some(mode),
            sandbox,
            content,
        };
        let declined = Arc::new(Mutex::new(HashSet::new()));
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let run = thread.worker.run(request, events_tx, control);
        tokio::pin!(run);
        let outcome = loop {
            tokio::select! {
                biased;
                Some(event) = events.recv() => self.forward(&thread, &mut projector, event, &declined),
                outcome = &mut run => break outcome,
            }
        };
        while let Ok(event) = events.try_recv() {
            self.forward(&thread, &mut projector, event, &declined);
        }
        projector.declined = declined.lock().unwrap().clone();
        let (status, error) = match &outcome {
            Ok(Stop::EndTurn | Stop::MaxTokens) => ("completed", None),
            Ok(Stop::Cancelled) => ("interrupted", None),
            Err(error) => ("failed", Some(format!("{error:#}"))),
        };
        for note in projector.finish() {
            self.send(note);
        }
        let pending_name = {
            let mut state = thread.state.lock().unwrap();
            state.active = None;
            state.waiting = 0;
            std::mem::take(&mut state.name_pending)
                .then(|| state.name.clone())
                .flatten()
        };
        if let Some(name) = pending_name {
            let id = tid.clone();
            let _ = self
                .blocking(move |paths| paths.open_stores()?.rename_session(&id, &name))
                .await;
        }
        let completed_at = now_secs();
        let error = error.map(|message| json!({"message": message, "codexErrorInfo": null, "additionalDetails": null, "misalignment": null}));
        let mut done = turn_json(
            &turn_id,
            Vec::new(),
            "notLoaded",
            status,
            error,
            Some(started_at),
            Some(completed_at),
        );
        done["durationMs"] = json!((completed_at - started_at) * 1000);
        self.notify(
            "thread/status/changed",
            json!({"threadId": tid, "status": {"type": "idle"}}),
        );
        self.notify("turn/completed", json!({"threadId": tid, "turn": done}));
    }

    fn forward(
        self: &Arc<Self>,
        thread: &Arc<Thread>,
        projector: &mut Projector,
        event: TurnEvent,
        declined: &Arc<Mutex<HashSet<String>>>,
    ) {
        projector.declined = declined.lock().unwrap().clone();
        let notes = match event {
            TurnEvent::Text(delta) => projector.text(TextKind::Agent, &delta),
            TurnEvent::Thinking(delta) => projector.text(TextKind::Reasoning, &delta),
            TurnEvent::ToolStart { id, name, input } => projector.tool_start(&id, &name, &input),
            TurnEvent::ToolResult { id, failed, output } => {
                projector.tool_result(&id, failed, &output)
            }
            TurnEvent::Permission {
                id,
                name,
                input,
                reply,
            } => {
                let notes = projector.tool_start(&id, &name, &input);
                let (method, params) = projector.approval(&id, &name, &input);
                let server = self.clone();
                let thread = thread.clone();
                let declined = declined.clone();
                tokio::spawn(async move {
                    let mut reply = reply;
                    let request_id = server.next_id.fetch_add(1, Ordering::Relaxed);
                    let decision = tokio::select! {
                        decision = server.ask(&thread, request_id, method, params) => decision,
                        // The turn ended before the client answered.
                        _ = reply.closed() => {
                            server.pending.lock().unwrap().remove(&request_id);
                            server.notify("serverRequest/resolved", json!({"threadId": thread.id, "requestId": request_id}));
                            return;
                        }
                    };
                    let verdict = match decision.as_str() {
                        "accept" => Verdict::Once,
                        "acceptForSession" => Verdict::Session,
                        _ => Verdict::Deny,
                    };
                    if verdict == Verdict::Deny {
                        declined.lock().unwrap().insert(id);
                    }
                    let _ = reply.send(verdict);
                    if decision == "cancel" {
                        if let Some(active) = &thread.state.lock().unwrap().active {
                            let _ = active.control.send(Control::Cancel);
                        }
                    }
                });
                notes
            }
        };
        for note in notes {
            self.send(note);
        }
    }

    /// Sends one approval request and waits for the client's decision; any
    /// failure counts as a decline.
    async fn ask(
        &self,
        thread: &Thread,
        request_id: i64,
        method: &'static str,
        params: Value,
    ) -> String {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(request_id, tx);
        self.set_waiting(thread, 1);
        self.send(json!({"id": request_id, "method": method, "params": params}));
        let decision = rx
            .await
            .ok()
            .and_then(|response| response["result"]["decision"].as_str().map(str::to_owned));
        self.set_waiting(thread, -1);
        self.notify(
            "serverRequest/resolved",
            json!({"threadId": thread.id, "requestId": request_id}),
        );
        decision.unwrap_or_else(|| "decline".to_owned())
    }

    fn set_waiting(&self, thread: &Thread, change: isize) {
        let status = {
            let mut state = thread.state.lock().unwrap();
            if state.active.is_none() {
                return;
            }
            state.waiting = state.waiting.saturating_add_signed(change);
            status_value(&state)
        };
        self.notify(
            "thread/status/changed",
            json!({"threadId": thread.id, "status": status}),
        );
    }

    fn turn_steer(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let thread = self
            .loaded(&id)
            .ok_or_else(|| invalid("no active turn to steer"))?;
        let content = sdk_content(&params["input"]);
        let state = thread.state.lock().unwrap();
        let active = state
            .active
            .as_ref()
            .ok_or_else(|| invalid("no active turn to steer"))?;
        if let Some(expected) = params["expectedTurnId"].as_str() {
            if expected != active.turn_id {
                return Err(invalid(format!(
                    "expected active turn id {expected} but found {}",
                    active.turn_id
                )));
            }
        }
        active
            .control
            .send(Control::Steer(content))
            .map_err(|_| invalid("no active turn to steer"))?;
        let turn_id = active.turn_id.clone();
        drop(state);
        let item = json!({"type": "userMessage", "id": uuid::Uuid::new_v4().to_string(), "clientId": null, "content": params["input"]});
        for note in Projector::new(&id, &turn_id, &thread.cwd).whole(item) {
            self.send(note);
        }
        Ok(json!({"turnId": turn_id}))
    }

    fn turn_interrupt(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let thread = self
            .loaded(&id)
            .ok_or_else(|| invalid("no active turn to interrupt"))?;
        let state = thread.state.lock().unwrap();
        let active = state
            .active
            .as_ref()
            .ok_or_else(|| invalid("no active turn to interrupt"))?;
        // A turn id read from history differs from the live one; the thread
        // has only one running turn either way.
        let _ = active.control.send(Control::Cancel);
        Ok(json!({}))
    }
}

/// Applies the settings a thread or turn request may carry.
fn apply_settings(state: &mut ThreadState, params: &Value, cwd: &Path) {
    if let Some(model) = params["model"].as_str().filter(|m| !m.is_empty()) {
        state.model = Some(model.to_owned());
    }
    if let Some(effort) = params["effort"]
        .as_str()
        .or_else(|| params["reasoningEffort"].as_str())
    {
        state.effort = dcl_effort(effort).map(str::to_owned);
    }
    if !params["approvalPolicy"].is_null() {
        state.approval = params["approvalPolicy"].clone();
    }
    for key in ["sandboxPolicy", "sandbox"] {
        if !params[key].is_null() {
            state.sandbox = sandbox_policy(&params[key], cwd);
            state.sandbox_mode = sandbox_mode(&state.sandbox);
        }
    }
}

/// A Codex `SandboxPolicy` from a policy object or a `SandboxMode` name.
fn sandbox_policy(value: &Value, cwd: &Path) -> Value {
    match value.as_str() {
        Some("danger-full-access") => json!({"type": "dangerFullAccess"}),
        Some("read-only") => json!({"type": "readOnly", "networkAccess": false}),
        Some(_) => json!({"type": "workspaceWrite", "writableRoots": [cwd], "networkAccess": false,
                          "excludeTmpdirEnvVar": false, "excludeSlashTmp": false}),
        None => value.clone(),
    }
}

/// The `--sandbox` mode for a Codex `SandboxPolicy`. `workspaceWrite` is
/// dcl's default and clients send it routinely, so it passes nothing: the
/// child's settings decide, and a platform without a sandbox backend still
/// runs commands (an explicit mode would refuse them). An external sandbox
/// already confines the server, so dcl adds none.
fn sandbox_mode(policy: &Value) -> Option<&'static str> {
    match policy["type"].as_str()? {
        "readOnly" => Some("read-only"),
        "dangerFullAccess" | "externalSandbox" => Some("danger-full-access"),
        _ => None,
    }
}

/// The dcl permission mode for a Codex approval policy. `never` runs tools
/// without asking, except that a read-only sandbox refuses whatever would
/// need approval; `on-request` (or none) uses auto mode; any other policy,
/// such as `untrusted`, asks.
fn permission_mode(approval: &Value, sandbox: &Value) -> &'static str {
    // `on-request` is Codex's default: routine work runs without asking, as
    // in dcl's auto mode, and risky calls still come to the client.
    if approval.is_null() || approval == "on-request" {
        return "auto";
    }
    match (approval.as_str(), sandbox["type"].as_str()) {
        (Some("never"), Some("readOnly")) => "dont-ask",
        (Some("never"), _) => "bypass",
        _ => "ask",
    }
}

fn dcl_effort(codex: &str) -> Option<&'static str> {
    match codex {
        "none" => Some("off"),
        "minimal" | "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

fn codex_effort(dcl: &str) -> String {
    if dcl == "off" {
        "none".to_owned()
    } else {
        dcl.to_owned()
    }
}

fn status_value(state: &ThreadState) -> Value {
    match &state.active {
        Some(_) if state.waiting > 0 => {
            json!({"type": "active", "activeFlags": ["waitingOnApproval"]})
        }
        Some(_) => json!({"type": "active", "activeFlags": []}),
        None => json!({"type": "idle"}),
    }
}

fn page(params: &Value) -> Result<(usize, usize), (i64, String)> {
    let offset = match params["cursor"].as_str() {
        Some(cursor) => cursor
            .parse::<usize>()
            .map_err(|_| invalid("invalid cursor"))?,
        None => 0,
    };
    let limit = params["limit"]
        .as_u64()
        .map_or(25, |limit| limit.clamp(1, 100) as usize);
    Ok((offset, limit))
}

fn project_json(
    id: &str,
    name: &str,
    roots: &[PathBuf],
    created: i64,
    updated: i64,
    position: usize,
) -> Value {
    json!({
        "id": id, "name": name, "roots": roots.iter().map(|root| json!({"path": root})).collect::<Vec<_>>(),
        "metadata": {}, "position": position, "createdAt": created, "updatedAt": updated, "recencyAt": null,
    })
}

/// Codex `Model` entries for every enabled text model of every enabled provider.
fn model_entries(
    providers: &[deepseek_code_core::native_engine::provider_manager::Provider],
    default: Option<&str>,
    default_effort: Option<&str>,
) -> Vec<Value> {
    let efforts: Vec<Value> = EFFORTS
        .iter()
        .map(|effort| json!({"reasoningEffort": effort, "description": ""}))
        .collect();
    let mut entries: Vec<Value> = providers
        .iter()
        .filter(|provider| provider.enabled)
        .flat_map(|provider| {
            let efforts = efforts.clone();
            provider.models.iter().filter(|model| model.enabled && model.supports_text).map(move |model| {
                let id = format!("{}::{}", provider.id, model.id);
                let name = if model.name.is_empty() { &model.id } else { &model.name };
                let mut modalities = vec!["text"];
                if model.supports_vision.or_else(|| deepseek_code_core::native_engine::opencode_catalog::supports_vision(&model.id)) == Some(true) {
                    modalities.push("image");
                }
                json!({
                    "id": id, "model": id, "upgrade": null, "upgradeInfo": null, "availabilityNux": null,
                    "displayName": format!("{name} ({})", provider.name), "description": "", "modelSpecialty": null,
                    "hidden": false, "supportedReasoningEfforts": efforts,
                    // Not a listed effort when dcl has no saved default, so a
                    // client leaves the effort to dcl.
                    "defaultReasoningEffort": default_effort.unwrap_or("default"),
                    "inputModalities": modalities, "supportsPersonality": false, "multiAgentVersion": null,
                    "additionalSpeedTiers": [], "serviceTiers": [], "defaultServiceTier": null,
                    "availableAccessPrograms": null, "isDefault": Some(id.as_str()) == default,
                })
            })
        })
        .collect();
    if let Some(default) =
        default.filter(|default| !entries.iter().any(|entry| entry["id"] == *default))
    {
        // An alias or temporary provider is still the model turns use.
        let mut entry = entries.first().cloned().unwrap_or_else(|| {
            json!({"upgrade": null, "upgradeInfo": null, "availabilityNux": null, "description": "", "modelSpecialty": null,
                   "hidden": false, "supportedReasoningEfforts": efforts, "inputModalities": ["text"],
                   "supportsPersonality": false, "multiAgentVersion": null, "additionalSpeedTiers": [],
                   "serviceTiers": [], "defaultServiceTier": null, "availableAccessPrograms": null})
        });
        entry["id"] = json!(default);
        entry["model"] = json!(default);
        entry["displayName"] = json!(default);
        entry["defaultReasoningEffort"] = json!(default_effort.unwrap_or("default"));
        entry["isDefault"] = json!(true);
        entries.insert(0, entry);
    }
    entries
}

struct ThreadView<'a> {
    id: &'a str,
    cwd: &'a Path,
    name: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    created_at: i64,
    updated_at: i64,
    status: Value,
    forked_from: Option<&'a str>,
    turns: Vec<Value>,
}

fn thread_json(view: &ThreadView) -> Value {
    json!({
        "id": view.id, "sessionId": view.id, "forkedFromId": view.forked_from, "parentThreadId": null,
        "preview": view.name.unwrap_or(""), "ephemeral": false, "section": null, "sectionEnteredAt": null,
        "projectId": null, "historyMode": "legacy", "modelProvider": "deepseek-code", "model": view.model,
        "reasoningEffort": view.effort.map(codex_effort), "createdAt": view.created_at, "updatedAt": view.updated_at,
        "recencyAt": null, "status": view.status, "path": null, "cwd": view.cwd,
        "cliVersion": env!("CARGO_PKG_VERSION"), "originator": null, "source": "appServer", "threadSource": null,
        "agentNickname": null, "agentRole": null, "gitInfo": null, "name": view.name, "turns": view.turns,
    })
}

fn turn_json(
    id: &str,
    items: Vec<Value>,
    view: &str,
    status: &str,
    error: Option<Value>,
    started: Option<i64>,
    completed: Option<i64>,
) -> Value {
    json!({
        "id": id, "rootTurnId": null, "items": items, "itemsView": view, "status": status, "error": error,
        "startedAt": started, "completedAt": completed, "durationMs": null,
    })
}

/// SDK user content for Codex `UserInput` items: a plain string for text,
/// or text and `image_url` blocks when images are attached.
fn sdk_content(input: &Value) -> Value {
    let mut blocks = Vec::new();
    for item in input.as_array().into_iter().flatten() {
        match item["type"].as_str().unwrap_or("") {
            "text" => blocks.extend(
                item["text"]
                    .as_str()
                    .map(|text| json!({"type": "text", "text": text})),
            ),
            "image" => blocks.extend(
                item["url"]
                    .as_str()
                    .map(|url| json!({"type": "image_url", "image_url": {"url": url}})),
            ),
            "localImage" => {
                if let Some(url) = item["path"]
                    .as_str()
                    .and_then(|path| image_data_url(Path::new(path)))
                {
                    blocks.push(json!({"type": "image_url", "image_url": {"url": url}}));
                }
            }
            "mention" => blocks.extend(
                item["path"]
                    .as_str()
                    .map(|path| json!({"type": "text", "text": format!("@{path}")})),
            ),
            "skill" => blocks.extend(
                item["name"]
                    .as_str()
                    .map(|name| json!({"type": "text", "text": format!("/{name}")})),
            ),
            _ => {}
        }
    }
    if blocks.iter().any(|block| block["type"] == "image_url") {
        Value::Array(blocks)
    } else {
        json!(content_text(&Value::Array(blocks)))
    }
}

fn image_data_url(path: &Path) -> Option<String> {
    use base64::Engine as _;
    let mime = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    let bytes = std::fs::read(path).ok()?;
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// Codex `UserInput` items for stored user content.
fn user_inputs(content: &Value) -> Vec<Value> {
    match content {
        Value::String(text) => vec![json!({"type": "text", "text": text, "text_elements": []})],
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => Some(json!({"type": "text", "text": block["text"], "text_elements": []})),
                "image_url" => Some(json!({"type": "image", "url": block["image_url"]["url"]})),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Codex turns for a saved conversation: each user message starts a turn
/// with the message id as the turn id.
fn history_turns(messages: &[Value]) -> Vec<Value> {
    let mut turns: Vec<Value> = Vec::new();
    for message in messages {
        let id = message["id"].as_str().unwrap_or("");
        let created = message["created_at"].as_str().map(secs);
        if message["is_compact_boundary"].as_bool().unwrap_or(false) {
            if let Some(turn) = turns.last_mut() {
                turn["items"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type": "contextCompaction", "id": id}));
            }
            continue;
        }
        let role = message["role"].as_str().unwrap_or("");
        if role == "user" {
            let user = json!({"type": "userMessage", "id": id, "clientId": null, "content": user_inputs(&message["content"])});
            turns.push(turn_json(
                id,
                vec![user],
                "full",
                "completed",
                None,
                created,
                None,
            ));
            continue;
        }
        if role != "assistant" {
            continue;
        }
        if turns.is_empty() {
            turns.push(turn_json(
                id,
                Vec::new(),
                "full",
                "completed",
                None,
                created,
                None,
            ));
        }
        let turn = turns.last_mut().unwrap();
        let items = turn["items"].as_array_mut().unwrap();
        if let Some(thinking) = message["thinking"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
        {
            items.push(json!({"type": "reasoning", "id": format!("{id}-reasoning"), "summary": [], "content": [thinking]}));
        }
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            let status = match call["status"].as_str() {
                Some("done") => "completed",
                _ => "failed",
            };
            items.push(tool_item(
                call["id"].as_str().unwrap_or(""),
                call["name"].as_str().unwrap_or("tool"),
                &call["input"],
                status,
                call["result"].as_str(),
                None,
            ));
        }
        let text = content_text(&message["content"]);
        if !text.trim().is_empty() {
            items.push(json!({"type": "agentMessage", "id": id, "text": text, "phase": null, "memoryCitation": null}));
        }
        if let Some(record) = message.get("turn").filter(|record| record.is_object()) {
            turn["status"] = json!(match record["status"].as_str() {
                Some("failed") => "failed",
                Some("cancelled") => "interrupted",
                Some("running") => "inProgress",
                _ => "completed",
            });
            if let Some(started) = record["startedAt"].as_str() {
                turn["startedAt"] = json!(secs(started));
            }
            if let Some(ended) = record["endedAt"].as_str() {
                turn["completedAt"] = json!(secs(ended));
            }
            if let Some(elapsed) = record["elapsedMs"].as_u64() {
                turn["durationMs"] = json!(elapsed);
            }
        }
    }
    for turn in &mut turns {
        for item in turn["items"].as_array_mut().unwrap() {
            clip_item(item);
        }
    }
    turns
}

/// Shortens the long texts of a replayed item: reasoning and tool output.
fn clip_item(item: &mut Value) {
    let fields: &[&[&str]] = match item["type"].as_str() {
        Some("reasoning") => &[&["content", "0"]],
        Some("commandExecution") => &[&["aggregatedOutput"]],
        Some("dynamicToolCall") => &[&["output"], &["contentItems", "0", "text"]],
        Some("mcpToolCall") => &[&["result", "content", "0", "text"], &["error", "message"]],
        _ => &[],
    };
    for path in fields {
        let found = path
            .iter()
            .try_fold(&mut *item, |value, key| match key.parse::<usize>() {
                Ok(index) => value.get_mut(index),
                Err(_) => value.get_mut(*key),
            });
        if let Some(value) = found {
            if let Some(clipped) = value
                .as_str()
                .and_then(|text| clip(text, HISTORY_TEXT_LIMIT))
            {
                *value = json!(clipped);
            }
        }
    }
}

/// The start and end of a text longer than `limit` bytes, with the size of
/// the omitted middle; `None` when it fits.
fn clip(text: &str, limit: usize) -> Option<String> {
    if text.len() <= limit {
        return None;
    }
    let half = limit / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    let omitted = text[head..tail].chars().count();
    Some(format!(
        "{}\n\n[… {omitted} characters omitted …]\n\n{}",
        &text[..head],
        &text[tail..]
    ))
}

fn mcp_name(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix("mcp__")?.split_once("__")
}

fn is_file_tool(name: &str) -> bool {
    matches!(
        name,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "ApplyPatch"
    )
}

/// Lines prefixed for a minimal diff.
fn prefixed(text: &str, prefix: char) -> String {
    text.lines()
        .map(|line| format!("{prefix}{line}\n"))
        .collect()
}

/// Codex `FileUpdateChange`s described by a file tool's input.
fn file_changes(name: &str, input: &Value) -> Vec<Value> {
    let path = input["file_path"]
        .as_str()
        .or_else(|| input["notebook_path"].as_str())
        .unwrap_or("");
    let update = json!({"type": "update", "move_path": null});
    match name {
        "Write" => vec![
            json!({"path": path, "kind": {"type": "add"}, "diff": prefixed(input["content"].as_str().unwrap_or(""), '+')}),
        ],
        "Edit" => {
            let diff = prefixed(input["old_string"].as_str().unwrap_or(""), '-')
                + &prefixed(input["new_string"].as_str().unwrap_or(""), '+');
            vec![json!({"path": path, "kind": update, "diff": diff})]
        }
        "MultiEdit" => {
            let diff: String = input["edits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|edit| {
                    prefixed(edit["old_string"].as_str().unwrap_or(""), '-')
                        + &prefixed(edit["new_string"].as_str().unwrap_or(""), '+')
                })
                .collect();
            vec![json!({"path": path, "kind": update, "diff": diff})]
        }
        "NotebookEdit" => vec![
            json!({"path": path, "kind": update, "diff": prefixed(input["new_source"].as_str().unwrap_or(""), '+')}),
        ],
        _ => patch_changes(
            input["patch"]
                .as_str()
                .or_else(|| input["input"].as_str())
                .unwrap_or(""),
        ),
    }
}

/// One change per file section of an apply_patch document.
fn patch_changes(patch: &str) -> Vec<Value> {
    let mut changes: Vec<Value> = Vec::new();
    for line in patch.lines() {
        let header = [
            ("*** Add File: ", "add"),
            ("*** Delete File: ", "delete"),
            ("*** Update File: ", "update"),
        ]
        .iter()
        .find_map(|(prefix, kind)| line.strip_prefix(prefix).map(|path| (path.trim(), *kind)));
        if let Some((path, kind)) = header {
            let kind = if kind == "update" {
                json!({"type": "update", "move_path": null})
            } else {
                json!({"type": kind})
            };
            changes.push(json!({"path": path, "kind": kind, "diff": ""}));
        } else if let Some(path) = line.strip_prefix("*** Move to: ") {
            if let Some(change) = changes.last_mut() {
                change["kind"]["move_path"] = json!(path.trim());
            }
        } else if line != "*** Begin Patch" && line != "*** End Patch" {
            if let Some(change) = changes.last_mut() {
                let diff = change["diff"].as_str().unwrap_or("").to_owned() + line + "\n";
                change["diff"] = json!(diff);
            }
        }
    }
    changes
}

/// The Codex item for one dcl tool call. `status` is a command status
/// (`inProgress`, `completed`, `failed` or `declined`).
fn tool_item(
    id: &str,
    name: &str,
    input: &Value,
    status: &str,
    output: Option<&str>,
    duration: Option<i64>,
) -> Value {
    let plain = |output: &str| headless::tool_output(output);
    if name == "Bash" {
        let command = input["command"].as_str().unwrap_or("");
        let (aggregated, exit_code) = match output
            .map(|output| shell_result(output).unwrap_or_else(|| (output.to_owned(), None)))
        {
            Some((text, code)) => (Some(text), code),
            None => (None, None),
        };
        return json!({
            "type": "commandExecution", "id": id, "command": command, "cwd": input["cwd"].as_str(), "processId": null,
            "source": "agent", "status": status, "commandActions": [{"type": "unknown", "command": command}],
            "aggregatedOutput": aggregated, "exitCode": exit_code, "durationMs": duration,
        });
    }
    if is_file_tool(name) {
        return json!({"type": "fileChange", "id": id, "changes": file_changes(name, input), "status": status});
    }
    // MCP and dynamic tool calls have no declined status.
    let status = if status == "declined" {
        "failed"
    } else {
        status
    };
    let failed = status == "failed";
    if let Some((server, tool)) = mcp_name(name) {
        let finished = output.is_some() && status != "inProgress";
        let result = (finished && !failed).then(|| json!({"content": [{"type": "text", "text": output.map(plain)}], "structuredContent": null, "_meta": null}));
        let error = (finished && failed).then(|| json!({"message": output.map(plain)}));
        return json!({
            "type": "mcpToolCall", "id": id, "server": server, "tool": tool, "status": status, "arguments": input,
            "result": result, "error": error, "durationMs": duration,
        });
    }
    let text = output.map(plain);
    json!({
        "type": "dynamicToolCall", "id": id, "namespace": null, "tool": name, "arguments": input, "status": status,
        "contentItems": text.as_ref().map(|text| json!([{"type": "inputText", "text": text}])),
        "success": (status != "inProgress").then_some(!failed), "durationMs": duration,
        // Read by clients that show a tool result as plain output.
        "output": text,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextKind {
    Agent,
    Reasoning,
}

struct OpenText {
    kind: TextKind,
    id: String,
    text: String,
}

struct OpenTool {
    name: String,
    input: Value,
    started_ms: i64,
}

/// Turns one live turn's events into Codex item notifications.
struct Projector {
    thread: String,
    turn: String,
    cwd: PathBuf,
    open: Option<OpenText>,
    tools: HashMap<String, OpenTool>,
    /// Tool calls the client declined.
    declined: HashSet<String>,
    next: usize,
}

impl Projector {
    fn new(thread: &str, turn: &str, cwd: &Path) -> Self {
        Self {
            thread: thread.to_owned(),
            turn: turn.to_owned(),
            cwd: cwd.to_owned(),
            open: None,
            tools: HashMap::new(),
            declined: HashSet::new(),
            next: 0,
        }
    }

    fn started(&self, item: Value) -> Value {
        notification(
            "item/started",
            json!({"item": item, "threadId": self.thread, "turnId": self.turn, "startedAtMs": now_ms()}),
        )
    }

    fn completed(&self, item: Value) -> Value {
        notification(
            "item/completed",
            json!({"item": item, "threadId": self.thread, "turnId": self.turn, "completedAtMs": now_ms()}),
        )
    }

    /// An item that starts and completes at once.
    fn whole(&self, item: Value) -> Vec<Value> {
        vec![self.started(item.clone()), self.completed(item)]
    }

    fn text_item(open: &OpenText) -> Value {
        match open.kind {
            TextKind::Agent => {
                json!({"type": "agentMessage", "id": open.id, "text": open.text, "phase": null, "memoryCitation": null})
            }
            TextKind::Reasoning => {
                let content: Vec<&str> = if open.text.is_empty() {
                    Vec::new()
                } else {
                    vec![&open.text]
                };
                json!({"type": "reasoning", "id": open.id, "summary": [], "content": content})
            }
        }
    }

    fn close_text(&mut self) -> Vec<Value> {
        match self.open.take() {
            Some(open) => vec![self.completed(Self::text_item(&open))],
            None => Vec::new(),
        }
    }

    fn text(&mut self, kind: TextKind, delta: &str) -> Vec<Value> {
        let mut notes = Vec::new();
        if self.open.as_ref().is_some_and(|open| open.kind != kind) {
            notes.extend(self.close_text());
        }
        if self.open.is_none() {
            self.next += 1;
            let open = OpenText {
                kind,
                id: format!("{}-{}", self.turn, self.next),
                text: String::new(),
            };
            notes.push(self.started(Self::text_item(&open)));
            self.open = Some(open);
        }
        let open = self.open.as_mut().unwrap();
        open.text.push_str(delta);
        let id = open.id.clone();
        notes.push(match kind {
            TextKind::Agent => notification(
                "item/agentMessage/delta",
                json!({"threadId": self.thread, "turnId": self.turn, "itemId": id, "delta": delta}),
            ),
            TextKind::Reasoning => notification(
                "item/reasoning/textDelta",
                json!({"threadId": self.thread, "turnId": self.turn, "itemId": id, "delta": delta, "contentIndex": 0}),
            ),
        });
        notes
    }

    fn item(&self, id: &str, tool: &OpenTool, status: &str, output: Option<&str>) -> Value {
        let mut input = tool.input.clone();
        if tool.name == "Bash" && input["cwd"].is_null() && input.is_object() {
            input["cwd"] = json!(self.cwd);
        }
        let duration = (status != "inProgress").then(|| now_ms() - tool.started_ms);
        tool_item(id, &tool.name, &input, status, output, duration)
    }

    fn tool_start(&mut self, id: &str, name: &str, input: &Value) -> Vec<Value> {
        if self.tools.contains_key(id) {
            return Vec::new();
        }
        let mut notes = self.close_text();
        let tool = OpenTool {
            name: name.to_owned(),
            input: input.clone(),
            started_ms: now_ms(),
        };
        notes.push(self.started(self.item(id, &tool, "inProgress", None)));
        self.tools.insert(id.to_owned(), tool);
        notes
    }

    fn tool_result(&mut self, id: &str, failed: bool, output: &str) -> Vec<Value> {
        let mut notes = self.tool_start(id, "tool", &json!({}));
        let tool = self.tools.remove(id).unwrap();
        let status = if self.declined.contains(id) {
            "declined"
        } else if failed {
            "failed"
        } else {
            "completed"
        };
        notes.push(self.completed(self.item(id, &tool, status, Some(output))));
        notes
    }

    /// The approval request for a pending tool call.
    fn approval(&self, id: &str, name: &str, input: &Value) -> (&'static str, Value) {
        let mut params = json!({"threadId": self.thread, "turnId": self.turn, "itemId": id, "startedAtMs": now_ms()});
        if is_file_tool(name) {
            params["reason"] = json!(format!("{name} wants to change files"));
            return ("item/fileChange/requestApproval", params);
        }
        let command = match input["command"].as_str() {
            Some(command) if name == "Bash" => command.to_owned(),
            _ => format!("{name} {input}"),
        };
        params["kind"] = json!("command");
        params["approvalId"] = Value::Null;
        params["environmentId"] = Value::Null;
        params["command"] = json!(command);
        params["cwd"] = json!(self.cwd);
        params["commandActions"] = json!([{"type": "unknown", "command": command}]);
        if name != "Bash" {
            params["reason"] = json!(format!("{name} needs approval"));
        }
        ("item/commandExecution/requestApproval", params)
    }

    /// Completes everything still open when the turn ends; unfinished tools failed.
    fn finish(&mut self) -> Vec<Value> {
        let mut notes = self.close_text();
        let mut open: Vec<(String, OpenTool)> = self.tools.drain().collect();
        open.sort_by_key(|(_, tool)| tool.started_ms);
        for (id, tool) in open {
            let status = if self.declined.contains(&id) {
                "declined"
            } else {
                "failed"
            };
            notes.push(self.completed(self.item(&id, &tool, status, None)));
        }
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn methods(notes: &[Value]) -> Vec<&str> {
        notes
            .iter()
            .map(|note| note["method"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn live_events_become_items_in_order() {
        let mut projector = Projector::new("t", "turn", Path::new("/w"));
        let mut notes = projector.text(TextKind::Reasoning, "plan");
        notes.extend(projector.text(TextKind::Agent, "Hel"));
        notes.extend(projector.text(TextKind::Agent, "lo"));
        notes.extend(projector.tool_start("b1", "Bash", &json!({"command":"echo hi"})));
        notes.extend(projector.tool_result(
            "b1",
            false,
            r#"{"exit_code":0,"stdout":"hi\n","stderr":""}"#,
        ));
        notes.extend(projector.tool_start(
            "w1",
            "Write",
            &json!({"file_path":"/w/a.txt","content":"x"}),
        ));
        projector.declined.insert("w1".into());
        notes.extend(projector.finish());
        assert_eq!(
            methods(&notes),
            [
                "item/started",
                "item/reasoning/textDelta",
                "item/completed",
                "item/started",
                "item/agentMessage/delta",
                "item/agentMessage/delta",
                "item/completed",
                "item/started",
                "item/completed",
                "item/started",
                "item/completed"
            ]
        );
        assert_eq!(notes[2]["params"]["item"]["content"], json!(["plan"]));
        assert_eq!(
            notes[6]["params"]["item"],
            json!({"type":"agentMessage","id":"turn-2","text":"Hello","phase":null,"memoryCitation":null})
        );
        let command = &notes[8]["params"]["item"];
        assert_eq!(command["type"], "commandExecution");
        assert_eq!(command["status"], "completed");
        assert_eq!(command["aggregatedOutput"], "hi\n");
        assert_eq!(command["exitCode"], 0);
        assert_eq!(command["cwd"], "/w");
        let write = &notes[10]["params"]["item"];
        assert_eq!(write["type"], "fileChange");
        assert_eq!(write["status"], "declined");
        assert_eq!(
            write["changes"][0],
            json!({"path":"/w/a.txt","kind":{"type":"add"},"diff":"+x\n"})
        );
        assert!(notes
            .iter()
            .all(|note| note["params"]["turnId"] == "turn" && note["params"]["threadId"] == "t"));
    }

    #[test]
    fn tools_map_to_codex_item_types() {
        let mcp = tool_item(
            "m",
            "mcp__docs__search",
            &json!({"q":"x"}),
            "completed",
            Some("found"),
            Some(5),
        );
        assert_eq!(
            (
                mcp["type"].as_str(),
                mcp["server"].as_str(),
                mcp["tool"].as_str()
            ),
            (Some("mcpToolCall"), Some("docs"), Some("search"))
        );
        assert_eq!(mcp["result"]["content"][0]["text"], "found");
        let failed = tool_item(
            "m",
            "mcp__docs__search",
            &json!({}),
            "declined",
            Some("no"),
            None,
        );
        assert_eq!(
            (
                failed["status"].as_str(),
                failed["error"]["message"].as_str()
            ),
            (Some("failed"), Some("no"))
        );
        let read = tool_item(
            "r",
            "Read",
            &json!({"file_path":"a"}),
            "completed",
            Some("text"),
            None,
        );
        assert_eq!(read["type"], "dynamicToolCall");
        assert_eq!(read["success"], true);
        assert_eq!(read["output"], "text");
        let running = tool_item("r", "Read", &json!({}), "inProgress", None, None);
        assert!(running["success"].is_null() && running["contentItems"].is_null());
        let edit = tool_item(
            "e",
            "Edit",
            &json!({"file_path":"f","old_string":"a","new_string":"b"}),
            "completed",
            Some("ok"),
            None,
        );
        assert_eq!(edit["changes"][0]["diff"], "-a\n+b\n");
    }

    #[test]
    fn apply_patch_sections_become_changes() {
        let patch = "*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n@@\n-x\n+y\n*** Add File: c.rs\n+new\n*** Delete File: d.rs\n*** End Patch";
        let changes = patch_changes(patch);
        assert_eq!(changes.len(), 3);
        assert_eq!(
            changes[0],
            json!({"path":"a.rs","kind":{"type":"update","move_path":"b.rs"},"diff":"@@\n-x\n+y\n"})
        );
        assert_eq!(changes[1]["kind"], json!({"type":"add"}));
        assert_eq!(changes[2]["kind"], json!({"type":"delete"}));
    }

    #[test]
    fn approvals_use_the_codex_request_for_the_tool() {
        let projector = Projector::new("t", "turn", Path::new("/w"));
        let (method, params) = projector.approval("b", "Bash", &json!({"command":"ls"}));
        assert_eq!(method, "item/commandExecution/requestApproval");
        assert_eq!(
            (
                params["command"].as_str(),
                params["kind"].as_str(),
                params["itemId"].as_str()
            ),
            (Some("ls"), Some("command"), Some("b"))
        );
        let (method, params) = projector.approval("w", "Write", &json!({"file_path":"a"}));
        assert_eq!(method, "item/fileChange/requestApproval");
        assert_eq!(params["threadId"], "t");
        let (method, params) = projector.approval("f", "WebFetch", &json!({"url":"u"}));
        assert_eq!(method, "item/commandExecution/requestApproval");
        assert!(params["command"].as_str().unwrap().starts_with("WebFetch "));
    }

    #[test]
    fn long_replayed_texts_keep_their_start_and_end() {
        assert_eq!(clip("short", 16), None);
        // Multi-byte characters are never split.
        let clipped = clip(&"字".repeat(10), 8).unwrap();
        assert!(
            clipped.starts_with("字\n\n[… 8 characters omitted …]"),
            "{clipped}"
        );
        assert!(clipped.ends_with("…]\n\n字"), "{clipped}");

        let thinking = format!("first{}last", "x".repeat(100_000));
        let output = format!("top{}bottom", "y".repeat(100_000));
        let shell = json!({"exit_code":0,"stdout":output,"stderr":""}).to_string();
        let messages = json!([
            {"id":"u1","role":"user","content":"go"},
            {"id":"a1","role":"assistant","content":"ok","thinking":thinking,
             "tool_calls":[
                {"id":"b1","name":"Bash","input":{"command":"cat big"},"result":shell,"status":"done"},
                {"id":"r1","name":"Read","input":{"file_path":"big"},"result":output,"status":"done"},
                {"id":"m1","name":"mcp__srv__tool","input":{},"result":output,"status":"done"}]}
        ]);
        let turns = history_turns(messages.as_array().unwrap());
        let items = turns[0]["items"].as_array().unwrap();
        let texts = [
            &items[1]["content"][0],
            &items[2]["aggregatedOutput"],
            &items[3]["output"],
            &items[3]["contentItems"][0]["text"],
            &items[4]["result"]["content"][0]["text"],
        ];
        for text in texts {
            let text = text.as_str().unwrap();
            assert!(text.len() < HISTORY_TEXT_LIMIT + 100, "{}", text.len());
            assert!(text.contains("characters omitted"));
        }
        assert!(texts[0].as_str().unwrap().starts_with("first"));
        assert!(texts[0].as_str().unwrap().ends_with("last"));
        assert!(texts[1].as_str().unwrap().ends_with("bottom"));
        // Short texts stay as they are.
        assert_eq!(items[5]["text"], "ok");
    }

    #[test]
    fn history_groups_messages_into_turns() {
        let messages = json!([
            {"id":"u1","role":"user","content":"run it","created_at":"2026-12-05T00:00:00+00:00"},
            {"id":"a1","role":"assistant","content":"Done.","thinking":"plan",
             "turn":{"turnId":"x","startedAt":"2026-12-05T00:00:00+00:00","endedAt":"2026-12-05T00:00:03+00:00","elapsedMs":3000,"status":"completed"},
             "tool_calls":[{"id":"b1","name":"Bash","input":{"command":"echo hi"},"result":"{\"exit_code\":0,\"stdout\":\"hi\\n\",\"stderr\":\"\"}","status":"done"}]},
            {"id":"c1","role":"user","content":"summary","is_compact_boundary":true},
            {"id":"u2","role":"user","content":[{"type":"text","text":"look"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA"}}]},
            {"id":"a2","role":"assistant","content":"","turn":{"turnId":"y","startedAt":"2026-12-05T00:01:00+00:00","status":"cancelled"},
             "tool_calls":[{"id":"w1","name":"Write","input":{"file_path":"a"},"result":null,"status":"running"}]}
        ]);
        let turns = history_turns(messages.as_array().unwrap());
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0]["id"], "u1");
        assert_eq!(turns[0]["status"], "completed");
        assert_eq!(turns[0]["durationMs"], 3000);
        let kinds: Vec<_> = turns[0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "userMessage",
                "reasoning",
                "commandExecution",
                "agentMessage",
                "contextCompaction"
            ]
        );
        assert_eq!(
            turns[0]["items"][0]["content"],
            json!([{"type":"text","text":"run it","text_elements":[]}])
        );
        assert_eq!(turns[0]["items"][2]["id"], "b1");
        assert_eq!(turns[0]["items"][2]["aggregatedOutput"], "hi\n");
        assert_eq!(turns[1]["status"], "interrupted");
        assert_eq!(
            turns[1]["items"][0]["content"][1],
            json!({"type":"image","url":"data:image/png;base64,AA"})
        );
        assert_eq!(turns[1]["items"][1]["status"], "failed");
    }

    #[test]
    fn user_input_becomes_sdk_content() {
        assert_eq!(
            sdk_content(&json!([{"type":"text","text":"hi","text_elements":[]}])),
            json!("hi")
        );
        assert_eq!(
            sdk_content(
                &json!([{"type":"text","text":"see"},{"type":"image","url":"data:image/png;base64,AA"}])
            ),
            json!([{"type":"text","text":"see"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA"}}])
        );
        assert_eq!(
            sdk_content(&json!([{"type":"mention","name":"a","path":"/w/a.rs"}])),
            json!("@/w/a.rs")
        );
    }

    #[test]
    fn sandbox_policies_map_to_dcl_sandbox_modes() {
        let cwd = Path::new("/w");
        for (sent, mode) in [
            (json!("read-only"), Some("read-only")),
            (json!("workspace-write"), None),
            (json!("danger-full-access"), Some("danger-full-access")),
            (json!({"type":"readOnly"}), Some("read-only")),
            (
                json!({"type":"externalSandbox"}),
                Some("danger-full-access"),
            ),
            (json!({"type":"somethingNew"}), None),
        ] {
            assert_eq!(sandbox_mode(&sandbox_policy(&sent, cwd)), mode, "{sent}");
        }
    }

    #[test]
    fn approval_policies_map_to_permission_modes() {
        assert_eq!(
            permission_mode(&json!("never"), &json!({"type":"dangerFullAccess"})),
            "bypass"
        );
        assert_eq!(
            permission_mode(&json!("never"), &json!({"type":"workspaceWrite"})),
            "bypass"
        );
        assert_eq!(
            permission_mode(
                &json!("never"),
                &json!({"type":"readOnly","networkAccess":false})
            ),
            "dont-ask"
        );
        assert_eq!(
            permission_mode(&json!("on-request"), &json!({"type":"workspaceWrite"})),
            "auto"
        );
        assert_eq!(permission_mode(&Value::Null, &Value::Null), "auto");
        assert_eq!(
            permission_mode(&json!("untrusted"), &json!({"type":"workspaceWrite"})),
            "ask"
        );
        assert_eq!(
            permission_mode(&json!({"granular":{}}), &json!({"type":"dangerFullAccess"})),
            "ask"
        );
        assert_eq!(
            sandbox_policy(&json!("danger-full-access"), Path::new("/w")),
            json!({"type":"dangerFullAccess"})
        );
        assert_eq!(
            sandbox_policy(&json!("workspace-write"), Path::new("/w"))["writableRoots"],
            json!(["/w"])
        );
        assert_eq!(dcl_effort("none"), Some("off"));
        assert_eq!(dcl_effort("minimal"), Some("low"));
        assert_eq!(dcl_effort("ultra"), None);
        assert_eq!(codex_effort("off"), "none");
    }

    fn provider(models: Value) -> deepseek_code_core::native_engine::provider_manager::Provider {
        serde_json::from_value(json!({"id":"ds","name":"DS","base_url":"http://127.0.0.1:1","api_key":"","api_format":"openai","enabled":true,"models":models})).unwrap()
    }

    #[test]
    fn models_list_enabled_text_models_and_the_default() {
        let model = |id: &str, vision: bool| json!({"id":id,"name":"","enabled":true,"supports_text":true,"supports_vision":vision,"supports_tools":true,"supports_streaming":true,"supports_web_search":false});
        let providers = vec![provider(json!([model("flash", false), model("vl", true)]))];
        let entries = model_entries(&providers, Some("ds::vl"), None);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            (entries[0]["id"].as_str(), entries[0]["isDefault"].as_bool()),
            (Some("ds::flash"), Some(false))
        );
        assert_eq!(entries[1]["inputModalities"], json!(["text", "image"]));
        assert_eq!(entries[1]["isDefault"], true);
        assert_eq!(entries[0]["defaultReasoningEffort"], "default");
        let alias = model_entries(&providers, Some("sonnet"), Some("high"));
        assert_eq!(
            (alias[0]["id"].as_str(), alias[0]["isDefault"].as_bool()),
            (Some("sonnet"), Some(true))
        );
        assert_eq!(alias[1]["defaultReasoningEffort"], "high");
    }
}
