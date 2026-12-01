use anyhow::Result;
use rusqlite::{named_params, Connection};
use serde_json::Value;

/// Numeric metrics have dedicated nullable SQL columns for later aggregation.
pub fn save_request(conn: &Connection, message_id: &str, request: &Value) -> Result<()> {
    apply_request(conn, message_id, request,
        "INSERT INTO deepseek_code_model_requests (
            id, message_id, conversation_id, request_number, provider_id, model, response_model, api_format, status,
            started_at_ms, first_token_at_ms, ended_at_ms, total_duration_ms, ttft_ms, generation_ms,
            throughput_tokens_per_second, input_tokens, output_tokens, reasoning_tokens, content_tokens,
            total_tokens, cache_read_tokens, cache_write_tokens, max_output_tokens, effort, finish_reason,
            response_id, timing_source, error, response_blocks_json, usage_json, normalized_usage, origin_session
        ) VALUES (
            :id, :message, (SELECT conversation_id FROM deepseek_code_messages WHERE id = :message), :number, :provider, :model, :response_model, :format, :status,
            :start, :first, :end, :duration, :ttft, :generation, :throughput, :input, :output, :reasoning, :content,
            :total, :cache_read, :cache_write, :max_output, :effort, :finish, :response_id, :timing_source, :error, :blocks, :usage, :normalized, :origin
        ) ON CONFLICT(id) DO UPDATE SET
            api_format = excluded.api_format, status = excluded.status, response_model = excluded.response_model,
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
        "DELETE FROM deepseek_code_model_requests WHERE rowid=(
            SELECT rowid FROM deepseek_code_model_requests WHERE normalized_usage=:normalized AND origin_session IS :origin AND id IS NULL AND message_id=:message AND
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
    let tokens = crate::request_usage::RequestTokens::from_snapshot(request);
    let count = |n: Option<u64>| n.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
    let integer = |key: &str| request[key].as_i64();
    let text = |key: &str| request[key].as_str();
    conn.execute(
        sql,
        named_params! {
            ":id": text("id"), ":message": message_id, ":number": integer("number"),
            ":provider": text("providerId"), ":model": text("model"), ":response_model": text("responseModel"),
            ":format": text("providerApi").or_else(|| text("apiFormat")), ":status": text("status"), ":start": integer("startedAt"),
            ":first": integer("firstTokenAt"), ":end": integer("endedAt"), ":duration": integer("totalDurationMs"),
            ":ttft": integer("ttftMs"), ":generation": integer("generationMs"),
            ":throughput": request["throughputTokensPerSecond"].as_f64(), ":input": count(tokens.input_including_cache()),
            ":output": count(tokens.output), ":reasoning": count(tokens.reasoning), ":content": count(tokens.content),
            ":total": count(tokens.total()), ":cache_read": count(tokens.cache_read), ":cache_write": count(tokens.cache_write),
            ":max_output": integer("maxOutputTokens"), ":effort": text("effort"), ":finish": text("finishReason"),
            ":response_id": text("responseId"), ":timing_source": text("timingSource"), ":error": text("error"),
            ":blocks": serde_json::to_string(request.get("responseBlocks").unwrap_or(&serde_json::json!([])))?,
            ":normalized": serde_json::to_string(&tokens)?,
            ":origin": text("originSession"),
            ":usage": request.get("providerUsage").or_else(||request.get("usage")).map(serde_json::to_string).transpose()?,
        },
    )?;
    Ok(())
}

/// Read only the measurement recorded at the request boundary.
pub(crate) fn tokens(
    row: &rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<crate::request_usage::RequestTokens> {
    let json: String = row.get(column)?;
    serde_json::from_str(&json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}
