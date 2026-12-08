use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    auth::is_authenticated,
    state::{AppState, SelectedModel, SessionRecord},
    turn::run_prompt_turn,
};

#[derive(Debug, Deserialize)]
pub struct ClientRequestEnvelope {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    #[serde(rename = "rpcId")]
    pub rpc_id: Option<String>,
    pub method: Option<String>,
    pub payload: Option<ClientPayload>,
}

#[derive(Debug, Deserialize)]
pub struct ClientPayload {
    pub args: Option<Value>,
}

fn ok_response(rpc_id: &str, value: Value) -> Response {
    Json(json!({
        "type": "server-response",
        "rpcId": rpc_id,
        "result": {
            "ok": true,
            "value": value,
        }
    }))
    .into_response()
}

fn err_response(rpc_id: &str, code: &str, message: impl Into<String>) -> Response {
    Json(json!({
        "type": "server-response",
        "rpcId": rpc_id,
        "result": {
            "ok": false,
            "error": {
                "code": code,
                "message": message.into(),
                "details": {},
            }
        }
    }))
    .into_response()
}

/// Handles `POST /api/{*endpoint}` following the `dsh_client` Typert Remote envelope contract.
pub async fn rpc_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(endpoint): Path<String>,
    Json(envelope): Json<ClientRequestEnvelope>,
) -> Response {
    if !is_authenticated(&headers, &state) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let rpc_id = envelope
        .rpc_id
        .unwrap_or_else(|| "invalid-request".to_string());
    if envelope.kind.as_deref() != Some("client-request") {
        return err_response(&rpc_id, "gateway/bad-request", "expected client-request envelope");
    }

    let method = envelope.method.as_deref().unwrap_or(endpoint.as_str());
    let args = envelope
        .payload
        .and_then(|p| p.args)
        .unwrap_or_else(|| json!({}));

    match method {
        "session/list" => handle_session_list(&state, &rpc_id).await,
        "session/create" => handle_session_create(&state, &rpc_id, &args).await,
        "session/rename" => handle_session_rename(&state, &rpc_id, &args).await,
        "session/search" => handle_session_search(&state, &rpc_id, &args).await,
        "session/fork" => handle_session_fork(&state, &rpc_id, &args).await,
        "session/projections" => handle_session_projections(&state, &rpc_id, &args).await,
        "session/prompt" => handle_session_prompt(&state, &rpc_id, &args).await,
        "session/cancel" => handle_session_cancel(&state, &rpc_id, &args).await,
        "session/page" => handle_session_page(&state, &rpc_id, &args).await,
        "session/modelCatalog" => handle_model_catalog(&state, &rpc_id).await,
        "session/selectModel" => handle_select_model(&state, &rpc_id, &args).await,
        "llm/listProviders" | "llm/listConfigurableProviders" => {
            handle_list_providers(&state, &rpc_id).await
        }
        "credentials/describe" => handle_credentials_describe(&state, &rpc_id, &args).await,
        "credentials/set" => handle_credentials_set(&state, &rpc_id, &args).await,
        "credentials/unset" => handle_credentials_unset(&state, &rpc_id, &args).await,
        "settings/describe" => handle_settings_describe(&state, &rpc_id).await,
        "settings/mutate" => handle_settings_mutate(&state, &rpc_id, &args).await,
        "settings/update" => handle_settings_update(&state, &rpc_id, &args).await,
        "workspace/archiveSession" => handle_archive_session(&state, &rpc_id, &args, true).await,
        "workspace/unarchiveSession" => handle_archive_session(&state, &rpc_id, &args, false).await,
        "workspace/pinSession" => handle_pin_session(&state, &rpc_id, &args, true).await,
        "workspace/unpinSession" => handle_pin_session(&state, &rpc_id, &args, false).await,
        "workspace/create" => handle_workspace_create(&state, &rpc_id, &args).await,
        "workspace/rename" => ok_response(&rpc_id, json!({ "ok": true })),
        "workspace/delete" => ok_response(&rpc_id, json!({ "ok": true })),
        "workspace/insertBefore" => ok_response(&rpc_id, json!({ "ok": true })),
        "workspaceFiles/list" => handle_workspace_files_list(&state, &rpc_id, &args).await,
        "workspaceFiles/read" => handle_workspace_files_read(&state, &rpc_id, &args).await,
        "workspaceFiles/readBytes" => {
            handle_workspace_files_read_bytes(&state, &rpc_id, &args).await
        }
        "workspaceFiles/stat" => handle_workspace_files_stat(&state, &rpc_id, &args).await,
        "fileReferences/list" => handle_file_references_list(&state, &rpc_id, &args).await,
        "sessionReferenceResolver/candidates" => {
            handle_session_reference_candidates(&state, &rpc_id, &args).await
        }
        "directoryPicker/list" => handle_directory_picker_list(&state, &rpc_id, &args).await,
        "directoryPicker/createDirectory" => {
            handle_directory_picker_create(&state, &rpc_id, &args).await
        }
        "commands/execute" => handle_commands_execute(&state, &rpc_id, &args).await,
        "skills/list" => handle_skills_list(&state, &rpc_id, &args).await,
        "agentPresets/list" => ok_response(&rpc_id, json!({ "presets": [] })),
        "agentPresets/read" => ok_response(&rpc_id, json!(null)),
        "agentPresets/select" => ok_response(&rpc_id, json!({ "ok": true })),
        "goals/get" => ok_response(&rpc_id, json!(null)),
        "goals/create" | "goals/edit" | "goals/pause" | "goals/resume" | "goals/complete"
        | "goals/clear" => ok_response(&rpc_id, json!({ "ok": true })),
        "schedule/catalog" => ok_response(&rpc_id, json!([])),
        "schedule/history" => ok_response(&rpc_id, json!({ "items": [], "nextBefore": null })),
        "schedule/edit" | "schedule/delete" | "schedule/run" | "schedule/update" => {
            ok_response(&rpc_id, json!({ "ok": true }))
        }
        "terminal/shells" => handle_terminal_shells(&rpc_id),
        "terminal/list" => ok_response(&rpc_id, json!([])),
        "terminal/environment" => ok_response(&rpc_id, json!({ "supported": false })),
        "messageFeedback/list" => ok_response(&rpc_id, json!({ "items": [] })),
        "messageFeedback/put" | "messageFeedback/delete" => {
            ok_response(&rpc_id, json!({ "ok": true }))
        }
        "session/updateQueue" | "userQuestions/answer" | "job/kill" => {
            ok_response(&rpc_id, json!({ "ok": true }))
        }
        "notices" => ok_response(&rpc_id, json!([])),
        "usage-summary" => ok_response(&rpc_id, json!({})),
        "pluginInventory/list" => ok_response(&rpc_id, json!({ "plugins": [] })),
        "pluginManager/listBundles" => ok_response(&rpc_id, json!({ "bundles": [] })),
        "pluginManager/listPlugins" => ok_response(&rpc_id, json!({ "plugins": [] })),
        "pluginManager/registries" => ok_response(&rpc_id, json!({ "registries": [] })),
        "permissionPresets/catalog" => handle_permission_presets(&rpc_id),
        "runtime/capabilities" => handle_runtime_capabilities(&state, &rpc_id),
        "account/getState" => ok_response(&rpc_id, state.account.get_state().await),
        "account/startSignIn" => {
            let locale = args
                .get("client")
                .and_then(|c| c.get("locale"))
                .and_then(Value::as_str)
                .or_else(|| args.get("locale").and_then(Value::as_str))
                .unwrap_or("en-US");
            let callback_origin = args
                .get("callbackOrigin")
                .and_then(Value::as_str)
                .unwrap_or("");
            let login_source = args
                .get("loginSource")
                .and_then(Value::as_str)
                .unwrap_or("web");
            match state
                .account
                .start_sign_in(locale, callback_origin, login_source)
                .await
            {
                Ok(view) => ok_response(&rpc_id, view),
                Err(msg) => err_response(&rpc_id, "gateway/arguments-invalid", msg),
            }
        }
        "account/cancelSignIn" => {
            let attempt_id = args.get("attemptId").and_then(Value::as_str).unwrap_or("");
            ok_response(&rpc_id, state.account.cancel_sign_in(attempt_id).await)
        }
        "account/signOut" => {
            let res = state.account.sign_out().await;
            crate::account::sync_account_provider(&state).await;
            ok_response(&rpc_id, res)
        }
        "account/getProfile" => ok_response(&rpc_id, state.account.get_profile().await),
        "account/getBalance" => ok_response(&rpc_id, state.account.get_balance().await),
        "account/hasRunningAccountTasks" => ok_response(&rpc_id, json!(false)),
        "session/initializeDefaultModel" => ok_response(&rpc_id, json!(null)),
        "$events/result" => ok_response(&rpc_id, json!(null)),
        other => err_response(
            &rpc_id,
            "gateway/not-found",
            format!("endpoint `{other}` is not implemented by ds-go"),
        ),
    }
}

async fn handle_session_list(state: &AppState, rpc_id: &str) -> Response {
    let sessions = state.sessions.lock().await;
    let mut items = Vec::with_capacity(sessions.len());
    for sess_arc in sessions.values() {
        let sess = sess_arc.lock().await;
        items.push((sess.updated_at_ms, sess.summary_json()));
    }
    items.sort_by(|a, b| b.0.cmp(&a.0));
    let sorted: Vec<Value> = items.into_iter().map(|(_, v)| v).collect();
    ok_response(rpc_id, json!({ "items": sorted }))
}

async fn handle_session_create(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let req = args.get("request").unwrap_or(args);
    let requested_cwd = req
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cwd = match requested_cwd {
        Some(raw) => {
            let p = std::path::Path::new(raw);
            if p.is_dir() && std::fs::read_dir(p).is_ok() {
                raw.to_string()
            } else {
                let _ = std::fs::create_dir_all(&state.default_cwd);
                tracing::warn!(
                    requested_cwd = raw,
                    fallback_cwd = %state.default_cwd.display(),
                    "requested session cwd is unavailable; falling back to default workspace"
                );
                state.default_cwd.to_string_lossy().into_owned()
            }
        }
        None => {
            let _ = std::fs::create_dir_all(&state.default_cwd);
            state.default_cwd.to_string_lossy().into_owned()
        }
    };
    let requested_id = req.get("sessionId").and_then(Value::as_str).map(String::from);
    let agent_preset = req.get("agentPreset").and_then(Value::as_str).map(String::from);

    let session_id = requested_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    if agent_preset
        .as_deref()
        .is_some_and(|p| p.to_ascii_lowercase().contains("companion"))
    {
        state.companion.ensure_companion_session(&session_id).await;
    }
    let default_model = state.default_model.lock().await.clone();

    // Persist the session in deepseek-code-core's SQLite Stores so NativeEngine can run turns on it.
    let session_store = deepseek_code_core::runtime::SessionStore::new(state.stores.clone());
    let (init_provider, init_model) = default_model
        .as_ref()
        .map(|m| (m.provider.as_str(), m.model.as_str()))
        .unwrap_or(("opencode-go", "deepseek-v4.1-flash"));
    if state.stores.open_session(&session_id).is_err() {
        if let Err(err) = session_store.create_with_id(
            std::path::Path::new(&cwd),
            init_model,
            init_provider,
            &session_id,
        ) {
            return err_response(
                rpc_id,
                "gateway/internal",
                format!("failed to create session in store: {err}"),
            );
        }
    }

    let summary = {
        let mut sessions = state.sessions.lock().await;
        let entry = sessions.entry(session_id.clone()).or_insert_with(|| {
            Arc::new(Mutex::new(SessionRecord::new(
                session_id.clone(),
                cwd,
                default_model,
            )))
        });
        let summary = entry.lock().await.summary_json();
        summary
    };

    state.emit_host_event(json!({
        "type": "emit",
        "event": "api-session/added",
        "data": summary,
    }));

    ok_response(
        rpc_id,
        json!({
            "sessionId": session_id,
            "agentPreset": agent_preset,
        }),
    )
}

async fn handle_session_rename(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let req = args.get("request").unwrap_or(args);
    let Some(session_id) = req.get("sessionId").and_then(Value::as_str) else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing sessionId");
    };
    let title = req
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let sess_arc = state.sessions.lock().await.get(session_id).cloned();
    let Some(sess_arc) = sess_arc else {
        return err_response(rpc_id, "session/not-found", "session not found");
    };

    let mut sess = sess_arc.lock().await;
    sess.title = Some(title.clone());
    sess.append_event(
        "session/title",
        json!({
            "title": title,
            "source": { "kind": "user" },
        }),
    );

    ok_response(rpc_id, json!({ "title": title }))
}

async fn handle_session_projections(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let req = args.get("request").unwrap_or(args);
    let Some(session_id) = req.get("sessionId").and_then(Value::as_str) else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing sessionId");
    };
    let sess_arc = state.sessions.lock().await.get(session_id).cloned();
    let Some(sess_arc) = sess_arc else {
        return ok_response(rpc_id, Value::Null);
    };
    let proj = sess_arc.lock().await.projections_json();
    ok_response(rpc_id, proj)
}

async fn handle_session_prompt(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let req = args.get("request").unwrap_or(args);
    let Some(session_id) = req.get("sessionId").and_then(Value::as_str) else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing sessionId");
    };
    let request_id = req
        .get("requestId")
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let mut text_parts = Vec::new();
    if let Some(content) = req.get("content").and_then(Value::as_array) {
        for block in content {
            if block.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text_parts.push(t);
                }
            }
        }
    }
    let user_text = text_parts.join("\n");
    if user_text.trim().is_empty() {
        return err_response(rpc_id, "gateway/bad-request", "prompt content is empty");
    }

    let sess_arc = state.sessions.lock().await.get(session_id).cloned();
    let Some(sess_arc) = sess_arc else {
        return err_response(rpc_id, "session/not-found", "session not found");
    };

    let state_clone = state.clone();
    let req_id_clone = request_id.clone();
    tokio::spawn(async move {
        run_prompt_turn(state_clone, sess_arc, req_id_clone, user_text).await;
    });

    ok_response(rpc_id, json!({ "requestId": request_id, "accepted": true }))
}

async fn handle_session_cancel(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let req = args.get("request").unwrap_or(args);
    let Some(session_id) = req.get("sessionId").and_then(Value::as_str) else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing sessionId");
    };
    let _ = state.engine.cancel_turn(session_id).await;
    ok_response(rpc_id, json!({ "accepted": true }))
}

async fn handle_session_page(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let req = args.get("request").unwrap_or(args);
    let session_id = req
        .get("address")
        .and_then(|a| a.get("sessionId"))
        .and_then(Value::as_str)
        .or_else(|| req.get("sessionId").and_then(Value::as_str));
    let Some(session_id) = session_id else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing sessionId");
    };
    let sess_arc = state.sessions.lock().await.get(session_id).cloned();
    let Some(sess_arc) = sess_arc else {
        return err_response(rpc_id, "session/not-found", "session not found");
    };

    let before_seq = req.get("beforeSeq").and_then(Value::as_i64);
    let through_seq = req.get("throughSeq").and_then(Value::as_i64);
    let sess = sess_arc.lock().await;

    let records: Vec<Value> = sess
        .events
        .iter()
        .filter(|ev| {
            let seq = ev.get("seq").and_then(Value::as_i64).unwrap_or(-1);
            if let Some(before) = before_seq {
                seq < before
            } else if let Some(through) = through_seq {
                seq <= through
            } else {
                true
            }
        })
        .map(|ev| json!({ "event": ev }))
        .collect();

    ok_response(rpc_id, json!({ "records": records, "hasMore": false }))
}

async fn handle_model_catalog(state: &AppState, rpc_id: &str) -> Response {
    let pm = state.provider_manager.lock().await;
    let providers = pm.list_providers();

    let mut groups = Vec::new();
    let mut routable = Vec::new();
    for p in providers.iter() {
        if !p.enabled || p.api_key.trim().is_empty() {
            continue;
        }
        let models: Vec<Value> = p
            .models
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "name": m.name,
                })
            })
            .collect();
        if !models.is_empty() {
            routable.push(p.id.clone());
        }
        groups.push(json!({
            "id": p.id,
            "name": p.name,
            "models": models,
        }));
    }
    drop(pm);

    let default_val = state.default_model.lock().await.as_ref().map(|sel| {
        json!({
            "provider": sel.provider,
            "model": sel.model,
        })
    });

    ok_response(
        rpc_id,
        json!({
            "default": default_val,
            "routableProviders": routable,
            "groups": groups,
            "failures": [],
        }),
    )
}

async fn handle_select_model(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let req = args.get("request").unwrap_or(args);
    let Some(session_id) = req.get("sessionId").and_then(Value::as_str) else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing sessionId");
    };
    let Some(provider) = req.get("provider").and_then(Value::as_str) else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing provider");
    };
    let Some(model) = req.get("model").and_then(Value::as_str) else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing model");
    };
    let reasoning_effort = req
        .get("reasoningEffort")
        .and_then(Value::as_str)
        .map(String::from);

    let sess_arc = state.sessions.lock().await.get(session_id).cloned();
    let Some(sess_arc) = sess_arc else {
        return err_response(rpc_id, "session/not-found", "session not found");
    };

    let sel = SelectedModel {
        provider: provider.to_string(),
        model: model.to_string(),
        reasoning_effort: reasoning_effort.clone(),
    };
    let mut sel_json = json!({
        "provider": provider,
        "model": model,
    });
    if let Some(eff) = &reasoning_effort {
        sel_json["reasoningEffort"] = json!(eff);
    }

    {
        let mut sess = sess_arc.lock().await;
        sess.selected_model = Some(sel);
        sess.append_event("model/selection", sel_json.clone());
    }

    ok_response(
        rpc_id,
        json!({
            "selected": sel_json,
            "defaultSave": { "status": "skipped" },
        }),
    )
}

async fn handle_list_providers(state: &AppState, rpc_id: &str) -> Response {
    let pm = state.provider_manager.lock().await;
    let list: Vec<Value> = pm
        .list_providers()
        .iter()
        .filter(|p| p.enabled)
        .map(|p| json!({ "id": p.id, "name": p.name }))
        .collect();
    ok_response(rpc_id, Value::Array(list))
}

fn derive_provider_key_ref(route: &str) -> String {
    let stem: String = route
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
        .collect();
    format!("{stem}_API_KEY")
}

async fn handle_credentials_describe(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let refs = args
        .get("refs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let pm = state.provider_manager.lock().await;
    let providers = pm.list_providers();
    let mut out = serde_json::Map::new();
    for r in refs {
        if let Some(ref_name) = r.as_str() {
            let configured = providers.iter().any(|p| {
                !p.api_key.trim().is_empty()
                    && (derive_provider_key_ref(&p.id).eq_ignore_ascii_case(ref_name)
                        || ref_name.to_lowercase().contains(&p.id.to_lowercase().replace('-', "_")))
            });
            out.insert(
                ref_name.to_string(),
                json!({
                    "configured": configured,
                    "source": if configured { "config" } else { "none" },
                    "writable": true,
                }),
            );
        }
    }
    ok_response(rpc_id, Value::Object(out))
}

async fn handle_credentials_set(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let ref_name = args
        .get("ref")
        .and_then(Value::as_str)
        .or_else(|| args.get("name").and_then(Value::as_str))
        .unwrap_or("");
    let value = args.get("value").and_then(Value::as_str).unwrap_or("");
    if ref_name.is_empty() {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing credential ref");
    }
    let mut pm = state.provider_manager.lock().await;
    let target_id = pm
        .list_providers()
        .iter()
        .find(|p| {
            p.id != crate::account::DEEPSEEK_ACCOUNT_PROVIDER_ID
                && (derive_provider_key_ref(&p.id).eq_ignore_ascii_case(ref_name)
                    || ref_name.to_lowercase().contains(&p.id.to_lowercase().replace('-', "_")))
        })
        .map(|p| p.id.clone());
    if let Some(pid) = target_id {
        if let Some(mut prov) = pm.list_providers().iter().find(|p| p.id == pid).cloned() {
            prov.api_key = value.to_string();
            pm.update_provider(&pid, prov);
        }
    }
    ok_response(
        rpc_id,
        json!({
            "configured": !value.trim().is_empty(),
            "source": if value.trim().is_empty() { "none" } else { "config" },
            "writable": true,
        }),
    )
}

async fn build_pi_ai_section(state: &AppState) -> Value {
    let pm = state.provider_manager.lock().await;
    let mut providers_map = serde_json::Map::new();
    for p in pm.list_providers().iter() {
        if p.id == crate::account::DEEPSEEK_ACCOUNT_PROVIDER_ID || !p.enabled {
            continue;
        }
        let api_wire = match p.api_format {
            deepseek_code_core::native_engine::provider_manager::ApiFormat::Anthropic => {
                "anthropic-messages"
            }
            deepseek_code_core::native_engine::provider_manager::ApiFormat::OpenAI => {
                "openai-completions"
            }
        };
        let models: Vec<Value> = p
            .models
            .iter()
            .map(|m| {
                let mut obj = serde_json::Map::new();
                obj.insert("id".into(), json!(m.id));
                if !m.name.is_empty() {
                    obj.insert("name".into(), json!(m.name));
                }
                if let Some(cw) = m.context_window {
                    obj.insert("contextWindow".into(), json!(cw));
                }
                if let Some(mt) = m.max_tokens {
                    obj.insert("maxTokens".into(), json!(mt));
                }
                if m.supports_vision == Some(true) {
                    obj.insert("input".into(), json!(["text", "image"]));
                }
                Value::Object(obj)
            })
            .collect();
        providers_map.insert(
            p.id.clone(),
            json!({
                "displayName": p.name,
                "api": api_wire,
                "baseURL": p.base_url,
                "apiKeyEnv": derive_provider_key_ref(&p.id),
                "models": models,
            }),
        );
    }
    json!({
        "ns": "llm-pi-ai",
        "revision": 1,
        "value": {
            "providers": Value::Object(providers_map),
        }
    })
}

async fn handle_settings_describe(state: &AppState, rpc_id: &str) -> Response {
    let pi_ai = build_pi_ai_section(state).await;
    let default_model = state.default_model.lock().await.clone();
    let default_val = default_model.map(|sel| {
        json!({
            "provider": sel.provider,
            "model": sel.model,
        })
    });
    ok_response(
        rpc_id,
        json!({
            "writable": true,
            "namespaces": [
                pi_ai,
                {
                    "ns": "model-selection",
                    "revision": 1,
                    "value": {
                        "default": default_val,
                    }
                },
                {
                    "ns": "permission",
                    "revision": 1,
                    "value": {
                        "defaultPreset": "auto",
                    }
                }
            ]
        }),
    )
}

async fn handle_settings_mutate(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let ns = args.get("ns").and_then(Value::as_str).unwrap_or("");
    let ops = args
        .get("ops")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if ns == "llm-pi-ai" {
        use deepseek_code_core::native_engine::provider_manager::{
            ApiFormat, ModelConfig, Provider,
        };
        let mut pm = state.provider_manager.lock().await;
        for op in ops {
            let kind = op.get("op").and_then(Value::as_str).unwrap_or("");
            let path: Vec<&str> = op
                .get("path")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if path.len() >= 2 && path[0] == "providers" {
                let route = path[1];
                if kind == "unset" && path.len() == 2 {
                    pm.delete_provider(route);
                } else if kind == "set" && path.len() == 2 {
                    if let Some(val) = op.get("value").and_then(Value::as_object) {
                        let existing = pm.list_providers().iter().find(|p| p.id == route).cloned();
                        let display_name = val
                            .get("displayName")
                            .and_then(Value::as_str)
                            .unwrap_or(route)
                            .to_string();
                        let base_url = val
                            .get("baseURL")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let api_format = match val.get("api").and_then(Value::as_str) {
                            Some("anthropic-messages") => ApiFormat::Anthropic,
                            _ => ApiFormat::OpenAI,
                        };
                        let models: Vec<ModelConfig> = val
                            .get("models")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|m| {
                                        let id = m.get("id").and_then(Value::as_str)?.to_string();
                                        let name = m
                                            .get("name")
                                            .and_then(Value::as_str)
                                            .unwrap_or(&id)
                                            .to_string();
                                        let cw = m
                                            .get("contextWindow")
                                            .and_then(Value::as_u64)
                                            .map(|n| n as u32);
                                        let mt = m
                                            .get("maxTokens")
                                            .and_then(Value::as_u64)
                                            .map(|n| n as u32);
                                        let vision = m
                                            .get("input")
                                            .and_then(Value::as_array)
                                            .map(|a| a.iter().any(|v| v.as_str() == Some("image")));
                                        Some(ModelConfig {
                                            id,
                                            name,
                                            enabled: true,
                                            max_tokens: mt,
                                            supports_vision: vision,
                                            image_mode: None,
                                            supports_web_search: false,
                                            context_window: cw,
                                            supports_text: true,
                                            api: None,
                                            effort: None,
                                            fast: false,
                                            reasoning_replay: None,
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let prov = Provider {
                            lease: None,
                            id: route.to_string(),
                            name: display_name,
                            base_url,
                            api_key: existing.map(|p| p.api_key).unwrap_or_default(),
                            api_format,
                            builtin_id: None,
                            models,
                            enabled: true,
                            web_search_strategy: None,
                        };
                        pm.update_provider(route, prov);
                    }
                }
            }
        }
        drop(pm);
        let section = build_pi_ai_section(state).await;
        return ok_response(rpc_id, section);
    }

    ok_response(
        rpc_id,
        json!({
            "ns": ns,
            "revision": 1,
            "value": {},
        }),
    )
}

async fn handle_settings_update(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let ns = args.get("ns").and_then(Value::as_str).unwrap_or("");
    if ns == "model-selection" {
        if let Some(def) = args.get("patch").and_then(|p| p.get("default")) {
            let provider = def.get("provider").and_then(Value::as_str);
            let model = def.get("model").and_then(Value::as_str);
            if let (Some(p), Some(m)) = (provider, model) {
                *state.default_model.lock().await = Some(SelectedModel {
                    provider: p.to_string(),
                    model: m.to_string(),
                    reasoning_effort: def
                        .get("reasoningEffort")
                        .and_then(Value::as_str)
                        .map(String::from),
                });
            }
        }
    }
    ok_response(
        rpc_id,
        json!({
            "ns": ns,
            "revision": 1,
            "value": args.get("patch").cloned().unwrap_or_else(|| json!({})),
        }),
    )
}

async fn handle_archive_session(
    state: &AppState,
    rpc_id: &str,
    args: &Value,
    archive: bool,
) -> Response {
    let req = args.get("request").unwrap_or(args);
    let Some(session_id) = req.get("sessionId").and_then(Value::as_str) else {
        return err_response(rpc_id, "gateway/arguments-invalid", "missing sessionId");
    };
    let mut archived = state.archived_sessions.lock().await;
    if archive {
        archived.insert(session_id.to_string());
    } else {
        archived.remove(session_id);
    }
    let ids: Vec<String> = archived.iter().cloned().collect();
    ok_response(rpc_id, json!({ "archivedSessionIds": ids }))
}

async fn handle_pin_session(state: &AppState, rpc_id: &str, args: &Value, pin: bool) -> Response {
    let session_id = args
        .get("request")
        .and_then(|r| r.get("sessionId"))
        .and_then(Value::as_str)
        .or_else(|| args.get("sessionId").and_then(Value::as_str))
        .unwrap_or("");
    if session_id.is_empty() {
        return err_response(rpc_id, "gateway/arguments-invalid", "sessionId is required");
    }
    let mut pinned = state.pinned_sessions.lock().await;
    if pin {
        if !pinned.iter().any(|s| s == session_id) {
            pinned.push(session_id.to_string());
        }
    } else {
        pinned.retain(|s| s != session_id);
    }
    ok_response(rpc_id, json!({ "pinnedSessionIds": pinned.clone() }))
}

async fn handle_session_search(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let query = args
        .get("request")
        .and_then(|r| r.get("query"))
        .and_then(Value::as_str)
        .or_else(|| args.get("query").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if query.is_empty() {
        return ok_response(rpc_id, json!({ "items": [], "hasMore": false }));
    }
    let sessions = state.sessions.lock().await;
    let mut items = Vec::new();
    for (id, rec_arc) in sessions.iter() {
        let rec = rec_arc.lock().await;
        if let Some(title) = &rec.title {
            if title.to_lowercase().contains(&query) {
                items.push(json!({ "sessionId": id, "snippet": title }));
                continue;
            }
        }
        for ev in &rec.events {
            let s = ev.to_string();
            if s.to_lowercase().contains(&query) {
                let snippet: String = s.chars().take(120).collect();
                items.push(json!({ "sessionId": id, "snippet": snippet }));
                break;
            }
        }
    }
    ok_response(rpc_id, json!({ "items": items, "hasMore": false }))
}

async fn handle_session_fork(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let src_id = args
        .get("request")
        .and_then(|r| r.get("sessionId"))
        .and_then(Value::as_str)
        .or_else(|| args.get("sessionId").and_then(Value::as_str))
        .unwrap_or("");
    let at_seq = args
        .get("request")
        .and_then(|r| r.get("atSeq"))
        .and_then(Value::as_u64);
    let src_arc = { state.sessions.lock().await.get(src_id).cloned() };
    let Some(src_arc) = src_arc else {
        return err_response(rpc_id, "session/not-found", "source session not found");
    };
    let (cwd, model, title, events, core_messages) = {
        let src = src_arc.lock().await;
        let cloned_events: Vec<Value> = src
            .events
            .iter()
            .filter(|ev| match at_seq {
                Some(limit) => ev.get("seq").and_then(Value::as_u64).unwrap_or(0) <= limit,
                None => true,
            })
            .cloned()
            .collect();
        (
            src.cwd.clone(),
            src.selected_model.clone(),
            src.title.clone().map(|t| format!("{t} (fork)")),
            cloned_events,
            src.core_messages.clone(),
        )
    };
    let new_id = Uuid::new_v4().to_string();
    let mut rec = SessionRecord::new(new_id.clone(), cwd, model);
    rec.title = title;
    rec.events = events;
    rec.core_messages = core_messages;
    let summary = rec.summary_json();
    state
        .sessions
        .lock()
        .await
        .insert(new_id.clone(), Arc::new(Mutex::new(rec)));
    state.emit_host_event(json!({
        "type": "session/created",
        "session": summary,
    }));
    ok_response(rpc_id, json!({ "sessionId": new_id }))
}

async fn resolve_session_root(state: &AppState, session_id: &str) -> std::path::PathBuf {
    if let Some(arc) = state.sessions.lock().await.get(session_id).cloned() {
        let rec = arc.lock().await;
        return std::path::PathBuf::from(&rec.cwd);
    }
    state.default_cwd.clone()
}

async fn handle_workspace_files_list(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let session_id = args
        .get("workspaceFileScopeId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let rel = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let root = resolve_session_root(state, session_id).await;
    let target = if rel == "." || rel.is_empty() {
        root.clone()
    } else if std::path::Path::new(rel).is_absolute() {
        std::path::PathBuf::from(rel)
    } else {
        root.join(rel)
    };
    let Ok(rd) = std::fs::read_dir(&target) else {
        return err_response(rpc_id, "workspace-file/not-found", "directory not readable");
    };
    let mut entries = Vec::new();
    for entry in rd.flatten().take(2000) {
        let name = entry.file_name().to_string_lossy().to_string();
        let meta = entry.metadata().ok();
        let (etype, size) = match meta {
            Some(m) if m.is_dir() => ("directory", None),
            Some(m) if m.is_file() => ("file", Some(m.len())),
            _ => ("other", None),
        };
        entries.push(json!({ "name": name, "type": etype, "size": size }));
    }
    entries.sort_by(|a, b| {
        let ad = a["type"].as_str() != Some("directory");
        let bd = b["type"].as_str() != Some("directory");
        ad.cmp(&bd).then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    let rel_out = if rel == "." { "" } else { rel };
    ok_response(
        rpc_id,
        json!({ "path": rel_out, "entries": entries, "truncated": false }),
    )
}

async fn handle_workspace_files_read(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let session_id = args
        .get("workspaceFileScopeId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let rel = args.get("path").and_then(Value::as_str).unwrap_or("");
    let offset = args
        .get("range")
        .and_then(|r| r.get("offset"))
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let limit = args
        .get("range")
        .and_then(|r| r.get("limit"))
        .and_then(Value::as_u64)
        .unwrap_or(500)
        .clamp(1, 5000) as usize;
    let root = resolve_session_root(state, session_id).await;
    let target = if std::path::Path::new(rel).is_absolute() {
        std::path::PathBuf::from(rel)
    } else {
        root.join(rel)
    };
    let Ok(bytes) = std::fs::read(&target) else {
        return err_response(rpc_id, "workspace-file/not-found", "file not readable");
    };
    let Ok(content) = String::from_utf8(bytes.clone()) else {
        return err_response(rpc_id, "workspace-file/not-text", "file is binary");
    };
    let all_lines: Vec<&str> = content.lines().collect();
    let start = (offset - 1).min(all_lines.len());
    let end = (start + limit).min(all_lines.len());
    let slice = &all_lines[start..end];
    ok_response(
        rpc_id,
        json!({
            "text": slice.join("\n"),
            "lines": slice.len(),
            "eof": end >= all_lines.len(),
            "offset": offset,
            "absolutePath": target.to_string_lossy(),
            "version": format!("len:{}", bytes.len()),
            "bytes": bytes.len(),
        }),
    )
}

async fn handle_directory_picker_list(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let target = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| state.home_dir.clone());
    let Ok(rd) = std::fs::read_dir(&target) else {
        return err_response(
            rpc_id,
            "directory-picker/unreadable",
            "directory is not readable",
        );
    };
    let mut entries = Vec::new();
    for entry in rd.flatten().take(1000) {
        if entry.metadata().map(|m| m.is_dir()).unwrap_or(false) {
            entries.push(json!({
                "name": entry.file_name().to_string_lossy(),
                "path": entry.path().to_string_lossy(),
            }));
        }
    }
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let mut crumbs = Vec::new();
    let mut acc = std::path::PathBuf::new();
    for comp in target.components() {
        acc.push(comp);
        let name = comp.as_os_str().to_string_lossy().to_string();
        crumbs.push(json!({
            "name": if name.is_empty() { "/" } else { &name },
            "path": acc.to_string_lossy(),
        }));
    }
    ok_response(
        rpc_id,
        json!({
            "path": target.to_string_lossy(),
            "home": state.home_dir.to_string_lossy(),
            "crumbs": crumbs,
            "entries": entries,
            "truncated": false,
        }),
    )
}

async fn handle_directory_picker_create(_state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let parent = args.get("path").and_then(Value::as_str).unwrap_or("");
    let name = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
    if parent.is_empty() || name.is_empty() || name.contains('/') || name == ".." {
        return err_response(rpc_id, "directory-picker/create-failed", "invalid folder name");
    }
    let child = std::path::PathBuf::from(parent).join(name);
    if child.exists() {
        return err_response(rpc_id, "directory-picker/exists", "directory already exists");
    }
    if let Err(e) = std::fs::create_dir(&child) {
        return err_response(rpc_id, "directory-picker/create-failed", e.to_string());
    }
    ok_response(rpc_id, json!(child.to_string_lossy()))
}

async fn handle_skills_list(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let session_id = args
        .get("request")
        .and_then(|r| r.get("sessionId"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let cwd = resolve_session_root(state, session_id).await;
    let candidate_dirs = [
        state.home_dir.join(".deepseek-code/skills"),
        state.home_dir.join(".agents/skills"),
        cwd.join(".agents/skills"),
    ];
    let mut skills = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in candidate_dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let skill_md = entry.path().join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if !seen.insert(name.clone()) {
                continue;
            }
            let desc = std::fs::read_to_string(&skill_md)
                .ok()
                .and_then(|text| {
                    text.lines()
                        .find(|l| l.trim_start().starts_with("description:"))
                        .map(|l| {
                            l.split_once(':')
                                .map(|(_, v)| v.trim().trim_matches('"').to_string())
                                .unwrap_or_default()
                        })
                })
                .unwrap_or_default();
            skills.push(json!({
                "name": name,
                "description": desc,
                "path": skill_md.to_string_lossy(),
                "modelInvocable": true,
            }));
        }
    }
    ok_response(rpc_id, json!({ "skills": skills }))
}

fn handle_runtime_capabilities(state: &AppState, rpc_id: &str) -> Response {
    ok_response(
        rpc_id,
        json!({
            "engine": "deepseek-code",
            "builtinShell": "brush-core",
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "prootExtension": state.proot.status_json(),
        }),
    )
}

fn handle_permission_presets(rpc_id: &str) -> Response {
    let options = json!([
        { "value": "auto", "name": "Auto", "description": "Automatically review and allow safe operations" },
        { "value": "read-only", "name": "Read Only", "description": "Inspect files only (maps to deepseek-code PlanMode)" },
        { "value": "workspace-write", "name": "Workspace Write", "description": "Allow edits inside workspace (maps to deepseek-code AcceptEdits)" },
        { "value": "danger-full-access", "name": "Full Access", "description": "Bypass permission prompts (maps to deepseek-code BypassPermissions)" },
    ]);
    let default_options = json!([
        { "value": "read-only", "name": "Read Only", "description": "Inspect files only" },
        { "value": "workspace-write", "name": "Workspace Write", "description": "Allow edits inside workspace" },
        { "value": "danger-full-access", "name": "Full Access", "description": "Bypass permission prompts" },
    ]);
    ok_response(
        rpc_id,
        json!({
            "defaultPreset": "auto",
            "options": options,
            "defaultOptions": default_options,
        }),
    )
}

async fn handle_credentials_unset(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let ref_name = args.get("ref").and_then(Value::as_str).unwrap_or("");
    let mut pm = state.provider_manager.lock().await;
    let target = pm
        .list_providers()
        .into_iter()
        .find(|p| p.id == ref_name || format!("{}_API_KEY", p.id.to_uppercase()) == ref_name)
        .cloned();
    if let Some(mut provider) = target {
        let pid = provider.id.clone();
        provider.api_key = String::new();
        pm.update_provider(&pid, provider);
    }
    ok_response(rpc_id, json!({ "ok": true }))
}

async fn handle_workspace_create(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let path = args
        .get("path")
        .or_else(|| args.get("request").and_then(|r| r.get("path")))
        .and_then(Value::as_str)
        .unwrap_or("");
    let title = args
        .get("title")
        .or_else(|| args.get("request").and_then(|r| r.get("title")))
        .and_then(Value::as_str)
        .unwrap_or("Workspace");
    let resolved = if path.is_empty() {
        state.default_cwd.to_string_lossy().to_string()
    } else {
        path.to_string()
    };
    ok_response(
        rpc_id,
        json!({
            "id": Uuid::new_v4().to_string(),
            "title": title,
            "path": resolved,
        }),
    )
}

async fn handle_workspace_files_read_bytes(
    state: &AppState,
    rpc_id: &str,
    args: &Value,
) -> Response {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let session_id = args
        .get("workspaceFileScopeId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let rel = args.get("path").and_then(Value::as_str).unwrap_or("");
    let offset = args
        .get("options")
        .and_then(|o| o.get("range"))
        .and_then(|r| r.get("offset"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let length = args
        .get("options")
        .and_then(|o| o.get("range"))
        .and_then(|r| r.get("length"))
        .and_then(Value::as_u64)
        .unwrap_or(2 * 1024 * 1024)
        .min(2 * 1024 * 1024) as usize;
    let root = resolve_session_root(state, session_id).await;
    let target = if std::path::Path::new(rel).is_absolute() {
        std::path::PathBuf::from(rel)
    } else {
        root.join(rel)
    };
    let Ok(bytes) = std::fs::read(&target) else {
        return err_response(rpc_id, "workspace-file/not-found", "file not readable");
    };
    let start = offset.min(bytes.len());
    let end = (start + length).min(bytes.len());
    ok_response(
        rpc_id,
        json!({
            "data": STANDARD.encode(&bytes[start..end]),
            "eof": end >= bytes.len(),
            "offset": start,
            "absolutePath": target.to_string_lossy(),
            "version": format!("len:{}", bytes.len()),
            "bytes": bytes.len(),
        }),
    )
}

async fn handle_workspace_files_stat(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let session_id = args
        .get("workspaceFileScopeId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let rel = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let root = resolve_session_root(state, session_id).await;
    let target = if rel == "." || rel.is_empty() {
        root
    } else if std::path::Path::new(rel).is_absolute() {
        std::path::PathBuf::from(rel)
    } else {
        root.join(rel)
    };
    let Ok(meta) = std::fs::metadata(&target) else {
        return err_response(rpc_id, "workspace-file/not-found", "path not found");
    };
    ok_response(
        rpc_id,
        json!({
            "type": if meta.is_dir() { "directory" } else if meta.is_file() { "file" } else { "other" },
            "size": meta.len(),
            "absolutePath": target.to_string_lossy(),
        }),
    )
}

async fn handle_file_references_list(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let session_id = args.get("agentId").and_then(Value::as_str).unwrap_or("");
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let root = resolve_session_root(state, session_id).await;
    let mut results = Vec::new();
    let mut stack = vec![(root.clone(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 4 || results.len() >= 50 {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            let path = entry.path();
            let is_dir = entry.metadata().map(|m| m.is_dir()).unwrap_or(false);
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .to_string();
            if query.is_empty() || rel.to_lowercase().contains(&query) {
                results.push(json!({
                    "path": rel,
                    "type": if is_dir { "directory" } else { "file" },
                }));
                if results.len() >= 50 {
                    break;
                }
            }
            if is_dir && depth < 4 {
                stack.push((path, depth + 1));
            }
        }
    }
    ok_response(rpc_id, Value::Array(results))
}

async fn handle_session_reference_candidates(
    state: &AppState,
    rpc_id: &str,
    args: &Value,
) -> Response {
    let current_id = args.get("agentId").and_then(Value::as_str).unwrap_or("");
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let sessions = state.sessions.lock().await;
    let mut out = Vec::new();
    for (id, arc) in sessions.iter() {
        if id == current_id {
            continue;
        }
        let rec = arc.lock().await;
        let title = rec.title.clone().unwrap_or_default();
        if query.is_empty()
            || id.to_lowercase().contains(&query)
            || title.to_lowercase().contains(&query)
            || rec.cwd.to_lowercase().contains(&query)
        {
            out.push(json!({
                "sessionId": id,
                "title": rec.title,
                "cwd": rec.cwd,
            }));
        }
    }
    ok_response(rpc_id, Value::Array(out))
}

async fn handle_commands_execute(state: &AppState, rpc_id: &str, args: &Value) -> Response {
    let session_id = args.get("agentId").and_then(Value::as_str).unwrap_or("");
    let line = args.get("line").and_then(Value::as_str).unwrap_or("").trim();
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    let text = match cmd {
        "/clear" => {
            if let Some(arc) = state.sessions.lock().await.get(session_id).cloned() {
                let mut rec = arc.lock().await;
                rec.core_messages.clear();
            }
            "Cleared conversation context.".to_string()
        }
        "/permissions" => {
            if let Some(mode_str) = rest.first() {
                match deepseek_code_core::permissions::PermissionMode::parse(mode_str) {
                    Ok(mode) => {
                        state.engine.permission_manager().set_mode(mode);
                        format!("Permission mode set to `{}`.", mode.as_str())
                    }
                    Err(e) => format!("Invalid permission mode: {e}"),
                }
            } else {
                let cur = state.engine.permission_manager().get_mode();
                format!("Current permission mode: `{}`.", cur.as_str())
            }
        }
        "/status" => {
            let cur = state.engine.permission_manager().get_mode();
            format!(
                "DS Go (deepseek-code 3.1.0) · permission={} · cwd={}",
                cur.as_str(),
                state.default_cwd.display()
            )
        }
        other => format!("Executed command `{other}`."),
    };
    ok_response(
        rpc_id,
        json!({
            "commandId": cmd.trim_start_matches('/'),
            "result": {
                "kind": "success",
                "text": text,
            }
        }),
    )
}

fn handle_terminal_shells(rpc_id: &str) -> Response {
    let mut shells = Vec::new();
    for path in ["/bin/zsh", "/bin/bash", "/bin/sh", "/system/bin/sh"] {
        if std::path::Path::new(path).exists() {
            let name = std::path::Path::new(path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("sh");
            shells.push(json!({ "path": path, "name": name }));
        }
    }
    ok_response(rpc_id, Value::Array(shells))
}
