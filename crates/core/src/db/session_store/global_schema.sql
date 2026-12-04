-- Unified Global Database Schema (v18, all tables prefixed with deepseek_code_)

CREATE TABLE deepseek_code_always_allow_rules (
    id TEXT PRIMARY KEY,
    rule_pattern TEXT NOT NULL,
    rule_type TEXT NOT NULL,
    is_enabled INTEGER DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_background_agents (
    job TEXT PRIMARY KEY,
    parent_incarnation TEXT NOT NULL REFERENCES deepseek_code_conversations(incarnation) ON DELETE CASCADE,
    child_incarnation TEXT NOT NULL REFERENCES deepseek_code_conversations(incarnation) ON DELETE CASCADE,
    agent_type TEXT NOT NULL, description TEXT NOT NULL, started_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_child_owners (
    child_incarnation TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(incarnation) ON DELETE CASCADE,
    parent_incarnation TEXT NOT NULL,
    record TEXT NOT NULL
);

CREATE TABLE deepseek_code_cli_binding_efforts(
    session_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,revision INTEGER NOT NULL,effort TEXT
);

CREATE TABLE deepseek_code_cli_binding_failures(
    session_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,requested TEXT NOT NULL,restored TEXT NOT NULL
);

CREATE TABLE deepseek_code_cli_binding_generations(
    session_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,pending TEXT,legacy_pid INTEGER,target_provider TEXT,target_model TEXT
);

CREATE TABLE deepseek_code_cli_binding_reservations(
    session_id TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,generation INTEGER NOT NULL,
    requester TEXT NOT NULL,effort TEXT,requested TEXT NOT NULL,restored TEXT,PRIMARY KEY(session_id,generation)
);

CREATE TABLE deepseek_code_cli_binding_revisions(
    session_id TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,generation INTEGER NOT NULL,
    previous INTEGER NOT NULL,digest TEXT NOT NULL,options TEXT NOT NULL,PRIMARY KEY(session_id,generation)
);

CREATE TABLE deepseek_code_conversation_binding_generations (
    conversation_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL
);

CREATE TABLE deepseek_code_conversation_edit_decisions (
    incarnation TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(incarnation) ON DELETE CASCADE,
    operation TEXT NOT NULL
);

CREATE TABLE deepseek_code_conversation_private_workspace_bindings (
    child_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    -- Retain an invalid binding after parent deletion: never silently redirect a child.
    parent_id TEXT NOT NULL, parent_incarnation TEXT NOT NULL,
    CHECK(child_id <> parent_id)
);

CREATE TABLE deepseek_code_conversation_worktree_backends (
    conversation_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversation_worktrees(conversation_id) ON DELETE CASCADE,
    backend TEXT NOT NULL CHECK (backend = 'hook'),
    metadata TEXT NOT NULL
);

CREATE TABLE deepseek_code_conversation_worktrees (
    conversation_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    source_path TEXT NOT NULL,
    repo_path TEXT NOT NULL,
    path TEXT NOT NULL,
    branch TEXT NOT NULL
);

CREATE TABLE deepseek_code_conversations (
    id TEXT PRIMARY KEY NOT NULL,
    storage_key TEXT NOT NULL UNIQUE, incarnation TEXT NOT NULL UNIQUE,
    title TEXT, model TEXT, provider TEXT, workspace_path TEXT,
    project_id TEXT REFERENCES deepseek_code_projects(id) ON DELETE SET NULL,
    workspace_mode TEXT NOT NULL CHECK(workspace_mode IN ('chat','work','study','code')),
    research_mode INTEGER NOT NULL DEFAULT 0, pinned INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0, metadata_revision INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    message_count INTEGER NOT NULL, content_revision INTEGER NOT NULL,
    last_turn_status TEXT, first_prompt TEXT, latest_prompt TEXT,
    git_branch TEXT, transcript_bytes INTEGER NOT NULL
, request_count INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0, total_tokens INTEGER NOT NULL DEFAULT 0);

CREATE TABLE deepseek_code_desktop_queue_context(session_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,request_json TEXT NOT NULL);

CREATE TABLE deepseek_code_execution_workspace_paths (
    incarnation TEXT NOT NULL REFERENCES deepseek_code_conversations(incarnation) ON DELETE CASCADE,
    path_key TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (incarnation, path_key)
) WITHOUT ROWID;

CREATE TABLE deepseek_code_feishu_chat_mappings (
    chat_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    last_active_at TEXT NOT NULL,
    message_count INTEGER DEFAULT 0,
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_global_settings(domain TEXT NOT NULL, name TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY(domain,name));

CREATE TABLE deepseek_code_h5_access_tokens (
    id TEXT PRIMARY KEY,
    token TEXT NOT NULL UNIQUE,
    conversation_id TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    is_revoked INTEGER DEFAULT 0,
    created_at TEXT NOT NULL,
    used_at TEXT,
    FOREIGN KEY (conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_im_configs (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL UNIQUE,
    config_json TEXT NOT NULL,
    connection_type TEXT NOT NULL DEFAULT 'webhook' CHECK(connection_type IN ('webhook', 'websocket', 'polling')),
    status TEXT NOT NULL DEFAULT 'disconnected',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_im_connections (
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

CREATE TABLE deepseek_code_im_error_logs (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    error_type TEXT NOT NULL,
    error_message TEXT,
    stack_trace TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_im_message_stats (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    date TEXT NOT NULL,
    message_count INTEGER DEFAULT 0,
    user_count INTEGER DEFAULT 0,
    avg_response_time REAL DEFAULT 0.0,
    created_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_im_session_messages (
    id TEXT PRIMARY KEY,
    session_key TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    message_type TEXT NOT NULL,
    timestamp TEXT NOT NULL,
    raw_data TEXT,
    FOREIGN KEY (session_key) REFERENCES deepseek_code_im_sessions(session_key) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_im_sessions (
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

CREATE TABLE deepseek_code_im_user_permissions (
    id TEXT PRIMARY KEY,
    platform TEXT NOT NULL,
    user_id TEXT NOT NULL,
    permission_mode TEXT NOT NULL DEFAULT 'allow' CHECK(permission_mode IN ('allow', 'deny', 'open', 'whitelist', 'pairing')),
    is_allowed INTEGER DEFAULT 1,
    paired_code TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_import_members(storage_key TEXT PRIMARY KEY, batch TEXT NOT NULL,
 operation TEXT NOT NULL UNIQUE, digest TEXT NOT NULL, abort_reason TEXT);

CREATE TABLE deepseek_code_installed_plugins(id TEXT PRIMARY KEY, bundle TEXT NOT NULL, source TEXT NOT NULL, enabled INTEGER NOT NULL);

CREATE TABLE deepseek_code_legacy_magic_imports(path TEXT PRIMARY KEY,payload TEXT NOT NULL,document_id TEXT NOT NULL,FOREIGN KEY(document_id) REFERENCES deepseek_code_magic_documents(id) ON DELETE CASCADE);

CREATE TABLE deepseek_code_legacy_session_imports(id TEXT PRIMARY KEY, digest TEXT NOT NULL, project_id TEXT NOT NULL, incarnation TEXT NOT NULL);

CREATE TABLE deepseek_code_lifecycle (
    operation TEXT PRIMARY KEY NOT NULL, store_uuid TEXT NOT NULL REFERENCES deepseek_code_store_identity(store_uuid),
    id TEXT NOT NULL, storage_key TEXT NOT NULL, incarnation TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('create','delete')),
    metadata TEXT, quarantine_reason TEXT
);

CREATE TABLE deepseek_code_magic_auto_inputs(document_id TEXT PRIMARY KEY,input TEXT NOT NULL,FOREIGN KEY(document_id) REFERENCES deepseek_code_magic_documents(id) ON DELETE CASCADE);

CREATE TABLE deepseek_code_magic_documents(
id TEXT PRIMARY KEY, root TEXT NOT NULL, path TEXT NOT NULL UNIQUE, title TEXT NOT NULL,
auto_update INTEGER NOT NULL DEFAULT 0, updated_at TEXT, update_count INTEGER NOT NULL DEFAULT 0);

CREATE TABLE deepseek_code_magic_previews(
id TEXT PRIMARY KEY, document_id TEXT NOT NULL, original TEXT NOT NULL, proposed TEXT NOT NULL,
created_at TEXT NOT NULL, FOREIGN KEY(document_id) REFERENCES deepseek_code_magic_documents(id) ON DELETE CASCADE);

CREATE TABLE deepseek_code_mcp_hosts(id TEXT PRIMARY KEY,pid INTEGER NOT NULL,expires_at INTEGER NOT NULL,servers TEXT NOT NULL);

CREATE TABLE deepseek_code_mcp_requests(id TEXT PRIMARY KEY,host TEXT NOT NULL,server TEXT NOT NULL,expires_at INTEGER NOT NULL,state TEXT NOT NULL,error TEXT);

CREATE TABLE deepseek_code_parked_sessions (
    parent_incarnation TEXT NOT NULL REFERENCES deepseek_code_conversations(incarnation) ON DELETE CASCADE,
    child_incarnation TEXT NOT NULL REFERENCES deepseek_code_conversations(incarnation) ON DELETE CASCADE,
    initial_worker_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(parent_incarnation,child_incarnation)
);

CREATE TABLE deepseek_code_project_files (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    file_name TEXT,
    file_path TEXT,
    file_size INTEGER,
    mime_type TEXT,
    FOREIGN KEY (project_id) REFERENCES deepseek_code_projects(id) ON DELETE CASCADE
);

CREATE TABLE deepseek_code_project_folders (
    project_id TEXT NOT NULL REFERENCES deepseek_code_projects(id) ON DELETE CASCADE,
    path TEXT NOT NULL, trusted INTEGER NOT NULL DEFAULT 0, sort_order INTEGER NOT NULL,
    PRIMARY KEY(project_id, path)
);

CREATE TABLE deepseek_code_projects (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT, instructions TEXT,
    workspace_path TEXT, is_archived INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_sa_approvals (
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

CREATE TABLE deepseek_code_sa_coder_history (
    task_id TEXT NOT NULL REFERENCES deepseek_code_sa_tasks(task_id) ON DELETE CASCADE,
    session_id TEXT NOT NULL, incarnation TEXT NOT NULL,
    PRIMARY KEY(task_id,session_id,incarnation)
);

CREATE TABLE deepseek_code_sa_completion_evidence(
    event_id TEXT NOT NULL REFERENCES deepseek_code_sa_events(event_id) ON DELETE CASCADE,
    session_id TEXT NOT NULL,incarnation TEXT NOT NULL,content_revision INTEGER NOT NULL,
    PRIMARY KEY(event_id,session_id)
);

CREATE TABLE deepseek_code_sa_delivery_attempts (
    task_id TEXT NOT NULL,
    content_fingerprint TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(task_id, content_fingerprint)
);

CREATE TABLE deepseek_code_sa_delivery_dispatches (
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

CREATE TABLE deepseek_code_sa_delivery_plans (
    operation_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    spec_version INTEGER NOT NULL,
    review_round INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    plan_json TEXT NOT NULL
);

CREATE TABLE deepseek_code_sa_events (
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

CREATE TABLE deepseek_code_sa_locks (
    lock_key TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    owner_operation_id TEXT NOT NULL,
    acquired_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_sa_member_sessions(
    task_id TEXT NOT NULL REFERENCES deepseek_code_sa_tasks(task_id) ON DELETE CASCADE, role TEXT NOT NULL,
    session_id TEXT NOT NULL,incarnation TEXT NOT NULL,PRIMARY KEY(task_id,role)
);

CREATE TABLE deepseek_code_sa_non_git_targets (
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

CREATE TABLE deepseek_code_sa_operations (
    operation_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    task_id TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE deepseek_code_sa_reports (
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

CREATE TABLE deepseek_code_sa_repository_delivery_observations (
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

CREATE TABLE deepseek_code_sa_repository_dispatches (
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

CREATE TABLE deepseek_code_sa_task_repos (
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

CREATE TABLE deepseek_code_sa_tasks (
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

CREATE TABLE deepseek_code_scheduled_tasks (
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

CREATE TABLE deepseek_code_service_leases(
    name TEXT PRIMARY KEY,owner TEXT NOT NULL,pid INTEGER NOT NULL,expires_at INTEGER NOT NULL,
    stop_requested INTEGER NOT NULL DEFAULT 0,state TEXT NOT NULL,error TEXT,completed INTEGER NOT NULL DEFAULT 0);

CREATE TABLE deepseek_code_session_execution_parents(
    child_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    parent_id TEXT NOT NULL, parent_incarnation TEXT NOT NULL, CHECK(child_id<>parent_id)
);

CREATE TABLE deepseek_code_session_inbox (
    id TEXT PRIMARY KEY, sender TEXT NOT NULL, sender_incarnation TEXT NOT NULL,
    recipient TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE, project_source TEXT NOT NULL,
    payload TEXT NOT NULL, size INTEGER NOT NULL, created_at TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued', generation INTEGER,
    read INTEGER NOT NULL DEFAULT 0, blocked_reason TEXT, committed_at TEXT
, recipient_source TEXT, notified INTEGER NOT NULL DEFAULT 0, notice_sender TEXT, notice_state TEXT, notice_title TEXT);

-- Send-time TUI label belongs to the sender transcript even if the recipient is removed.
CREATE TABLE deepseek_code_transcript_recipients (
    message_id TEXT NOT NULL,
    sender TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    PRIMARY KEY (sender, message_id)
);

CREATE TABLE deepseek_code_session_inbox_consumers(session_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,generation INTEGER NOT NULL);

CREATE TABLE deepseek_code_session_inbox_operations(sender TEXT NOT NULL, operation_id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES deepseek_code_session_inbox(id) ON DELETE CASCADE);

CREATE TABLE deepseek_code_session_input_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE,
    request_id TEXT NOT NULL, admission_digest TEXT NOT NULL, payload TEXT NOT NULL, mode TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1, state TEXT NOT NULL DEFAULT 'queued', delivery_id TEXT NOT NULL UNIQUE,
    target TEXT, prompt_origin TEXT NOT NULL DEFAULT 'legacy_queue', UNIQUE(session_id,request_id)
);

CREATE TABLE deepseek_code_session_input_queue_control(session_id TEXT PRIMARY KEY REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE, paused INTEGER NOT NULL);

CREATE TABLE deepseek_code_store_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    store_uuid TEXT NOT NULL UNIQUE
);

CREATE TABLE deepseek_code_sync_publications(
    id TEXT NOT NULL,digest TEXT NOT NULL,incarnation TEXT NOT NULL,PRIMARY KEY(id,digest)
);

CREATE TABLE deepseek_code_task_runs (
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

CREATE TABLE deepseek_code_team_bindings(team TEXT PRIMARY KEY,endpoint TEXT NOT NULL);

CREATE TABLE deepseek_code_team_conflicts(
    team TEXT NOT NULL,id TEXT NOT NULL,remote TEXT NOT NULL,PRIMARY KEY(team,id));

CREATE TABLE deepseek_code_team_cursors(team TEXT PRIMARY KEY,cursor INTEGER NOT NULL DEFAULT 0);

CREATE TABLE deepseek_code_team_import_sources(team TEXT NOT NULL,id TEXT NOT NULL,source TEXT NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(team,id));

CREATE TABLE deepseek_code_team_memories(
    team TEXT NOT NULL,id TEXT NOT NULL,title TEXT NOT NULL,content TEXT NOT NULL,tags TEXT NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0,revision INTEGER NOT NULL DEFAULT 0,dirty INTEGER NOT NULL DEFAULT 1,
    mutation TEXT NOT NULL,PRIMARY KEY(team,id));

CREATE INDEX background_agent_child ON deepseek_code_background_agents(child_incarnation,started_at);

CREATE INDEX directory_activity ON deepseek_code_conversations(archived, updated_at DESC, id);

CREATE INDEX directory_order ON deepseek_code_conversations(updated_at DESC,id);

CREATE INDEX directory_project_order ON deepseek_code_conversations(project_id,updated_at DESC,id);

CREATE INDEX execution_workspace_by_path ON deepseek_code_execution_workspace_paths(path_key);

CREATE INDEX idx_h5_tokens_conversation ON deepseek_code_h5_access_tokens(conversation_id);

CREATE INDEX idx_h5_tokens_expires ON deepseek_code_h5_access_tokens(expires_at);

CREATE INDEX idx_im_configs_connection_type ON deepseek_code_im_configs(connection_type);

CREATE INDEX idx_im_configs_platform ON deepseek_code_im_configs(platform);

CREATE INDEX idx_im_configs_status ON deepseek_code_im_configs(status);

CREATE INDEX idx_im_connections_platform ON deepseek_code_im_connections(platform);

CREATE INDEX idx_im_connections_status ON deepseek_code_im_connections(status);

CREATE INDEX idx_im_connections_type ON deepseek_code_im_connections(connection_type);

CREATE INDEX idx_im_error_logs_created_at ON deepseek_code_im_error_logs(created_at);

CREATE INDEX idx_im_error_logs_error_type ON deepseek_code_im_error_logs(error_type);

CREATE INDEX idx_im_error_logs_platform ON deepseek_code_im_error_logs(platform);

CREATE INDEX idx_im_message_stats_date ON deepseek_code_im_message_stats(date);

CREATE INDEX idx_im_message_stats_platform_date ON deepseek_code_im_message_stats(platform, date);

CREATE INDEX idx_im_session_messages_session ON deepseek_code_im_session_messages(session_key);

CREATE INDEX idx_im_session_messages_timestamp ON deepseek_code_im_session_messages(timestamp);

CREATE INDEX idx_im_sessions_chat ON deepseek_code_im_sessions(chat_id);

CREATE INDEX idx_im_sessions_platform ON deepseek_code_im_sessions(platform);

CREATE INDEX idx_im_sessions_user ON deepseek_code_im_sessions(user_id);

CREATE INDEX idx_im_user_permissions_paired_code ON deepseek_code_im_user_permissions(paired_code);

CREATE INDEX idx_im_user_permissions_platform_user ON deepseek_code_im_user_permissions(platform, user_id);

CREATE INDEX idx_im_user_permissions_user_id ON deepseek_code_im_user_permissions(user_id);

CREATE INDEX idx_project_files_project_id ON deepseek_code_project_files(project_id);

CREATE INDEX idx_sa_approvals_task ON deepseek_code_sa_approvals(task_id, status);

CREATE INDEX idx_sa_delivery_plans_task ON deepseek_code_sa_delivery_plans(task_id, spec_version, review_round);

CREATE INDEX idx_sa_events_task_sequence ON deepseek_code_sa_events(task_id, sequence);

CREATE INDEX idx_sa_reports_task ON deepseek_code_sa_reports(task_id, kind, spec_version, round);

CREATE INDEX idx_sa_tasks_router ON deepseek_code_sa_tasks(router_session_id, updated_at);

CREATE INDEX idx_sa_tasks_status ON deepseek_code_sa_tasks(status);

CREATE INDEX idx_scheduled_tasks_enabled ON deepseek_code_scheduled_tasks(is_enabled);

CREATE INDEX idx_scheduled_tasks_next_run ON deepseek_code_scheduled_tasks(next_run_at);

CREATE INDEX idx_task_runs_started_at ON deepseek_code_task_runs(started_at);

CREATE INDEX idx_task_runs_task_id ON deepseek_code_task_runs(task_id);

CREATE INDEX import_batch ON deepseek_code_import_members(batch);

CREATE INDEX inbox_fifo ON deepseek_code_session_inbox(recipient,state,created_at);

CREATE INDEX inbox_notices ON deepseek_code_session_inbox(recipient) WHERE notified=0;

CREATE UNIQUE INDEX lifecycle_pending ON deepseek_code_lifecycle(storage_key) WHERE quarantine_reason IS NULL;

CREATE INDEX parked_sessions_child ON deepseek_code_parked_sessions(child_incarnation);

CREATE INDEX queue_fifo ON deepseek_code_session_input_queue(session_id,state,mode,id);

CREATE INDEX sa_member_directory ON deepseek_code_sa_member_sessions(session_id,incarnation,task_id);

CREATE TRIGGER conversation_binding_changed AFTER UPDATE OF model, provider ON deepseek_code_conversations
WHEN NEW.model IS NOT OLD.model OR NEW.provider IS NOT OLD.provider
BEGIN
    INSERT INTO deepseek_code_conversation_binding_generations VALUES (NEW.id, 1)
    ON CONFLICT(conversation_id) DO UPDATE SET generation = generation + 1;
END;

CREATE TRIGGER directory_binding_revision AFTER UPDATE OF model,provider ON deepseek_code_conversations
WHEN NEW.model IS NOT OLD.model OR NEW.provider IS NOT OLD.provider BEGIN
    UPDATE deepseek_code_conversations SET metadata_revision=metadata_revision+1 WHERE id=NEW.id;
END;

CREATE TRIGGER sa_bind_coder AFTER UPDATE OF coder_session_id ON deepseek_code_sa_tasks
WHEN NEW.coder_session_id IS NOT OLD.coder_session_id BEGIN
    DELETE FROM deepseek_code_sa_member_sessions WHERE task_id=NEW.task_id AND role='coder';
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'coder',id,incarnation FROM deepseek_code_conversations WHERE id=NEW.coder_session_id;
END;

CREATE TRIGGER sa_bind_reviewer AFTER UPDATE OF reviewer_session_id ON deepseek_code_sa_tasks
WHEN NEW.reviewer_session_id IS NOT OLD.reviewer_session_id BEGIN
    DELETE FROM deepseek_code_sa_member_sessions WHERE task_id=NEW.task_id AND role='reviewer';
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'reviewer',id,incarnation FROM deepseek_code_conversations WHERE id=NEW.reviewer_session_id;
END;

CREATE TRIGGER sa_bind_tester AFTER UPDATE OF tester_session_id ON deepseek_code_sa_tasks
WHEN NEW.tester_session_id IS NOT OLD.tester_session_id BEGIN
    DELETE FROM deepseek_code_sa_member_sessions WHERE task_id=NEW.task_id AND role='tester';
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'tester',id,incarnation FROM deepseek_code_conversations WHERE id=NEW.tester_session_id;
END;

CREATE TRIGGER sa_bind_router AFTER INSERT ON deepseek_code_sa_tasks BEGIN
    INSERT INTO deepseek_code_sa_member_sessions SELECT NEW.task_id,'router',id,incarnation
        FROM deepseek_code_conversations WHERE id=NEW.router_session_id;
END;

CREATE TRIGGER sa_record_coder AFTER INSERT ON deepseek_code_sa_member_sessions WHEN NEW.role='coder' BEGIN
    INSERT OR IGNORE INTO deepseek_code_sa_coder_history VALUES(NEW.task_id,NEW.session_id,NEW.incarnation);
END;
