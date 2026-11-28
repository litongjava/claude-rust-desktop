use anyhow::Result;
use rusqlite::{named_params, Connection};
use serde_json::Value;

/// Numeric metrics have dedicated nullable SQL columns for later aggregation.
pub fn save_request(conn: &Connection, message_id: &str, request: &Value) -> Result<()> {
    apply_request(conn, message_id, request,
        "INSERT INTO model_requests (
            id, message_id, conversation_id, request_number, provider_id, model, response_model, api_format, status,
            started_at_ms, first_token_at_ms, ended_at_ms, total_duration_ms, ttft_ms, generation_ms,
            throughput_tokens_per_second, input_tokens, output_tokens, reasoning_tokens, content_tokens,
            total_tokens, cache_read_tokens, cache_write_tokens, max_output_tokens, effort, finish_reason,
            response_id, timing_source, error, response_blocks_json, usage_json, normalized_usage, origin_session
        ) VALUES (
            :id, :message, (SELECT conversation_id FROM messages WHERE id = :message), :number, :provider, :model, :response_model, :format, :status,
            :start, :first, :end, :duration, :ttft, :generation, :throughput, :input, :output, :reasoning, :content,
            :total, :cache_read, :cache_write, :max_output, :effort, :finish, :response_id, :timing_source, :error, :blocks, :usage, :normalized, :origin
        ) ON CONFLICT(id) DO UPDATE SET
            status = excluded.status, response_model = excluded.response_model,
            first_token_at_ms = excluded.first_token_at_ms, ended_at_ms = excluded.ended_at_ms,
            total_duration_ms = excluded.total_duration_ms, ttft_ms = excluded.ttft_ms,
            generation_ms = excluded.generation_ms, throughput_tokens_per_second = excluded.throughput_tokens_per_second,
            input_tokens = excluded.input_tokens, output_tokens = excluded.output_tokens,
            reasoning_tokens = excluded.reasoning_tokens, content_tokens = excluded.content_tokens,
            total_tokens = excluded.total_tokens, cache_read_tokens = excluded.cache_read_tokens,
            cache_write_tokens = excluded.cache_write_tokens, finish_reason = excluded.finish_reason,
            response_id = excluded.response_id, timing_source = excluded.timing_source, error = excluded.error,
            response_blocks_json = excluded.response_blocks_json, usage_json = excluded.usage_json,
            normalized_usage = excluded.normalized_usage",
    )
}

/// Anonymous entries have no conflict key. Remove one normalized copy of the
/// previous trajectory entry, preserving standalone metrics for the message.
pub(super) fn remove_anonymous_snapshot(
    conn: &Connection,
    message_id: &str,
    request: &Value,
) -> Result<()> {
    apply_request(conn, message_id, request,
        "DELETE FROM model_requests WHERE rowid=(
            SELECT rowid FROM model_requests WHERE (normalized_usage IS NULL OR normalized_usage=:normalized) AND origin_session IS :origin AND id IS NULL AND message_id=:message AND
            (id, request_number, provider_id, model, response_model, api_format, status,
             started_at_ms, first_token_at_ms, ended_at_ms, total_duration_ms, ttft_ms, generation_ms,
             throughput_tokens_per_second, input_tokens, output_tokens, reasoning_tokens, content_tokens,
             total_tokens, cache_read_tokens, cache_write_tokens, max_output_tokens, effort, finish_reason,
             response_id, timing_source, error, response_blocks_json, usage_json)
            IS (:id,:number,:provider,:model,:response_model,:format,:status,
                :start,:first,:end,:duration,:ttft,:generation,:throughput,:input,:output,:reasoning,
                :content,:total,:cache_read,:cache_write,:max_output,:effort,:finish,:response_id,
                :timing_source,:error,:blocks,:usage) ORDER BY rowid LIMIT 1)",
    )
}

fn apply_request(conn: &Connection, message_id: &str, request: &Value, sql: &str) -> Result<()> {
    let integer = |key: &str| request[key].as_i64();
    let text = |key: &str| request[key].as_str();
    conn.execute(
        sql,
        named_params! {
            ":id": text("id"), ":message": message_id, ":number": integer("number"),
            ":provider": text("providerId"), ":model": text("model"), ":response_model": text("responseModel"),
            ":format": text("apiFormat"), ":status": text("status"), ":start": integer("startedAt"),
            ":first": integer("firstTokenAt"), ":end": integer("endedAt"), ":duration": integer("totalDurationMs"),
            ":ttft": integer("ttftMs"), ":generation": integer("generationMs"),
            ":throughput": request["throughputTokensPerSecond"].as_f64(), ":input": integer("inputTokens"),
            ":output": integer("outputTokens"), ":reasoning": integer("reasoningTokens"), ":content": integer("contentTokens"),
            ":total": integer("totalTokens"), ":cache_read": integer("cacheReadTokens"), ":cache_write": integer("cacheWriteTokens"),
            ":max_output": integer("maxOutputTokens"), ":effort": text("effort"), ":finish": text("finishReason"),
            ":response_id": text("responseId"), ":timing_source": text("timingSource"), ":error": text("error"),
            ":blocks": serde_json::to_string(request.get("responseBlocks").unwrap_or(&serde_json::json!([])))?,
            ":normalized": serde_json::to_string(&crate::request_usage::RequestTokens::from_snapshot(request))?,
            ":origin": text("originSession"),
            ":usage": request.get("providerUsage").or_else(||request.get("usage")).map(serde_json::to_string).transpose()?,
        },
    )?;
    Ok(())
}

/// Shared SELECT layout for durable request readers and projection deltas.
pub(crate) const USAGE_COLUMNS: &str = "input_tokens, output_tokens, total_tokens, normalized_usage, api_format, CASE WHEN normalized_usage IS NULL THEN usage_json END, cache_read_tokens, cache_write_tokens";

pub(crate) fn tokens(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<crate::request_usage::RequestTokens> {
    if let Some(normalized) = row.get::<_, Option<String>>(index + 3)? {
        return serde_json::from_str(&normalized).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                index + 3,
                rusqlite::types::Type::Text,
                Box::new(e),
            )
        });
    }
    let integer = |offset| row.get::<_, Option<i64>>(index + offset);
    let raw = row
        .get::<_, Option<String>>(index + 5)?
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    Ok(crate::request_usage::RequestTokens::from_snapshot(
        &serde_json::json!({
            "inputTokens":integer(0)?, "outputTokens":integer(1)?, "totalTokens":integer(2)?,
            "apiFormat":row.get::<_,Option<String>>(index+4)?, "usage":raw,
            "cacheReadTokens":integer(6)?, "cacheWriteTokens":integer(7)?
        }),
    ))
}

/// Old forks remapped request IDs but retained the native engine session identity.
pub(super) const RECOVER_REQUEST_OWNERS: &str = "UPDATE model_requests AS r SET origin_session = json_extract(j.value,'$.sessionId')
FROM message_trajectory t, json_each(CASE WHEN json_valid(t.requests_json) THEN t.requests_json END) j
WHERE j.type='object' AND r.origin_session IS NULL AND r.message_id=t.message_id
AND r.id=json_extract(j.value,'$.id') AND json_type(j.value,'$.sessionId')='text'
AND json_extract(j.value,'$.sessionId') <> r.conversation_id;";
