-- Unified Session Shard Database Schema (v17, all tables prefixed with deepseek_code_)

CREATE TABLE deepseek_code_approved_plan_boundaries(message_id TEXT PRIMARY KEY NOT NULL REFERENCES deepseek_code_messages(id) ON DELETE CASCADE);

CREATE TABLE deepseek_code_attachments (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    file_name TEXT,
    file_type TEXT,
    mime_type TEXT,
    file_size INTEGER,
    source TEXT,
    FOREIGN KEY (message_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_child_invocations(attempt_key TEXT PRIMARY KEY, parent_message TEXT NOT NULL REFERENCES deepseek_code_messages(id) ON DELETE CASCADE, child_incarnation TEXT NOT NULL, invocation TEXT NOT NULL);

CREATE TABLE deepseek_code_code_diffs (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    file_path TEXT NOT NULL,
    original_content TEXT,
    modified_content TEXT,
    diff_text TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    applied_at TEXT,
    created_at TEXT NOT NULL,
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_manifest(id) ON DELETE CASCADE,
    FOREIGN KEY (message_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_compaction_cancellations(id TEXT PRIMARY KEY NOT NULL, reason TEXT NOT NULL);

CREATE TABLE deepseek_code_compaction_checkpoint(fingerprint TEXT NOT NULL, request_key TEXT NOT NULL, summary TEXT NOT NULL, PRIMARY KEY(fingerprint,request_key));

CREATE TABLE deepseek_code_compaction_request(singleton INTEGER PRIMARY KEY CHECK(singleton=1), id TEXT NOT NULL, keep TEXT NOT NULL, target_message TEXT);

CREATE TABLE deepseek_code_compaction_state(singleton INTEGER PRIMARY KEY CHECK(singleton=1), local_count INTEGER NOT NULL DEFAULT 0);

CREATE TABLE deepseek_code_delivery_generations(
    delivery_id TEXT PRIMARY KEY REFERENCES deepseek_code_delivery_receipts(delivery_id), turn_id TEXT UNIQUE,
    FOREIGN KEY(delivery_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_delivery_receipts (
    delivery_id TEXT PRIMARY KEY NOT NULL, digest TEXT NOT NULL, effect_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('message','tool','peer'))
);

CREATE TABLE deepseek_code_execution_turns (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_manifest(id) ON DELETE CASCADE,
    source_turn_id TEXT,
    started_at TEXT NOT NULL,
    ended_at TEXT,
    elapsed_ms INTEGER CHECK(elapsed_ms IS NULL OR elapsed_ms >= 0),
    status TEXT NOT NULL CHECK(status IN ('running','completed','failed','cancelled')),
    UNIQUE(conversation_id, source_turn_id),
    CHECK(status <> 'running' OR (ended_at IS NULL AND elapsed_ms IS NULL))
);

CREATE TABLE deepseek_code_file_read_stamps(path BLOB PRIMARY KEY NOT NULL, modified_ns TEXT NOT NULL, size TEXT NOT NULL, digest BLOB);

CREATE TABLE deepseek_code_first_chat_receipts (
    message_id TEXT PRIMARY KEY NOT NULL REFERENCES deepseek_code_messages(id) ON DELETE CASCADE,
    digest TEXT NOT NULL
);

CREATE TABLE deepseek_code_manifest (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    store_uuid TEXT NOT NULL, id TEXT NOT NULL UNIQUE, incarnation TEXT NOT NULL,
    sealed_operation TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    message_count INTEGER NOT NULL, content_revision INTEGER NOT NULL, last_turn_status TEXT
);

CREATE TABLE deepseek_code_mcp_tool_outputs (
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_manifest(id) ON DELETE CASCADE,
    tool_use_id TEXT NOT NULL,
    content_json TEXT NOT NULL,
    model_content_json TEXT,
    metadata_json TEXT NOT NULL,
    display_text TEXT NOT NULL,
    is_error INTEGER NOT NULL,
    PRIMARY KEY (conversation_id, tool_use_id)
);

CREATE TABLE deepseek_code_message_metadata(message_id TEXT PRIMARY KEY NOT NULL REFERENCES deepseek_code_messages(id) ON DELETE CASCADE, value TEXT NOT NULL);

CREATE TABLE deepseek_code_message_trajectory_requests (
    message_id TEXT NOT NULL REFERENCES deepseek_code_messages(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    request_id TEXT,
    request_number INTEGER,
    source TEXT,
    provider_id TEXT,
    system_prompt_ref TEXT,
    tools_ref TEXT,
    system_messages_ref TEXT,
    provider_reasoning_json TEXT,
    has_response_blocks INTEGER NOT NULL DEFAULT 0,
    response_blocks_json TEXT,
    extra_json TEXT NOT NULL,
    PRIMARY KEY (message_id, seq)
);

CREATE TABLE deepseek_code_message_turns (
    message_id TEXT PRIMARY KEY REFERENCES deepseek_code_messages(id) ON DELETE CASCADE,
    turn_id TEXT NOT NULL REFERENCES deepseek_code_execution_turns(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_message_user_content (
    message_id TEXT PRIMARY KEY REFERENCES deepseek_code_messages(id) ON DELETE CASCADE, content_json TEXT NOT NULL
);

CREATE TABLE deepseek_code_messages (
    id TEXT PRIMARY KEY NOT NULL, conversation_id TEXT NOT NULL REFERENCES deepseek_code_manifest(id),
    role TEXT NOT NULL, content TEXT NOT NULL, thinking TEXT,
    created_at TEXT NOT NULL, is_compact_boundary INTEGER NOT NULL DEFAULT 0, sort_order INTEGER NOT NULL, model_content TEXT, model_recovery TEXT
);

CREATE TABLE deepseek_code_model_requests (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES deepseek_code_messages(id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_manifest(id) ON DELETE CASCADE,
    request_number INTEGER,
    provider_id TEXT,
    model TEXT,
    response_model TEXT,
    api_format TEXT,
    status TEXT,
    started_at_ms INTEGER,
    first_token_at_ms INTEGER,
    ended_at_ms INTEGER,
    total_duration_ms INTEGER,
    ttft_ms INTEGER,
    generation_ms INTEGER,
    throughput_tokens_per_second REAL,
    input_tokens INTEGER,
    output_tokens INTEGER,
    reasoning_tokens INTEGER,
    content_tokens INTEGER,
    total_tokens INTEGER,
    cache_read_tokens INTEGER,
    cache_write_tokens INTEGER,
    max_output_tokens INTEGER,
    effort TEXT,
    finish_reason TEXT,
    response_id TEXT,
    timing_source TEXT,
    error TEXT,
    response_blocks_json TEXT NOT NULL DEFAULT '[]',
    usage_json TEXT,
    normalized_usage TEXT NOT NULL DEFAULT '{}',
    origin_session TEXT
);

CREATE TABLE deepseek_code_native_boundaries(message_id TEXT PRIMARY KEY REFERENCES deepseek_code_messages(id) ON DELETE CASCADE, value TEXT NOT NULL);

CREATE TABLE deepseek_code_peripheral_settings(key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);

CREATE TABLE deepseek_code_permission_approvals (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    action TEXT NOT NULL,
    risk_level TEXT NOT NULL DEFAULT 'medium',
    status TEXT NOT NULL DEFAULT 'pending',
    user_decision TEXT,
    decision_reason TEXT,
    created_at TEXT NOT NULL,
    decided_at TEXT,
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_manifest(id) ON DELETE CASCADE,
    FOREIGN KEY (message_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_projection_state(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), transcript_bytes INTEGER NOT NULL,
    first_prompt TEXT, latest_prompt TEXT, prompts_dirty INTEGER NOT NULL,
    history_edit BLOB, request_count INTEGER NOT NULL,
    input_tokens TEXT NOT NULL, output_tokens TEXT NOT NULL, total_tokens TEXT NOT NULL
);

CREATE TABLE deepseek_code_removed_message_owners (
    id TEXT NOT NULL, role TEXT NOT NULL, PRIMARY KEY (id, role)
);

CREATE TABLE deepseek_code_request_blobs (
    hash TEXT PRIMARY KEY,
    body TEXT NOT NULL
);

CREATE TABLE deepseek_code_request_metadata(request_id TEXT PRIMARY KEY NOT NULL REFERENCES deepseek_code_model_requests(id) ON DELETE CASCADE, value TEXT NOT NULL);

CREATE TABLE deepseek_code_request_metric_deltas(direction INTEGER NOT NULL, normalized_usage TEXT NOT NULL);

CREATE TABLE deepseek_code_session_agents (conversation_id TEXT PRIMARY KEY REFERENCES deepseek_code_manifest(id), definition TEXT NOT NULL);

CREATE TABLE deepseek_code_session_permission_authority (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_manifest(id) ON DELETE CASCADE,
    source TEXT NOT NULL CHECK (source IN ('user', 'approved_plan')),
    origin_id TEXT NOT NULL,
    content_json TEXT NOT NULL,
    UNIQUE(conversation_id, origin_id)
);

CREATE TABLE deepseek_code_sync_receipts(
    digest TEXT PRIMARY KEY,content_revision INTEGER NOT NULL, metadata_revision INTEGER
);

CREATE TABLE deepseek_code_tool_call_notes (
    tool_call_id TEXT PRIMARY KEY REFERENCES deepseek_code_tool_calls(id) ON DELETE CASCADE,
    note TEXT NOT NULL
);

CREATE TABLE deepseek_code_tool_call_origins (
    tool_call_id TEXT PRIMARY KEY REFERENCES deepseek_code_tool_calls(id) ON DELETE CASCADE,
    parent_tool_call_id TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    origin TEXT NOT NULL DEFAULT 'toolscript'
);

CREATE TABLE deepseek_code_tool_call_timings (
    tool_call_id TEXT PRIMARY KEY REFERENCES deepseek_code_tool_calls(id) ON DELETE CASCADE,
    duration_ms INTEGER NOT NULL CHECK(duration_ms >= 0)
);

CREATE TABLE deepseek_code_tool_calls (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    name TEXT NOT NULL,
    input TEXT,
    model_checked INTEGER NOT NULL DEFAULT 0,
    model_output TEXT,
    model_preview TEXT,
    model_recovery TEXT,
    model_search TEXT,
    output TEXT,
    is_error INTEGER DEFAULT 0,
    sort_order INTEGER NOT NULL,
    request_id TEXT REFERENCES deepseek_code_model_requests(id) ON DELETE SET NULL,
    provider_call_id TEXT,
    FOREIGN KEY (message_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_tool_queued_inputs (
    tool_call_id TEXT PRIMARY KEY REFERENCES deepseek_code_tool_calls(id) ON DELETE CASCADE,
    inputs_json TEXT NOT NULL
);

CREATE INDEX idx_attachments_message_id ON deepseek_code_attachments(message_id);

CREATE INDEX idx_code_diffs_conversation ON deepseek_code_code_diffs(conversation_id);

CREATE INDEX idx_code_diffs_status ON deepseek_code_code_diffs(status);

CREATE INDEX idx_deepseek_code_message_trajectory_requests_request_id
    ON deepseek_code_message_trajectory_requests(request_id);

CREATE INDEX idx_execution_turns_conversation ON deepseek_code_execution_turns(conversation_id);

CREATE INDEX idx_message_turns_turn ON deepseek_code_message_turns(turn_id);

CREATE INDEX idx_model_requests_conversation ON deepseek_code_model_requests(conversation_id, request_number);

CREATE INDEX idx_model_requests_message ON deepseek_code_model_requests(message_id);

CREATE INDEX idx_model_requests_provider_model ON deepseek_code_model_requests(provider_id, model, started_at_ms);

CREATE INDEX idx_permission_approvals_conversation ON deepseek_code_permission_approvals(conversation_id);

CREATE INDEX idx_permission_approvals_status ON deepseek_code_permission_approvals(status);

CREATE INDEX idx_permission_authority_session ON deepseek_code_session_permission_authority(conversation_id, id);

CREATE INDEX idx_tool_call_origins_parent
    ON deepseek_code_tool_call_origins(parent_tool_call_id);

CREATE INDEX idx_tool_calls_message_id ON deepseek_code_tool_calls(message_id);

CREATE INDEX idx_tool_calls_request_id ON deepseek_code_tool_calls(request_id);

CREATE INDEX messages_order ON deepseek_code_messages(conversation_id,sort_order);

CREATE INDEX projection_prompt_created ON deepseek_code_messages(created_at DESC) WHERE role='user';

CREATE INDEX projection_prompt_order ON deepseek_code_messages(sort_order) WHERE role='user' AND content<>'';

CREATE TRIGGER cancel_rewound_compaction AFTER DELETE ON deepseek_code_messages
WHEN EXISTS(SELECT 1 FROM deepseek_code_compaction_request WHERE target_message=OLD.id)
BEGIN
    INSERT INTO deepseek_code_compaction_cancellations SELECT id,'target removed by rewind' FROM deepseek_code_compaction_request WHERE target_message=OLD.id;
    DELETE FROM deepseek_code_compaction_request WHERE target_message=OLD.id;
END;

CREATE TRIGGER first_chat_text_edit AFTER UPDATE OF role,content ON deepseek_code_messages
WHEN OLD.role IS NOT NEW.role OR OLD.content IS NOT NEW.content BEGIN
    DELETE FROM deepseek_code_first_chat_receipts WHERE message_id=OLD.id;
END;

CREATE TRIGGER first_chat_typed_delete AFTER DELETE ON deepseek_code_message_user_content BEGIN
    DELETE FROM deepseek_code_first_chat_receipts WHERE message_id=OLD.message_id;
END;

CREATE TRIGGER first_chat_typed_edit AFTER UPDATE ON deepseek_code_message_user_content
WHEN OLD.content_json IS NOT NEW.content_json OR OLD.message_id IS NOT NEW.message_id BEGIN
    DELETE FROM deepseek_code_first_chat_receipts WHERE message_id IN (OLD.message_id,NEW.message_id);
END;

CREATE TRIGGER first_chat_typed_insert AFTER INSERT ON deepseek_code_message_user_content BEGIN
    DELETE FROM deepseek_code_first_chat_receipts WHERE message_id=NEW.message_id;
END;

CREATE TRIGGER projection_message_delete AFTER DELETE ON deepseek_code_messages BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes-length(CAST(OLD.content AS BLOB)),
        prompts_dirty=max(prompts_dirty,OLD.role='user'), history_edit=randomblob(16);
END;

CREATE TRIGGER projection_message_insert AFTER INSERT ON deepseek_code_messages BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes+length(CAST(NEW.content AS BLOB)),
        prompts_dirty=max(prompts_dirty,NEW.role='user'), history_edit=randomblob(16);
END;

CREATE TRIGGER projection_message_update AFTER UPDATE ON deepseek_code_messages BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes-length(CAST(OLD.content AS BLOB))+length(CAST(NEW.content AS BLOB)),
        prompts_dirty=max(prompts_dirty,OLD.role='user',NEW.role='user'), history_edit=randomblob(16);
END;

CREATE TRIGGER projection_request_delete AFTER DELETE ON deepseek_code_model_requests WHEN OLD.origin_session IS NULL BEGIN
    INSERT INTO deepseek_code_request_metric_deltas VALUES(-1,OLD.normalized_usage);
END;

CREATE TRIGGER projection_request_insert AFTER INSERT ON deepseek_code_model_requests WHEN NEW.origin_session IS NULL BEGIN
    INSERT INTO deepseek_code_request_metric_deltas VALUES(1,NEW.normalized_usage);
END;

CREATE TRIGGER projection_request_update AFTER UPDATE OF normalized_usage,origin_session ON deepseek_code_model_requests BEGIN
    INSERT INTO deepseek_code_request_metric_deltas SELECT -1,OLD.normalized_usage WHERE OLD.origin_session IS NULL;
    INSERT INTO deepseek_code_request_metric_deltas SELECT 1,NEW.normalized_usage WHERE NEW.origin_session IS NULL;
END;

CREATE TRIGGER projection_typed_delete AFTER DELETE ON deepseek_code_message_user_content BEGIN UPDATE deepseek_code_projection_state SET history_edit=randomblob(16); END;

CREATE TRIGGER projection_typed_insert AFTER INSERT ON deepseek_code_message_user_content BEGIN UPDATE deepseek_code_projection_state SET history_edit=randomblob(16); END;

CREATE TRIGGER projection_typed_update AFTER UPDATE ON deepseek_code_message_user_content BEGIN UPDATE deepseek_code_projection_state SET history_edit=randomblob(16); END;

CREATE TRIGGER remember_removed_message AFTER DELETE ON deepseek_code_messages BEGIN
    INSERT OR IGNORE INTO deepseek_code_removed_message_owners
    WITH parsed(prefix, raw) AS (
        SELECT CASE WHEN substr(OLD.id,1,7)='notice-' THEN 'notice-' ELSE '' END,
               CASE WHEN substr(OLD.id,1,7)='notice-' THEN substr(OLD.id,8) ELSE OLD.id END
    ), unwrapped(prefix, uuid) AS (
        SELECT prefix, CASE
            WHEN length(raw)=38 AND substr(raw,1,1)='{' AND substr(raw,-1)='}' THEN substr(raw,2,36)
            WHEN length(raw)=45 AND substr(raw,1,9)='urn:uuid:' THEN substr(raw,10)
            ELSE raw END
        FROM parsed
    ), compact(prefix, hex_id) AS (
        SELECT prefix, lower(replace(uuid,'-','')) FROM unwrapped
        WHERE length(uuid)=32 OR uuid GLOB '????????-????-????-????-????????????'
    )
    SELECT prefix || hex_id, OLD.role FROM compact
    WHERE length(hex_id)=32 AND hex_id NOT GLOB '*[^0-9a-f]*'
        AND substr(hex_id,1,2)='dc' AND substr(hex_id,13,1)='8';
END;

CREATE TRIGGER remove_occurrence_output AFTER DELETE ON deepseek_code_tool_calls BEGIN
 DELETE FROM deepseek_code_mcp_tool_outputs WHERE tool_use_id=OLD.id;
END;

CREATE TRIGGER transcript_thinking_delete AFTER DELETE ON deepseek_code_messages WHEN OLD.thinking IS NOT NULL BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes-length(CAST(OLD.thinking AS BLOB));
END;

CREATE TRIGGER transcript_thinking_insert AFTER INSERT ON deepseek_code_messages WHEN NEW.thinking IS NOT NULL BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes+length(CAST(NEW.thinking AS BLOB));
END;

CREATE TRIGGER transcript_thinking_update AFTER UPDATE OF thinking ON deepseek_code_messages WHEN NEW.thinking IS NOT OLD.thinking BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes+coalesce(length(CAST(NEW.thinking AS BLOB)),0)-coalesce(length(CAST(OLD.thinking AS BLOB)),0);
END;

CREATE TRIGGER transcript_tool_delete AFTER DELETE ON deepseek_code_tool_calls BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes-coalesce(length(CAST(OLD.input AS BLOB)),0)-coalesce(length(CAST(OLD.output AS BLOB)),0);
END;

CREATE TRIGGER transcript_tool_insert AFTER INSERT ON deepseek_code_tool_calls BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes+coalesce(length(CAST(NEW.input AS BLOB)),0)+coalesce(length(CAST(NEW.output AS BLOB)),0);
END;

CREATE TRIGGER transcript_tool_update AFTER UPDATE OF input,output ON deepseek_code_tool_calls WHEN NEW.input IS NOT OLD.input OR NEW.output IS NOT OLD.output BEGIN
    UPDATE deepseek_code_projection_state SET transcript_bytes=transcript_bytes+coalesce(length(CAST(NEW.input AS BLOB)),0)+coalesce(length(CAST(NEW.output AS BLOB)),0)
        -coalesce(length(CAST(OLD.input AS BLOB)),0)-coalesce(length(CAST(OLD.output AS BLOB)),0);
END;

CREATE TRIGGER transcript_trajectory_delete AFTER DELETE ON deepseek_code_message_trajectory_requests BEGIN
    UPDATE deepseek_code_projection_state
    SET transcript_bytes = transcript_bytes
        - length(CAST(OLD.extra_json AS BLOB))
        - coalesce(length(CAST(OLD.provider_reasoning_json AS BLOB)), 0)
        - coalesce(length(CAST(OLD.response_blocks_json AS BLOB)), 0);
END;

CREATE TRIGGER transcript_trajectory_insert AFTER INSERT ON deepseek_code_message_trajectory_requests BEGIN
    UPDATE deepseek_code_projection_state
    SET transcript_bytes = transcript_bytes
        + length(CAST(NEW.extra_json AS BLOB))
        + coalesce(length(CAST(NEW.provider_reasoning_json AS BLOB)), 0)
        + coalesce(length(CAST(NEW.response_blocks_json AS BLOB)), 0);
END;

CREATE TRIGGER transcript_trajectory_update AFTER UPDATE OF extra_json, provider_reasoning_json, response_blocks_json ON deepseek_code_message_trajectory_requests
WHEN NEW.extra_json IS NOT OLD.extra_json
  OR NEW.provider_reasoning_json IS NOT OLD.provider_reasoning_json
  OR NEW.response_blocks_json IS NOT OLD.response_blocks_json BEGIN
    UPDATE deepseek_code_projection_state
    SET transcript_bytes = transcript_bytes
        + (length(CAST(NEW.extra_json AS BLOB))
           + coalesce(length(CAST(NEW.provider_reasoning_json AS BLOB)), 0)
           + coalesce(length(CAST(NEW.response_blocks_json AS BLOB)), 0))
        - (length(CAST(OLD.extra_json AS BLOB))
           + coalesce(length(CAST(OLD.provider_reasoning_json AS BLOB)), 0)
           + coalesce(length(CAST(OLD.response_blocks_json AS BLOB)), 0));
END;

INSERT INTO deepseek_code_compaction_state(singleton) VALUES(1);
INSERT INTO deepseek_code_projection_state VALUES(1, 0, NULL, NULL, 1, NULL, 0, 0, 0, 0);
