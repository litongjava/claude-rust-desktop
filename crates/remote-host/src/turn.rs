use std::sync::Arc;

use chrono::Utc;
use deepseek_code_core::native_engine::{
    engine_core::ChatRequest, tool_loop::EngineEvent,
};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::state::{AppState, FollowPush, SelectedModel, SessionRecord};

/// Runs one chat turn through `deepseek_code_core::NativeEngine` and streams
/// `dsh_client`-compatible durable events and `assistant-stream` frames.
pub async fn run_prompt_turn(
    state: AppState,
    session_arc: Arc<Mutex<SessionRecord>>,
    request_id: String,
    user_text: String,
) {
    let (session_id, cwd, turn_num, selection, history_messages, started_after_seq, follow_tx) = {
        let mut sess = session_arc.lock().await;
        sess.running = true;
        sess.turn_counter += 1;
        let turn_num = sess.turn_counter;

        // 1. Durable turn/start
        sess.append_event("turn/start", json!({ "turn": turn_num }));

        // 2. Durable user/message
        let user_msg_id = format!("msg-{}", Uuid::new_v4());
        sess.append_event(
            "user/message",
            json!({
                "id": user_msg_id,
                "role": "user",
                "content": [{ "type": "text", "text": user_text }],
                "source": { "kind": "user", "rpcId": request_id },
            }),
        );

        // Set default title from first user prompt if unset
        if sess.title.is_none() {
            let trimmed = user_text.trim();
            if !trimmed.is_empty() {
                let title: String = trimmed.chars().take(48).collect();
                sess.title = Some(title.clone());
                sess.append_event(
                    "session/title",
                    json!({
                        "title": title,
                        "source": { "kind": "auto" },
                    }),
                );
            }
        }

        // 3. Durable step/start
        let (step_seq, _) = sess.append_event("step/start", json!({ "turn": turn_num, "step": 1 }));

        sess.core_messages.push(json!({
            "role": "user",
            "content": user_text,
        }));

        let selection = sess.selected_model.clone();
        (
            sess.id.clone(),
            sess.cwd.clone(),
            turn_num,
            selection,
            sess.core_messages.clone(),
            step_seq,
            sess.follow_tx.clone(),
        )
    };

    // Emit host session status = running
    state.emit_host_event(json!({
        "type": "emit",
        "event": "session/status",
        "data": { "sessionId": session_id, "running": true },
    }));

    // Resolve provider + model
    let resolved_selection = match selection {
        Some(sel) => Some(sel),
        None => state.default_model.lock().await.clone(),
    };

    let Some(SelectedModel {
        provider,
        model,
        reasoning_effort,
    }) = resolved_selection
    else {
        finish_turn_with_error(
            &state,
            &session_arc,
            &session_id,
            turn_num,
            "No model provider configured in deepseek-code",
        )
        .await;
        return;
    };

    let attempt_id = format!("att-{}", Uuid::new_v4());
    let start_rev = {
        let sess = session_arc.lock().await;
        sess.next_stream_revision()
    };
    let _ = follow_tx.send(FollowPush::AssistantStream(json!({
        "type": "start",
        "attemptId": attempt_id,
        "revision": start_rev,
        "turn": turn_num,
        "step": 1,
        "startedAfterSeq": started_after_seq,
    })));

    if let Err(err) = deepseek_code_core::services::permission_authority::record_user(
        state.stores.as_ref(),
        &session_id,
        &serde_json::Value::String(user_text.clone()),
    ) {
        tracing::warn!(
            session_id = %session_id,
            "failed to record user permission authority: {err}"
        );
    }

    let companion_system_prompt = state.companion.system_prompt_for(&session_id).await;

    let chat_req = ChatRequest {
        conversation_id: session_id.clone(),
        messages: history_messages,
        context_boundary: None,
        model: model.clone(),
        provider_id: Some(provider.clone()),
        assistant_message_id: None,
        effort: reasoning_effort,
        system_prompt: companion_system_prompt,
        standalone_frontend: true,
        max_tokens: None,
        max_turns: Some(12),
        response_schema: None,
        workspace_path: Some(cwd),
        temperature: None,
        top_p: None,
        reasoning_mode: None,
        session_origin: None,
    };

    let mut rx = match state.engine.send_message(chat_req).await {
        Ok(rx) => rx,
        Err(err) => {
            let end_rev = session_arc.lock().await.next_stream_revision();
            let _ = follow_tx.send(FollowPush::AssistantStream(json!({
                "type": "end",
                "attemptId": attempt_id,
                "revision": end_rev,
                "index": 0,
                "outcome": { "kind": "aborted" },
            })));
            finish_turn_with_error(
                &state,
                &session_arc,
                &session_id,
                turn_num,
                &format!("Engine failed to start turn: {err}"),
            )
            .await;
            return;
        }
    };

    let mut step_num: i64 = 1;
    let mut attempt_id = attempt_id;
    let mut stream_open = true;
    let mut in_tool_phase = false;
    let mut chunk_index: u64 = 0;
    let mut text_buf = String::new();
    let mut reasoning_buf = String::new();
    let mut text_block_started = false;
    let mut reasoning_block_started = false;
    let mut last_usage: Option<Value> = None;
    let mut error_msg: Option<String> = None;
    let mut stop_reason_str = "stop".to_string();

    while let Some(ev) = rx.recv().await {
        match ev {
            EngineEvent::Thinking(delta) => {
                if delta.is_empty() {
                    continue;
                }
                if in_tool_phase {
                    // Transition from previous step's tool execution into a new model step.
                    let (new_attempt_id, new_rev, new_after_seq) = {
                        let mut sess = session_arc.lock().await;
                        sess.append_event("step/end", json!({ "turn": turn_num, "step": step_num }));
                        step_num += 1;
                        let (seq, _) = sess.append_event(
                            "step/start",
                            json!({
                                "turn": turn_num,
                                "step": step_num,
                                "model": { "provider": provider, "model": model },
                            }),
                        );
                        (format!("att-{}", Uuid::new_v4()), sess.next_stream_revision(), seq)
                    };
                    attempt_id = new_attempt_id;
                    chunk_index = 0;
                    stream_open = true;
                    in_tool_phase = false;
                    let _ = follow_tx.send(FollowPush::AssistantStream(json!({
                        "type": "start",
                        "attemptId": attempt_id,
                        "revision": new_rev,
                        "turn": turn_num,
                        "step": step_num,
                        "startedAfterSeq": new_after_seq,
                    })));
                }
                if !reasoning_block_started {
                    reasoning_block_started = true;
                    send_chunk(
                        &session_arc,
                        &follow_tx,
                        &attempt_id,
                        &mut chunk_index,
                        json!({ "type": "block-start", "index": 0, "blockType": "reasoning" }),
                    )
                    .await;
                }
                reasoning_buf.push_str(&delta);
                send_chunk(
                    &session_arc,
                    &follow_tx,
                    &attempt_id,
                    &mut chunk_index,
                    json!({ "type": "reasoning-delta", "index": 0, "text": delta }),
                )
                .await;
            }
            EngineEvent::Text(delta) => {
                if delta.is_empty() {
                    continue;
                }
                if in_tool_phase {
                    let (new_attempt_id, new_rev, new_after_seq) = {
                        let mut sess = session_arc.lock().await;
                        sess.append_event("step/end", json!({ "turn": turn_num, "step": step_num }));
                        step_num += 1;
                        let (seq, _) = sess.append_event(
                            "step/start",
                            json!({
                                "turn": turn_num,
                                "step": step_num,
                                "model": { "provider": provider, "model": model },
                            }),
                        );
                        (format!("att-{}", Uuid::new_v4()), sess.next_stream_revision(), seq)
                    };
                    attempt_id = new_attempt_id;
                    chunk_index = 0;
                    stream_open = true;
                    in_tool_phase = false;
                    let _ = follow_tx.send(FollowPush::AssistantStream(json!({
                        "type": "start",
                        "attemptId": attempt_id,
                        "revision": new_rev,
                        "turn": turn_num,
                        "step": step_num,
                        "startedAfterSeq": new_after_seq,
                    })));
                }
                if reasoning_block_started && !text_block_started {
                    send_chunk(
                        &session_arc,
                        &follow_tx,
                        &attempt_id,
                        &mut chunk_index,
                        json!({
                            "type": "block-end",
                            "index": 0,
                            "block": { "type": "reasoning", "text": reasoning_buf },
                        }),
                    )
                    .await;
                }
                let text_block_idx = if reasoning_block_started { 1 } else { 0 };
                if !text_block_started {
                    text_block_started = true;
                    send_chunk(
                        &session_arc,
                        &follow_tx,
                        &attempt_id,
                        &mut chunk_index,
                        json!({ "type": "block-start", "index": text_block_idx, "blockType": "text" }),
                    )
                    .await;
                }
                text_buf.push_str(&delta);
                send_chunk(
                    &session_arc,
                    &follow_tx,
                    &attempt_id,
                    &mut chunk_index,
                    json!({ "type": "text-delta", "index": text_block_idx, "text": delta }),
                )
                .await;
            }
            EngineEvent::ToolUseStart {
                tool_use_id,
                tool_name,
                tool_input,
                ..
            } => {
                if !in_tool_phase {
                    // Commit this step's reasoning/text assistant/message BEFORE emitting tool calls
                    // so Thinking renders above its tool calls rather than merged at the bottom.
                    if stream_open && (reasoning_block_started || text_block_started) {
                        if text_block_started {
                            let text_block_idx = if reasoning_block_started { 1 } else { 0 };
                            send_chunk(
                                &session_arc,
                                &follow_tx,
                                &attempt_id,
                                &mut chunk_index,
                                json!({
                                    "type": "block-end",
                                    "index": text_block_idx,
                                    "block": { "type": "text", "text": text_buf },
                                }),
                            )
                            .await;
                        } else if reasoning_block_started {
                            send_chunk(
                                &session_arc,
                                &follow_tx,
                                &attempt_id,
                                &mut chunk_index,
                                json!({
                                    "type": "block-end",
                                    "index": 0,
                                    "block": { "type": "reasoning", "text": reasoning_buf },
                                }),
                            )
                            .await;
                        }
                        send_chunk(
                            &session_arc,
                            &follow_tx,
                            &attempt_id,
                            &mut chunk_index,
                            json!({ "type": "finish", "reason": { "kind": "tool-calls" } }),
                        )
                        .await;
                        let mut parts = Vec::new();
                        if !reasoning_buf.is_empty() {
                            parts.push(json!({ "type": "reasoning", "text": reasoning_buf }));
                        }
                        if !text_buf.is_empty() {
                            parts.push(json!({ "type": "text", "text": text_buf }));
                        }
                        let mut sess = session_arc.lock().await;
                        let msg_id = format!("asst-{}", Uuid::new_v4());
                        let mut msg_data = json!({
                            "turn": turn_num,
                            "step": step_num,
                            "message": {
                                "id": msg_id,
                                "role": "assistant",
                                "content": parts,
                                "source": {
                                    "kind": "model",
                                    "provider": provider,
                                    "model": model,
                                },
                            },
                            "interrupted": false,
                        });
                        if let Some(u) = last_usage.take() {
                            msg_data["usage"] = u;
                        }
                        let (seq, _) = sess.append_event("assistant/message", msg_data);
                        let end_rev = sess.next_stream_revision();
                        let _ = follow_tx.send(FollowPush::AssistantStream(json!({
                            "type": "end",
                            "attemptId": attempt_id,
                            "revision": end_rev,
                            "index": chunk_index,
                            "outcome": {
                                "kind": "committed",
                                "eventType": "assistant/message",
                                "seq": seq,
                            },
                        })));
                        stream_open = false;
                        reasoning_buf.clear();
                        text_buf.clear();
                        reasoning_block_started = false;
                        text_block_started = false;
                    } else if stream_open {
                        // Tool call without preceding thinking/text in this step: close empty stream cleanly.
                        let end_rev = session_arc.lock().await.next_stream_revision();
                        let _ = follow_tx.send(FollowPush::AssistantStream(json!({
                            "type": "end",
                            "attemptId": attempt_id,
                            "revision": end_rev,
                            "index": chunk_index,
                            "outcome": { "kind": "aborted" },
                        })));
                        stream_open = false;
                    }
                    in_tool_phase = true;
                }
                let args_str = serde_json::to_string(&tool_input).unwrap_or_else(|_| "{}".into());
                let mut sess = session_arc.lock().await;
                sess.append_event(
                    "tool/call",
                    json!({
                        "turn": turn_num,
                        "step": step_num,
                        "callId": tool_use_id,
                        "name": tool_name,
                        "arguments": args_str,
                    }),
                );
            }
            EngineEvent::ToolUseDone {
                tool_use_id,
                output,
                is_error,
                ..
            } => {
                let msg_id = format!("tool-{}", Uuid::new_v4());
                let mut sess = session_arc.lock().await;
                sess.append_event(
                    "tool/result",
                    json!({
                        "turn": turn_num,
                        "step": step_num,
                        "message": {
                            "id": msg_id,
                            "role": "tool",
                            "toolCallId": tool_use_id,
                            "isError": is_error,
                            "content": [{ "type": "text", "text": output }],
                            "source": { "kind": "tool" },
                        },
                    }),
                );
            }
            EngineEvent::Usage(u) => {
                let input = u
                    .get("input_tokens")
                    .or_else(|| u.get("prompt_tokens"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let output = u
                    .get("output_tokens")
                    .or_else(|| u.get("completion_tokens"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let usage_obj = json!({
                    "inputTokens": input,
                    "outputTokens": output,
                    "totalTokens": input + output,
                });
                last_usage = Some(usage_obj.clone());
                if stream_open {
                    send_chunk(
                        &session_arc,
                        &follow_tx,
                        &attempt_id,
                        &mut chunk_index,
                        json!({ "type": "usage", "usage": usage_obj }),
                    )
                    .await;
                }
            }
            EngineEvent::MessageStop {
                full_text,
                stop_reason,
            } => {
                if text_buf.is_empty() && !full_text.is_empty() {
                    text_buf = full_text;
                }
                if let Some(sr) = stop_reason {
                    stop_reason_str = sr;
                }
            }
            EngineEvent::Error(e) => {
                error_msg = Some(e);
            }
            _ => {}
        }
    }

    // Close open blocks & commit final assistant/message if stream is still open or we have final text
    if stream_open || !reasoning_buf.is_empty() || !text_buf.is_empty() {
        if stream_open {
            if text_block_started {
                let text_block_idx = if reasoning_block_started { 1 } else { 0 };
                send_chunk(
                    &session_arc,
                    &follow_tx,
                    &attempt_id,
                    &mut chunk_index,
                    json!({
                        "type": "block-end",
                        "index": text_block_idx,
                        "block": { "type": "text", "text": text_buf },
                    }),
                )
                .await;
            } else if reasoning_block_started {
                send_chunk(
                    &session_arc,
                    &follow_tx,
                    &attempt_id,
                    &mut chunk_index,
                    json!({
                        "type": "block-end",
                        "index": 0,
                        "block": { "type": "reasoning", "text": reasoning_buf },
                    }),
                )
                .await;
            }

            let finish_kind = if error_msg.is_some() {
                "error"
            } else {
                "stop"
            };
            let finish_reason = if let Some(err) = &error_msg {
                json!({
                    "kind": "error",
                    "failure": { "code": "ENGINE_ERROR", "message": err },
                })
            } else {
                json!({ "kind": finish_kind })
            };
            send_chunk(
                &session_arc,
                &follow_tx,
                &attempt_id,
                &mut chunk_index,
                json!({ "type": "finish", "reason": finish_reason }),
            )
            .await;
        }

        let mut parts = Vec::new();
        if !reasoning_buf.is_empty() {
            parts.push(json!({ "type": "reasoning", "text": reasoning_buf }));
        }
        if !text_buf.is_empty() {
            parts.push(json!({ "type": "text", "text": text_buf }));
        }

        let mut sess = session_arc.lock().await;
        let msg_id = format!("asst-{}", Uuid::new_v4());
        let mut msg_data = json!({
            "turn": turn_num,
            "step": step_num,
            "message": {
                "id": msg_id,
                "role": "assistant",
                "content": parts,
                "source": {
                    "kind": "model",
                    "provider": provider,
                    "model": model,
                },
            },
            "interrupted": false,
        });
        if let Some(u) = last_usage {
            msg_data["usage"] = u;
        }
        let (seq, _) = sess.append_event("assistant/message", msg_data);

        if !text_buf.is_empty() {
            sess.core_messages.push(json!({
                "role": "assistant",
                "content": text_buf,
            }));
        }

        if stream_open {
            let end_rev = sess.next_stream_revision();
            let _ = follow_tx.send(FollowPush::AssistantStream(json!({
                "type": "end",
                "attemptId": attempt_id,
                "revision": end_rev,
                "index": chunk_index,
                "outcome": {
                    "kind": "committed",
                    "eventType": "assistant/message",
                    "seq": seq,
                },
            })));
        }

        sess.append_event("step/end", json!({ "turn": turn_num, "step": step_num }));
        let turn_end_reason = if let Some(err) = &error_msg {
            json!({ "kind": "error", "message": err })
        } else {
            json!({ "kind": "completed", "stopReason": stop_reason_str })
        };
        sess.append_event(
            "turn/end",
            json!({ "turn": turn_num, "reason": turn_end_reason }),
        );
        sess.running = false;
        let _ = seq;
    } else {
        let mut sess = session_arc.lock().await;
        sess.append_event("step/end", json!({ "turn": turn_num, "step": step_num }));
        let turn_end_reason = if let Some(err) = &error_msg {
            json!({ "kind": "error", "message": err })
        } else {
            json!({ "kind": "completed", "stopReason": stop_reason_str })
        };
        sess.append_event(
            "turn/end",
            json!({ "turn": turn_num, "reason": turn_end_reason }),
        );
        sess.running = false;
    }

    state.emit_host_event(json!({
        "type": "emit",
        "event": "session/status",
        "data": { "sessionId": session_id, "running": false },
    }));
}

async fn send_chunk(
    session_arc: &Arc<Mutex<SessionRecord>>,
    follow_tx: &tokio::sync::broadcast::Sender<FollowPush>,
    attempt_id: &str,
    chunk_index: &mut u64,
    chunk: Value,
) {
    let rev = session_arc.lock().await.next_stream_revision();
    let idx = *chunk_index;
    *chunk_index += 1;
    let _ = follow_tx.send(FollowPush::AssistantStream(json!({
        "type": "chunk",
        "attemptId": attempt_id,
        "revision": rev,
        "index": idx,
        "time": Utc::now().timestamp_millis(),
        "chunk": chunk,
    })));
}

async fn finish_turn_with_error(
    state: &AppState,
    session_arc: &Arc<Mutex<SessionRecord>>,
    session_id: &str,
    turn_num: u64,
    message: &str,
) {
    {
        let mut sess = session_arc.lock().await;
        sess.append_event("step/end", json!({ "turn": turn_num, "step": 1 }));
        sess.append_event(
            "turn/end",
            json!({
                "turn": turn_num,
                "reason": { "kind": "error", "message": message },
            }),
        );
        sess.running = false;
    }
    state.emit_host_event(json!({
        "type": "emit",
        "event": "session/status",
        "data": { "sessionId": session_id, "running": false },
    }));
}
