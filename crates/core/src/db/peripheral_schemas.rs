//! Unified DDL and legacy-table-prefix migration helpers for peripheral SQLite
//! databases (`memory`, `http-grants`, `tools/*`, `team_server`, `services`,
//! `local_coordination`).
//!
//! Every table uses the `deepseek_code_` prefix. Calling
//! [`migrate_prefixed_tables`] before executing the unified `CREATE TABLE IF
//! NOT EXISTS` script transparently upgrades pre-existing unprefixed databases
//! via `ALTER TABLE <old> RENAME TO deepseek_code_<old>`.

use rusqlite::Connection;

/// Prefix applied to all SQLite table names across DeepSeek Code.
pub const TABLE_PREFIX: &str = "deepseek_code_";

/// Renames any legacy unprefixed table in `tables` to `deepseek_code_<table>`
/// when the unprefixed table exists and the prefixed table does not yet exist.
pub fn migrate_prefixed_tables(conn: &Connection, tables: &[&str]) -> rusqlite::Result<()> {
    for &table in tables {
        let prefixed = format!("{TABLE_PREFIX}{table}");
        let old_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [table],
            |r| r.get(0),
        )?;
        if !old_exists {
            continue;
        }
        let new_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [&prefixed],
            |r| r.get(0),
        )?;
        if !new_exists {
            conn.execute_batch(&format!("ALTER TABLE \"{table}\" RENAME TO \"{prefixed}\""))?;
        }
    }
    Ok(())
}

/// Initializes a peripheral SQLite database by migrating any legacy unprefixed
/// tables and then executing its unified `CREATE TABLE IF NOT EXISTS` schema.
pub fn init_peripheral_schema(
    conn: &Connection,
    legacy_tables: &[&str],
    schema_sql: &str,
) -> rusqlite::Result<()> {
    migrate_prefixed_tables(conn, legacy_tables)?;
    conn.execute_batch(schema_sql)
}

pub const MEMORY_LEGACY_TABLES: &[&str] = &[
    "memories",
    "memory_settings",
    "memory_migrations",
    "dream_sources",
    "dream_runs",
];

pub const MEMORY_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_memories (
    id TEXT PRIMARY KEY,
    content TEXT NOT NULL UNIQUE,
    importance REAL NOT NULL,
    created_at TEXT NOT NULL,
    metadata TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_memory_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    config TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_memory_migrations (
    version INTEGER PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS deepseek_code_dream_sources (
    id TEXT PRIMARY KEY,
    snapshot TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_dream_runs (
    id TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    source_count INTEGER NOT NULL,
    summary_id TEXT NOT NULL
);
INSERT OR IGNORE INTO deepseek_code_memory_migrations(version) VALUES(1);
"#;

pub const HTTP_GRANTS_LEGACY_TABLES: &[&str] = &["grants"];

pub const HTTP_GRANTS_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_grants (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    origin TEXT NOT NULL,
    scope TEXT NOT NULL,
    project TEXT NOT NULL,
    session TEXT NOT NULL,
    UNIQUE(origin, scope, project, session)
);
"#;

pub const TASKS_LEGACY_TABLES: &[&str] = &["tasks", "todo"];

pub const TASKS_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_tasks (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_todo (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    body TEXT NOT NULL
);
"#;

pub const PLAN_IMPORT_LEGACY_TABLES: &[&str] = &["tasks", "todo", "import_ids"];

pub const PLAN_IMPORT_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_tasks (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_todo (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_import_ids (
    source_workspace TEXT NOT NULL,
    plan_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    legacy_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    imported_at TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    PRIMARY KEY(source_workspace, plan_key, kind, legacy_id)
);
"#;

pub const COORDINATION_LEGACY_TABLES: &[&str] = &["records", "current_plan"];

pub const COORDINATION_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_records (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(kind, id)
);
CREATE TABLE IF NOT EXISTS deepseek_code_current_plan (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    id TEXT NOT NULL
);
"#;

pub const AGENT_MESSAGES_LEGACY_TABLES: &[&str] = &["messages"];

pub const AGENT_MESSAGES_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_messages (
    id TEXT PRIMARY KEY,
    sender TEXT NOT NULL,
    recipient TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL,
    read INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS messages_recipient ON deepseek_code_messages(recipient, read);
"#;

pub const SCHEDULED_LEGACY_TABLES: &[&str] = &["schedules", "schedule_runs"];

pub const SCHEDULED_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_schedules (
    id TEXT PRIMARY KEY,
    schedule TEXT NOT NULL,
    prompt TEXT NOT NULL,
    description TEXT NOT NULL,
    next_run INTEGER NOT NULL,
    last_run INTEGER,
    state TEXT NOT NULL DEFAULT 'pending',
    output TEXT,
    error TEXT
);
CREATE TABLE IF NOT EXISTS deepseek_code_schedule_runs (
    id TEXT PRIMARY KEY,
    schedule_id TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    state TEXT NOT NULL,
    output TEXT,
    error TEXT
);
"#;

pub const MONITOR_CLAIMS_LEGACY_TABLES: &[&str] = &["monitor_event_claims"];

pub const MONITOR_CLAIMS_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_monitor_event_claims (
    task_id TEXT,
    seq INTEGER,
    PRIMARY KEY(task_id, seq)
);
"#;

pub const SHELL_NOTIFICATION_CLAIMS_LEGACY_TABLES: &[&str] = &["shell_notification_claims"];

pub const SHELL_NOTIFICATION_CLAIMS_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_shell_notification_claims (
    task_id TEXT PRIMARY KEY
);
"#;

pub const TEAM_SERVER_LEGACY_TABLES: &[&str] = &[
    "team_entries",
    "team_mutations",
    "team_sequence",
];

pub const TEAM_SERVER_SCHEMA_SQL: &str = r#"
PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS deepseek_code_team_sequence (
    team TEXT PRIMARY KEY,
    revision INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_team_entries (
    team TEXT NOT NULL,
    id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    memory TEXT NOT NULL,
    PRIMARY KEY(team, id)
);
CREATE TABLE IF NOT EXISTS deepseek_code_team_mutations (
    team TEXT NOT NULL,
    mutation TEXT NOT NULL,
    result TEXT NOT NULL,
    PRIMARY KEY(team, mutation)
);
"#;

pub const SESSION_MESSAGES_LEGACY_TABLES: &[&str] = &[
    "session_inbox",
    "session_inbox_consumers",
    "session_inbox_operations",
];

pub const SESSION_MESSAGES_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_session_inbox (
    id TEXT PRIMARY KEY,
    sender TEXT NOT NULL,
    recipient TEXT NOT NULL,
    project_source TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued',
    read INTEGER NOT NULL DEFAULT 0,
    notified INTEGER NOT NULL DEFAULT 0,
    blocked_reason TEXT,
    consumer_generation TEXT,
    committed_at TEXT
);
CREATE INDEX IF NOT EXISTS session_inbox_recipient ON deepseek_code_session_inbox(recipient, state);
CREATE TABLE IF NOT EXISTS deepseek_code_session_inbox_consumers (
    session_id TEXT PRIMARY KEY,
    generation TEXT NOT NULL,
    pid INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_session_inbox_operations (
    operation_id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    sender TEXT NOT NULL,
    recipient TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    created_at TEXT NOT NULL
);
"#;

pub const INPUT_QUEUE_LEGACY_TABLES: &[&str] = &[
    "session_input_queue",
    "session_input_queue_control",
    "tool_queued_inputs",
];

pub const PERIPHERAL_SERVICE_LEGACY_TABLES: &[&str] = &[
    "peripheral_migrations",
    "peripheral_settings",
    "service_leases",
    "team_memories",
    "team_cursors",
    "team_conflicts",
    "team_import_sources",
    "team_bindings",
    "magic_documents",
    "magic_previews",
    "session_agents",
    "installed_plugins",
    "mcp_hosts",
    "mcp_requests",
    "legacy_session_imports",
    "magic_auto_inputs",
    "legacy_magic_imports",
];

pub const PERIPHERAL_SERVICE_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS deepseek_code_peripheral_migrations (
    version INTEGER PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS deepseek_code_peripheral_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_service_leases (
    name TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    pid INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    stop_requested INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    error TEXT,
    completed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS deepseek_code_team_memories (
    team TEXT NOT NULL,
    id TEXT NOT NULL,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    tags TEXT NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 0,
    dirty INTEGER NOT NULL DEFAULT 1,
    mutation TEXT NOT NULL,
    PRIMARY KEY(team, id)
);
CREATE TABLE IF NOT EXISTS deepseek_code_team_cursors (
    team TEXT PRIMARY KEY,
    cursor INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS deepseek_code_team_conflicts (
    team TEXT NOT NULL,
    id TEXT NOT NULL,
    remote TEXT NOT NULL,
    PRIMARY KEY(team, id)
);
CREATE TABLE IF NOT EXISTS deepseek_code_team_import_sources (
    team TEXT NOT NULL,
    id TEXT NOT NULL,
    source TEXT NOT NULL,
    payload TEXT NOT NULL,
    PRIMARY KEY(team, id)
);
CREATE TABLE IF NOT EXISTS deepseek_code_team_bindings (
    team TEXT PRIMARY KEY,
    endpoint TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_magic_documents (
    id TEXT PRIMARY KEY,
    root TEXT NOT NULL,
    path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    auto_update INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT,
    update_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS deepseek_code_magic_previews (
    id TEXT PRIMARY KEY,
    document_id TEXT NOT NULL,
    original TEXT NOT NULL,
    proposed TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY(document_id) REFERENCES deepseek_code_magic_documents(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS deepseek_code_session_agents (
    conversation_id TEXT PRIMARY KEY,
    definition TEXT NOT NULL,
    FOREIGN KEY(conversation_id) REFERENCES deepseek_code_conversations(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS deepseek_code_installed_plugins (
    id TEXT PRIMARY KEY,
    bundle TEXT NOT NULL,
    source TEXT NOT NULL,
    enabled INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_mcp_hosts (
    id TEXT PRIMARY KEY,
    pid INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    servers TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_mcp_requests (
    id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    server TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    error TEXT
);
CREATE TABLE IF NOT EXISTS deepseek_code_legacy_session_imports (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    payload TEXT NOT NULL,
    project_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_magic_auto_inputs (
    document_id TEXT PRIMARY KEY,
    input TEXT NOT NULL,
    FOREIGN KEY(document_id) REFERENCES deepseek_code_magic_documents(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS deepseek_code_legacy_magic_imports (
    path TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    document_id TEXT NOT NULL,
    FOREIGN KEY(document_id) REFERENCES deepseek_code_magic_documents(id) ON DELETE CASCADE
);
INSERT OR IGNORE INTO deepseek_code_peripheral_migrations(version) VALUES(1),(2),(3),(4),(5),(6),(7),(8),(9);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peripheral_migration_renames_legacy_tables_and_preserves_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (id TEXT PRIMARY KEY, content TEXT NOT NULL UNIQUE, importance REAL NOT NULL, created_at TEXT NOT NULL, metadata TEXT NOT NULL);
             INSERT INTO memories VALUES ('m1', 'hello', 0.9, '2026-01-01T00:00:00Z', '{}');",
        )
        .unwrap();
        init_peripheral_schema(&conn, MEMORY_LEGACY_TABLES, MEMORY_SCHEMA_SQL).unwrap();
        // Idempotent on second run.
        init_peripheral_schema(&conn, MEMORY_LEGACY_TABLES, MEMORY_SCHEMA_SQL).unwrap();
        let old_exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='memories')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!old_exists);
        let content: String = conn
            .query_row(
                "SELECT content FROM deepseek_code_memories WHERE id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(content, "hello");
    }
}
