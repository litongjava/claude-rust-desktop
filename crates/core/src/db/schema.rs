// Unified single-database schema (all tables prefixed with deepseek_code_).
pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_always_allow_rules (
    id TEXT PRIMARY KEY,
    rule_pattern TEXT NOT NULL,
    rule_type TEXT NOT NULL,
    is_enabled INTEGER DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_attachments (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    file_name TEXT,
    file_type TEXT,
    mime_type TEXT,
    file_size INTEGER,
    source TEXT,
    FOREIGN KEY (message_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_code_diffs (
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
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    FOREIGN KEY (message_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_conversation_binding_generations (
    conversation_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_conversation_private_workspace_bindings (
    child_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    -- Retain an invalid binding after parent deletion: never silently redirect a child.
    parent_id TEXT NOT NULL,
    CHECK(child_id <> parent_id)
);

CREATE TABLE IF NOT EXISTS deepseek_code_conversation_worktree_backends (
    conversation_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversation_worktrees(conversation_id) ON DELETE CASCADE,
    backend TEXT NOT NULL CHECK (backend = 'hook'),
    metadata TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_conversation_worktrees (
    conversation_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    source_path TEXT NOT NULL,
    repo_path TEXT NOT NULL,
    path TEXT NOT NULL,
    branch TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_conversations (
    id TEXT PRIMARY KEY,
    incarnation TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    title TEXT,
    model TEXT,
    provider TEXT,
    workspace_path TEXT,
    project_id TEXT,
    workspace_mode TEXT NOT NULL DEFAULT 'chat' CHECK (workspace_mode IN ('chat', 'work', 'study', 'code')),
    research_mode INTEGER DEFAULT 0,
    pinned INTEGER DEFAULT 0,
    archived INTEGER DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    message_count INTEGER DEFAULT 0
);

CREATE TABLE IF NOT EXISTS deepseek_code_execution_turns (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    source_turn_id TEXT,
    started_at TEXT NOT NULL,
    ended_at TEXT,
    elapsed_ms INTEGER CHECK(elapsed_ms IS NULL OR elapsed_ms >= 0),
    status TEXT NOT NULL CHECK(status IN ('running','completed','failed','cancelled')),
    UNIQUE(conversation_id, source_turn_id),
    CHECK(status <> 'running' OR (ended_at IS NULL AND elapsed_ms IS NULL))
);

CREATE TABLE IF NOT EXISTS deepseek_code_feishu_chat_mappings (
    chat_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    last_active_at TEXT NOT NULL,
    message_count INTEGER DEFAULT 0,
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_h5_access_tokens (
    id TEXT PRIMARY KEY,
    token TEXT NOT NULL UNIQUE,
    conversation_id TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    is_revoked INTEGER DEFAULT 0,
    created_at TEXT NOT NULL,
    used_at TEXT,
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_im_configs (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL UNIQUE,
    config_json TEXT NOT NULL,
    connection_type TEXT NOT NULL DEFAULT 'webhook' CHECK(connection_type IN ('webhook', 'websocket', 'polling')),
    status TEXT NOT NULL DEFAULT 'disconnected',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_im_connections (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    connection_type TEXT NOT NULL DEFAULT 'websocket' CHECK(connection_type IN ('websocket', 'polling')),
    app_id TEXT,
    app_secret TEXT,
    bot_token TEXT,
    status TEXT NOT NULL DEFAULT 'disconnected',
    ws_url TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_im_error_logs (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    error_type TEXT NOT NULL,
    error_message TEXT,
    stack_trace TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_im_message_stats (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    date TEXT NOT NULL,
    message_count INTEGER DEFAULT 0,
    user_count INTEGER DEFAULT 0,
    avg_response_time REAL DEFAULT 0.0,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_im_sessions (
    session_key TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    user_id TEXT NOT NULL,
    chat_id TEXT,
    thread_id TEXT,
    conversation_context TEXT,
    last_message_content TEXT,
    last_message_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT,
    message_count INTEGER DEFAULT 0,
    metadata TEXT
);

CREATE TABLE IF NOT EXISTS deepseek_code_im_user_permissions (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    user_id TEXT NOT NULL,
    permission_mode TEXT NOT NULL DEFAULT 'allow' CHECK(permission_mode IN ('allow', 'deny')),
    is_allowed INTEGER DEFAULT 1,
    paired_code TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_mcp_tool_outputs (
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    tool_use_id TEXT NOT NULL,
    content_json TEXT NOT NULL,
    model_content_json TEXT,
    metadata_json TEXT NOT NULL,
    display_text TEXT NOT NULL,
    is_error INTEGER NOT NULL,
    PRIMARY KEY (conversation_id, tool_use_id)
);

CREATE TABLE IF NOT EXISTS deepseek_code_message_trajectory_requests (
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

CREATE TABLE IF NOT EXISTS deepseek_code_message_turns (
    message_id TEXT PRIMARY KEY REFERENCES deepseek_code_messages(id) ON DELETE CASCADE,
    turn_id TEXT NOT NULL REFERENCES deepseek_code_execution_turns(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_message_user_content (
    message_id TEXT PRIMARY KEY REFERENCES deepseek_code_messages(id) ON DELETE CASCADE,
    content_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    thinking TEXT,
    created_at TEXT NOT NULL,
    is_compact_boundary INTEGER DEFAULT 0,
    sort_order INTEGER NOT NULL,
    model_content TEXT,
    model_recovery TEXT,
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_model_requests (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES deepseek_code_messages(id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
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

CREATE TABLE IF NOT EXISTS deepseek_code_permission_approvals (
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
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    FOREIGN KEY (message_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_project_files (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    file_name TEXT,
    file_path TEXT,
    file_size INTEGER,
    mime_type TEXT,
    FOREIGN KEY (project_id) REFERENCES deepseek_code_projects(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_project_folders (
    project_id TEXT NOT NULL REFERENCES deepseek_code_projects(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    trusted INTEGER NOT NULL DEFAULT 0,
    sort_order INTEGER NOT NULL,
    PRIMARY KEY (project_id, path)
);

CREATE TABLE IF NOT EXISTS deepseek_code_projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT,
    instructions TEXT,
    workspace_path TEXT,
    is_archived INTEGER DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_request_blobs (
    hash TEXT PRIMARY KEY,
    body TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_approvals (
    approval_id TEXT PRIMARY KEY,
    operation_id TEXT NOT NULL UNIQUE,
    task_id TEXT NOT NULL,
    pair_id TEXT NOT NULL,
    source_session_id TEXT NOT NULL,
    parent_session_id TEXT NOT NULL,
    request_type TEXT NOT NULL,
    request_json TEXT NOT NULL,
    task_spec_version INTEGER NOT NULL,
    permission_policy_version INTEGER NOT NULL,
    status TEXT NOT NULL,
    answer_json TEXT,
    created_at TEXT NOT NULL,
    resolved_at TEXT
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_delivery_attempts (
    task_id TEXT NOT NULL,
    content_fingerprint TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(task_id, content_fingerprint)
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_delivery_dispatches (
    task_id TEXT NOT NULL,
    plan_operation_id TEXT NOT NULL,
    spec_version INTEGER NOT NULL,
    review_round INTEGER NOT NULL,
    coder_session_id TEXT NOT NULL,
    purpose TEXT NOT NULL,
    job_id TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY(task_id, plan_operation_id)
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_delivery_plans (
    operation_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    spec_version INTEGER NOT NULL,
    review_round INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    plan_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_events (
    event_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    pair_id TEXT NOT NULL,
    session_id TEXT,
    run_id TEXT,
    sequence INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    causation_id TEXT,
    operation_id TEXT NOT NULL UNIQUE,
    timestamp TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    processed INTEGER NOT NULL DEFAULT 0,
    spec_version INTEGER NOT NULL DEFAULT 1,
    review_round INTEGER NOT NULL DEFAULT 0,
    UNIQUE(task_id, sequence)
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_locks (
    lock_key TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    owner_operation_id TEXT NOT NULL,
    acquired_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_non_git_targets (
    task_id TEXT NOT NULL,
    path TEXT NOT NULL,
    snapshot_dir TEXT NOT NULL,
    snapshot_manifest_json TEXT NOT NULL,
    diff_ref TEXT,
    status TEXT NOT NULL DEFAULT 'PREPARED',
    lock_key TEXT NOT NULL,
    submission_json TEXT,
    PRIMARY KEY(task_id, path)
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_operations (
    operation_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    task_id TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_reports (
    report_id TEXT PRIMARY KEY,
    operation_id TEXT NOT NULL UNIQUE,
    task_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    spec_version INTEGER NOT NULL,
    round INTEGER NOT NULL DEFAULT 0,
    body_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    invalidated INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_repository_delivery_observations (
    task_id TEXT NOT NULL,
    plan_operation_id TEXT NOT NULL,
    repository_id TEXT NOT NULL,
    spec_version INTEGER NOT NULL,
    review_round INTEGER NOT NULL,
    coder_session_id TEXT NOT NULL,
    old_oid TEXT NOT NULL,
    new_oid TEXT NOT NULL,
    target_ref TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    observed_at TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'unknown',
    PRIMARY KEY(task_id, plan_operation_id, repository_id)
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_repository_dispatches (
    task_id TEXT NOT NULL,
    plan_operation_id TEXT NOT NULL,
    repository_id TEXT NOT NULL,
    spec_version INTEGER NOT NULL,
    review_round INTEGER NOT NULL,
    coder_session_id TEXT NOT NULL,
    purpose TEXT NOT NULL,
    old_oid TEXT NOT NULL,
    new_oid TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    job_id TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY(task_id, plan_operation_id, repository_id)
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_task_repos (
    task_id TEXT NOT NULL,
    repository_id TEXT NOT NULL,
    repo_root TEXT NOT NULL,
    git_common_dir TEXT NOT NULL,
    target_path TEXT NOT NULL,
    target_branch TEXT NOT NULL,
    task_branch TEXT NOT NULL,
    worktree_path TEXT NOT NULL,
    working_path TEXT NOT NULL,
    base_commit TEXT NOT NULL,
    submitted_commit TEXT,
    reviewed_commit TEXT,
    integrated_commit TEXT,
    integration_status TEXT NOT NULL DEFAULT 'PENDING',
    verification_status TEXT NOT NULL DEFAULT 'PENDING',
    source_state_json TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY(task_id, repository_id)
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_tasks (
    task_id TEXT PRIMARY KEY,
    router_session_id TEXT NOT NULL,
    pair_id TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    spec_json TEXT NOT NULL,
    spec_version INTEGER NOT NULL DEFAULT 1,
    phase TEXT NOT NULL,
    status TEXT NOT NULL,
    review_round INTEGER NOT NULL DEFAULT 0,
    parent_task_id TEXT,
    depends_on_json TEXT NOT NULL DEFAULT '[]',
    coder_session_id TEXT,
    coder_previous_json TEXT NOT NULL DEFAULT '[]',
    coder_agent_status TEXT NOT NULL DEFAULT 'IDLE',
    reviewer_session_id TEXT,
    reviewer_agent_status TEXT NOT NULL DEFAULT 'IDLE',
    tester_session_id TEXT,
    tester_agent_status TEXT NOT NULL DEFAULT 'IDLE',
    cleanup_status TEXT NOT NULL DEFAULT 'NOT_STARTED',
    permission_policy_version INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_sa_member_sessions (
    task_id TEXT NOT NULL REFERENCES deepseek_code_sa_tasks(task_id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    session_id TEXT NOT NULL,
    incarnation TEXT NOT NULL,
    PRIMARY KEY(task_id, role)
);

CREATE INDEX IF NOT EXISTS sa_member_directory ON deepseek_code_sa_member_sessions(session_id, incarnation, task_id);

CREATE TRIGGER IF NOT EXISTS sa_bind_coder AFTER UPDATE OF coder_session_id ON deepseek_code_sa_tasks
WHEN NEW.coder_session_id IS NOT OLD.coder_session_id BEGIN
    DELETE FROM deepseek_code_sa_member_sessions WHERE task_id=NEW.task_id AND role='coder';
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'coder',id,incarnation FROM deepseek_code_conversations WHERE id=NEW.coder_session_id;
END;

CREATE TRIGGER IF NOT EXISTS sa_bind_reviewer AFTER UPDATE OF reviewer_session_id ON deepseek_code_sa_tasks
WHEN NEW.reviewer_session_id IS NOT OLD.reviewer_session_id BEGIN
    DELETE FROM deepseek_code_sa_member_sessions WHERE task_id=NEW.task_id AND role='reviewer';
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'reviewer',id,incarnation FROM deepseek_code_conversations WHERE id=NEW.reviewer_session_id;
END;

CREATE TRIGGER IF NOT EXISTS sa_bind_router AFTER INSERT ON deepseek_code_sa_tasks BEGIN
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'router',id,incarnation
        FROM deepseek_code_conversations WHERE id=NEW.router_session_id;
END;

CREATE TRIGGER IF NOT EXISTS sa_bind_tester AFTER UPDATE OF tester_session_id ON deepseek_code_sa_tasks
WHEN NEW.tester_session_id IS NOT OLD.tester_session_id BEGIN
    DELETE FROM deepseek_code_sa_member_sessions WHERE task_id=NEW.task_id AND role='tester';
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'tester',id,incarnation FROM deepseek_code_conversations WHERE id=NEW.tester_session_id;
END;

CREATE TABLE IF NOT EXISTS deepseek_code_scheduled_tasks (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT,
    cron_expression TEXT NOT NULL,
    task_type TEXT NOT NULL,
    task_config TEXT NOT NULL,
    conversation_id TEXT,
    is_enabled INTEGER DEFAULT 1,
    last_run_at TEXT,
    last_run_status TEXT,
    last_run_output TEXT,
    next_run_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_session_input_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_session_permission_authority (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    source TEXT NOT NULL CHECK (source IN ('user', 'approved_plan')),
    origin_id TEXT NOT NULL,
    content_json TEXT NOT NULL,
    UNIQUE(conversation_id, origin_id)
);

CREATE TABLE IF NOT EXISTS deepseek_code_task_runs (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    status TEXT NOT NULL DEFAULT 'running',
    output TEXT,
    error_message TEXT,
    duration_ms INTEGER,
    FOREIGN KEY (task_id) REFERENCES deepseek_code_scheduled_tasks(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_tool_call_notes (
    tool_call_id TEXT PRIMARY KEY REFERENCES deepseek_code_tool_calls(id) ON DELETE CASCADE,
    note TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS deepseek_code_tool_call_origins (
    tool_call_id TEXT PRIMARY KEY REFERENCES deepseek_code_tool_calls(id) ON DELETE CASCADE,
    parent_tool_call_id TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    origin TEXT NOT NULL DEFAULT 'toolscript'
);

CREATE TABLE IF NOT EXISTS deepseek_code_tool_call_timings (
    tool_call_id TEXT PRIMARY KEY REFERENCES deepseek_code_tool_calls(id) ON DELETE CASCADE,
    duration_ms INTEGER NOT NULL CHECK(duration_ms >= 0)
);

CREATE TABLE IF NOT EXISTS deepseek_code_tool_calls (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    name TEXT NOT NULL,
    input TEXT,
    output TEXT,
    is_error INTEGER DEFAULT 0,
    sort_order INTEGER NOT NULL,
    model_checked INTEGER NOT NULL DEFAULT 0,
    model_output TEXT,
    model_preview TEXT,
    model_recovery TEXT,
    model_search TEXT,
    request_id TEXT REFERENCES deepseek_code_model_requests(id) ON DELETE SET NULL,
    provider_call_id TEXT,
    FOREIGN KEY (message_id) REFERENCES deepseek_code_messages(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS deepseek_code_tool_queued_inputs (
    tool_call_id TEXT PRIMARY KEY REFERENCES deepseek_code_tool_calls(id) ON DELETE CASCADE,
    inputs_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_attachments_message_id ON deepseek_code_attachments(message_id);

CREATE INDEX IF NOT EXISTS idx_code_diffs_conversation ON deepseek_code_code_diffs(conversation_id);

CREATE INDEX IF NOT EXISTS idx_code_diffs_status ON deepseek_code_code_diffs(status);

CREATE INDEX IF NOT EXISTS idx_conversations_model ON deepseek_code_conversations(model);

CREATE INDEX IF NOT EXISTS idx_conversations_updated_at ON deepseek_code_conversations(updated_at);

CREATE INDEX IF NOT EXISTS idx_deepseek_code_message_trajectory_requests_request_id
    ON deepseek_code_message_trajectory_requests(request_id);

CREATE INDEX IF NOT EXISTS idx_execution_turns_conversation ON deepseek_code_execution_turns(conversation_id);

CREATE INDEX IF NOT EXISTS idx_h5_tokens_conversation ON deepseek_code_h5_access_tokens(conversation_id);

CREATE INDEX IF NOT EXISTS idx_h5_tokens_expires ON deepseek_code_h5_access_tokens(expires_at);

CREATE INDEX IF NOT EXISTS idx_message_turns_turn ON deepseek_code_message_turns(turn_id);

CREATE INDEX IF NOT EXISTS idx_messages_conversation_id ON deepseek_code_messages(conversation_id);

CREATE INDEX IF NOT EXISTS idx_messages_created_at ON deepseek_code_messages(created_at);

CREATE INDEX IF NOT EXISTS idx_model_requests_conversation ON deepseek_code_model_requests(conversation_id, request_number);

CREATE INDEX IF NOT EXISTS idx_model_requests_message ON deepseek_code_model_requests(message_id);

CREATE INDEX IF NOT EXISTS idx_model_requests_provider_model ON deepseek_code_model_requests(provider_id, model, started_at_ms);

CREATE INDEX IF NOT EXISTS idx_permission_approvals_conversation ON deepseek_code_permission_approvals(conversation_id);

CREATE INDEX IF NOT EXISTS idx_permission_approvals_status ON deepseek_code_permission_approvals(status);

CREATE INDEX IF NOT EXISTS idx_permission_authority_session ON deepseek_code_session_permission_authority(conversation_id, id);

CREATE INDEX IF NOT EXISTS idx_project_files_project_id ON deepseek_code_project_files(project_id);

CREATE INDEX IF NOT EXISTS idx_sa_approvals_task ON deepseek_code_sa_approvals(task_id, status);

CREATE INDEX IF NOT EXISTS idx_sa_delivery_plans_task ON deepseek_code_sa_delivery_plans(task_id, spec_version, review_round);

CREATE INDEX IF NOT EXISTS idx_sa_events_task_sequence ON deepseek_code_sa_events(task_id, sequence);

CREATE INDEX IF NOT EXISTS idx_sa_reports_task ON deepseek_code_sa_reports(task_id, kind, spec_version, round);

CREATE INDEX IF NOT EXISTS idx_sa_tasks_router ON deepseek_code_sa_tasks(router_session_id, updated_at);

CREATE INDEX IF NOT EXISTS idx_sa_tasks_status ON deepseek_code_sa_tasks(status);

CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_enabled ON deepseek_code_scheduled_tasks(is_enabled);

CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_next_run ON deepseek_code_scheduled_tasks(next_run_at);

CREATE INDEX IF NOT EXISTS idx_session_input_queue ON deepseek_code_session_input_queue(session_id, id);

CREATE INDEX IF NOT EXISTS idx_task_runs_started_at ON deepseek_code_task_runs(started_at);

CREATE INDEX IF NOT EXISTS idx_task_runs_task_id ON deepseek_code_task_runs(task_id);

CREATE INDEX IF NOT EXISTS idx_tool_call_origins_parent
    ON deepseek_code_tool_call_origins(parent_tool_call_id);

CREATE INDEX IF NOT EXISTS idx_tool_calls_message_id ON deepseek_code_tool_calls(message_id);

CREATE INDEX IF NOT EXISTS idx_tool_calls_request_id ON deepseek_code_tool_calls(request_id);

CREATE TRIGGER IF NOT EXISTS activity_message_user_content_delete AFTER DELETE ON deepseek_code_message_user_content
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=(SELECT conversation_id FROM deepseek_code_messages WHERE id=OLD.message_id)
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_message_user_content_insert AFTER INSERT ON deepseek_code_message_user_content
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=(SELECT conversation_id FROM deepseek_code_messages
    WHERE id=NEW.message_id)
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_message_user_content_update AFTER UPDATE OF content_json ON deepseek_code_message_user_content
WHEN NEW.content_json IS NOT OLD.content_json
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=(SELECT conversation_id FROM deepseek_code_messages
    WHERE id=NEW.message_id)
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_messages_delete AFTER DELETE ON deepseek_code_messages
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=OLD.conversation_id
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_messages_insert AFTER INSERT ON deepseek_code_messages
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=NEW.conversation_id
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_messages_update AFTER UPDATE OF content,thinking,role,is_compact_boundary ON deepseek_code_messages
WHEN NEW.content IS NOT OLD.content OR NEW.thinking IS NOT OLD.thinking OR NEW.role IS NOT OLD.role OR NEW.is_compact_boundary IS NOT OLD.is_compact_boundary
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=NEW.conversation_id
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_tool_calls_delete AFTER DELETE ON deepseek_code_tool_calls
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=(SELECT conversation_id FROM deepseek_code_messages WHERE id=OLD.message_id)
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_tool_calls_insert AFTER INSERT ON deepseek_code_tool_calls
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=(SELECT conversation_id FROM deepseek_code_messages
    WHERE id=NEW.message_id)
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_tool_calls_update AFTER UPDATE OF name,input,output,is_error ON deepseek_code_tool_calls
WHEN NEW.name IS NOT OLD.name OR NEW.input IS NOT OLD.input OR NEW.output IS NOT OLD.output OR NEW.is_error IS NOT OLD.is_error
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=(SELECT conversation_id FROM deepseek_code_messages
    WHERE id=NEW.message_id)
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS activity_turn_finished AFTER UPDATE OF status,ended_at ON deepseek_code_execution_turns
WHEN NEW.status <> 'running' AND (NEW.status IS NOT OLD.status OR NEW.ended_at IS NOT OLD.ended_at)
BEGIN
    UPDATE deepseek_code_conversations
    SET updated_at=NEW.ended_at
    WHERE id=NEW.conversation_id
      AND julianday(updated_at) < julianday(NEW.ended_at);
    UPDATE deepseek_code_conversations
    SET updated_at=strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')
    WHERE id=NEW.conversation_id
      AND (julianday(updated_at) IS NULL OR julianday(updated_at) < julianday(strftime('%Y-%m-%dT%H:%M:%f000000+00:00','now')));
END;

CREATE TRIGGER IF NOT EXISTS conversation_binding_changed AFTER UPDATE OF model, provider ON deepseek_code_conversations
WHEN NEW.model IS NOT OLD.model OR NEW.provider IS NOT OLD.provider
BEGIN
    INSERT INTO deepseek_code_conversation_binding_generations VALUES (NEW.id, 1)
    ON CONFLICT(conversation_id) DO UPDATE SET generation = generation + 1;
END;
"#;

#[cfg(test)]
#[path = "activity_tests.rs"]
mod activity_tests;
