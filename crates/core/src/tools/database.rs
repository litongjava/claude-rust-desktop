//! On-demand native database tools (`MySQL`, `Postgres`, `SQLite`) backed by a
//! local SQLite connection profile store (`<data_dir>/data/db_connections.sqlite`).

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, types::ValueRef, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

use super::ToolDefinition;

pub(crate) const MYSQL_NAME: &str = "MySQL";
pub(crate) const POSTGRES_NAME: &str = "Postgres";
pub(crate) const SQLITE_NAME: &str = "SQLite";

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_SQLITE_MAX_ROWS: usize = 200;
const MAX_SQLITE_MAX_ROWS: usize = 2_000;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct DbConnectionRecord {
    id: String,
    name: String,
    engine: String,
    host: Option<String>,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
    database_name: Option<String>,
}

pub(crate) fn mysql_definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some(
            "Run MySQL queries using saved connection profiles (save/list/delete/query) without repeating host, user, or password"
                .into(),
        ),
        name: MYSQL_NAME.into(),
        description: "Manage saved MySQL connection profiles in local SQLite and execute SQL queries cleanly. \
Use `action: \"save\"` once to store `{name, host, port, username, password, database?}` (passwords are never echoed back), \
then run queries with `{\"name\":\"<profile>\",\"sql\":\"SELECT ...\"}` (defaults to `action: \"query\"`). \
Passes passwords via `MYSQL_PWD` so credentials stay out of shell commands and warning noise is avoided. \
Also supports `action: \"list\"` and `action: \"delete\"`."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["query", "save", "list", "delete"],
                    "default": "query",
                    "description": "Operation to perform: query (default), save a connection profile, list saved profiles, or delete a profile."
                },
                "name": {
                    "type": "string",
                    "description": "Saved connection profile name (required for query, save, delete)."
                },
                "sql": {
                    "type": "string",
                    "description": "SQL statement(s) to execute (required for action=\"query\")."
                },
                "host": {
                    "type": "string",
                    "description": "MySQL server host (required for action=\"save\")."
                },
                "port": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 65535,
                    "default": 3306,
                    "description": "MySQL server port (default 3306, for action=\"save\")."
                },
                "username": {
                    "type": "string",
                    "description": "MySQL username (required for action=\"save\")."
                },
                "password": {
                    "type": "string",
                    "description": "MySQL password (for action=\"save\"; stored locally and never echoed)."
                },
                "database": {
                    "type": "string",
                    "description": "Default database (for action=\"save\") or per-query database override (for action=\"query\")."
                },
                "skip_column_names": {
                    "type": "boolean",
                    "default": false,
                    "description": "Omit column header row (equivalent to mysql -N)."
                },
                "ignore_warning": {
                    "type": "boolean",
                    "default": true,
                    "description": "Filter out mysql CLI [Warning] lines from stderr (default true)."
                },
                "filter": {
                    "type": "string",
                    "description": "Optional substring filter applied to output lines (keeps only matching lines)."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1000,
                    "maximum": MAX_TIMEOUT_MS,
                    "default": DEFAULT_TIMEOUT_MS,
                    "description": "Query timeout in milliseconds (default 30000)."
                }
            },
            "additionalProperties": false
        }),
    }
}

pub(crate) fn postgres_definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some(
            "Run PostgreSQL queries using saved connection profiles (save/list/delete/query) via psql"
                .into(),
        ),
        name: POSTGRES_NAME.into(),
        description: "Manage saved PostgreSQL connection profiles in local SQLite and execute SQL queries cleanly. \
Use `action: \"save\"` once to store `{name, host, port, username, password, database?}` (passwords are never echoed back), \
then run queries with `{\"name\":\"<profile>\",\"sql\":\"SELECT ...\"}` (defaults to `action: \"query\"`). \
Passes passwords via `PGPASSWORD` so credentials stay out of shell commands. \
Also supports `action: \"list\"` and `action: \"delete\"`."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["query", "save", "list", "delete"],
                    "default": "query",
                    "description": "Operation to perform: query (default), save a connection profile, list saved profiles, or delete a profile."
                },
                "name": {
                    "type": "string",
                    "description": "Saved connection profile name (required for query, save, delete)."
                },
                "sql": {
                    "type": "string",
                    "description": "SQL statement(s) to execute (required for action=\"query\")."
                },
                "host": {
                    "type": "string",
                    "description": "PostgreSQL server host (required for action=\"save\")."
                },
                "port": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 65535,
                    "default": 5432,
                    "description": "PostgreSQL server port (default 5432, for action=\"save\")."
                },
                "username": {
                    "type": "string",
                    "description": "PostgreSQL username (required for action=\"save\")."
                },
                "password": {
                    "type": "string",
                    "description": "PostgreSQL password (for action=\"save\"; stored locally and never echoed)."
                },
                "database": {
                    "type": "string",
                    "description": "Default database (for action=\"save\") or per-query database override (for action=\"query\")."
                },
                "tuples_only": {
                    "type": "boolean",
                    "default": false,
                    "description": "Omit column header row (equivalent to psql -t)."
                },
                "filter": {
                    "type": "string",
                    "description": "Optional substring filter applied to output lines (keeps only matching lines)."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1000,
                    "maximum": MAX_TIMEOUT_MS,
                    "default": DEFAULT_TIMEOUT_MS,
                    "description": "Query timeout in milliseconds (default 30000)."
                }
            },
            "additionalProperties": false
        }),
    }
}

pub(crate) fn sqlite_definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some(
            "Run SQLite queries directly in-process by file path or saved profile (save/list/delete/query)"
                .into(),
        ),
        name: SQLITE_NAME.into(),
        description: "Execute SQLite queries directly in-process (no external sqlite3 CLI needed) and optionally save frequently used database paths as named profiles. \
For `action: \"query\"` (default), pass `sql` plus either `path` (e.g. `\"temp/app-db.sqlite\"`) or a saved `name`. \
Use `action: \"save\"` with `{name, path}` to store a reusable profile; `list` and `delete` manage saved profiles."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["query", "save", "list", "delete"],
                    "default": "query",
                    "description": "Operation to perform: query (default), save a profile, list saved profiles, or delete a profile."
                },
                "name": {
                    "type": "string",
                    "description": "Saved SQLite profile name (required for save/delete; optional for query if path is provided)."
                },
                "path": {
                    "type": "string",
                    "description": "Path to the SQLite database file (relative to workspace or absolute; required for save, or for query without name)."
                },
                "sql": {
                    "type": "string",
                    "description": "One or more SQL statements separated by semicolons, run in order (required for action=\"query\"). Use BEGIN and COMMIT to apply them together."
                },
                "skip_column_names": {
                    "type": "boolean",
                    "default": false,
                    "description": "Omit column header row on SELECT output."
                },
                "max_rows": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_SQLITE_MAX_ROWS,
                    "default": DEFAULT_SQLITE_MAX_ROWS,
                    "description": "Maximum rows to return per call, across all result sets (default 200, max 2000)."
                },
                "filter": {
                    "type": "string",
                    "description": "Optional substring filter applied to output lines (keeps only matching lines)."
                }
            },
            "additionalProperties": false
        }),
    }
}

pub(super) fn default_store_path() -> Result<PathBuf> {
    let data_dir = crate::runtime::resolve_default_data_dir()?;
    Ok(data_dir.join("data").join("db_connections.sqlite"))
}

pub(super) fn open_store(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating directory {}", parent.display()))?;
    }
    let conn = Connection::open(path)
        .with_context(|| format!("Opening database connection store {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA busy_timeout = 5000;
         CREATE TABLE IF NOT EXISTS db_connections (
             id TEXT PRIMARY KEY,
             name TEXT NOT NULL UNIQUE,
             engine TEXT NOT NULL,
             host TEXT,
             port INTEGER,
             username TEXT,
             password TEXT,
             database_name TEXT,
             created_at TEXT NOT NULL,
             updated_at TEXT NOT NULL
         );",
    )?;
    Ok(conn)
}

fn save_connection(store_path: &Path, record: &DbConnectionRecord) -> Result<()> {
    let conn = open_store(store_path)?;
    let now = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO db_connections (id, name, engine, host, port, username, password, database_name, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
         ON CONFLICT(name) DO UPDATE SET
             engine = excluded.engine,
             host = excluded.host,
             port = excluded.port,
             username = excluded.username,
             password = excluded.password,
             database_name = excluded.database_name,
             updated_at = excluded.updated_at",
        params![
            record.id,
            record.name,
            record.engine,
            record.host,
            record.port.map(i64::from),
            record.username,
            record.password,
            record.database_name,
            now
        ],
    )?;
    Ok(())
}

fn get_connection(
    store_path: &Path,
    engine: &str,
    name: &str,
) -> Result<Option<DbConnectionRecord>> {
    let conn = open_store(store_path)?;
    let row = conn
        .query_row(
            "SELECT id, name, engine, host, port, username, password, database_name
             FROM db_connections
             WHERE name = ?1 AND engine = ?2",
            params![name, engine],
            |row| {
                let port: Option<i64> = row.get(4)?;
                Ok(DbConnectionRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    engine: row.get(2)?,
                    host: row.get(3)?,
                    port: port.and_then(|p| u16::try_from(p).ok()),
                    username: row.get(5)?,
                    password: row.get(6)?,
                    database_name: row.get(7)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn list_connections(store_path: &Path, engine: &str) -> Result<Vec<DbConnectionRecord>> {
    let conn = open_store(store_path)?;
    let mut stmt = conn.prepare(
        "SELECT id, name, engine, host, port, username, database_name
         FROM db_connections
         WHERE engine = ?1
         ORDER BY name ASC",
    )?;
    let rows = stmt.query_map(params![engine], |row| {
        let port: Option<i64> = row.get(4)?;
        Ok(DbConnectionRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            engine: row.get(2)?,
            host: row.get(3)?,
            port: port.and_then(|p| u16::try_from(p).ok()),
            username: row.get(5)?,
            password: None,
            database_name: row.get(6)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn delete_connection(store_path: &Path, engine: &str, name: &str) -> Result<bool> {
    let conn = open_store(store_path)?;
    let changed = conn.execute(
        "DELETE FROM db_connections WHERE name = ?1 AND engine = ?2",
        params![name, engine],
    )?;
    Ok(changed > 0)
}

pub(super) fn require_non_empty<'a>(input: &'a Value, field: &str) -> Result<&'a str> {
    input
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Missing required non-empty `{field}` parameter"))
}

pub(super) fn optional_non_empty<'a>(input: &'a Value, field: &str) -> Option<&'a str> {
    input
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn truncate_utf8(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_owned(), true)
}

pub(super) fn find_on_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{binary}.exe"), binary.to_owned()]
    } else {
        vec![binary.to_owned()]
    };
    for dir in std::env::split_paths(&path_var) {
        for cand in &candidates {
            let full = dir.join(cand);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

fn resolve_mysql_binary() -> Result<PathBuf> {
    if let Some(p) = find_on_path("mysql") {
        return Ok(p);
    }
    #[cfg(windows)]
    {
        for drive in ["C:", "D:", "E:"] {
            let base = PathBuf::from(format!("{drive}\\Program Files\\MySQL"));
            if let Ok(entries) = std::fs::read_dir(&base) {
                let mut dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path().join("bin").join("mysql.exe"))
                    .filter(|p| p.is_file())
                    .collect();
                dirs.sort();
                if let Some(found) = dirs.pop() {
                    return Ok(found);
                }
            }
        }
    }
    bail!("mysql client binary not found on PATH (or standard Program Files\\MySQL\\*\\bin\\mysql.exe)")
}

fn resolve_psql_binary() -> Result<PathBuf> {
    if let Some(p) = find_on_path("psql") {
        return Ok(p);
    }
    #[cfg(windows)]
    {
        for drive in ["C:", "D:", "E:"] {
            let base = PathBuf::from(format!("{drive}\\Program Files\\PostgreSQL"));
            if let Ok(entries) = std::fs::read_dir(&base) {
                let mut dirs: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path().join("bin").join("psql.exe"))
                    .filter(|p| p.is_file())
                    .collect();
                dirs.sort();
                if let Some(found) = dirs.pop() {
                    return Ok(found);
                }
            }
        }
    }
    bail!("psql client binary not found on PATH (or standard Program Files\\PostgreSQL\\*\\bin\\psql.exe)")
}

fn apply_line_filter(text: &str, filter: Option<&str>) -> String {
    let Some(needle) = filter.filter(|s| !s.is_empty()) else {
        return text.to_owned();
    };
    text.lines()
        .filter(|line| line.contains(needle))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) async fn execute_mysql(input: Value) -> Result<Value> {
    let store_path = default_store_path()?;
    execute_mysql_with_store(&store_path, input).await
}

pub(crate) fn execute_mysql_blocking(input: Value) -> Result<Value> {
    tokio::runtime::Handle::try_current()
        .map(|h| tokio::task::block_in_place(|| h.block_on(execute_mysql(input.clone()))))
        .unwrap_or_else(|_| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(execute_mysql(input))
        })
}

async fn execute_mysql_with_store(store_path: &Path, input: Value) -> Result<Value> {
    let action = optional_non_empty(&input, "action").unwrap_or("query");
    match action {
        "save" => {
            let name = require_non_empty(&input, "name")?;
            let host = require_non_empty(&input, "host")?;
            let username = require_non_empty(&input, "username")?;
            let port = input
                .get("port")
                .and_then(Value::as_u64)
                .map(|p| u16::try_from(p).context("Invalid port"))
                .transpose()?
                .unwrap_or(3306);
            let password = input
                .get("password")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let database = optional_non_empty(&input, "database").map(str::to_owned);
            let record = DbConnectionRecord {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.to_owned(),
                engine: "mysql".to_owned(),
                host: Some(host.to_owned()),
                port: Some(port),
                username: Some(username.to_owned()),
                password,
                database_name: database.clone(),
            };
            save_connection(store_path, &record)?;
            Ok(json!({
                "status": "saved",
                "engine": "mysql",
                "name": name,
                "host": host,
                "port": port,
                "username": username,
                "database": database
            }))
        }
        "list" => {
            let rows = list_connections(store_path, "mysql")?;
            let items: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    json!({
                        "name": r.name,
                        "host": r.host,
                        "port": r.port,
                        "username": r.username,
                        "database": r.database_name
                    })
                })
                .collect();
            Ok(json!({ "engine": "mysql", "connections": items }))
        }
        "delete" => {
            let name = require_non_empty(&input, "name")?;
            let deleted = delete_connection(store_path, "mysql", name)?;
            Ok(json!({ "engine": "mysql", "name": name, "deleted": deleted }))
        }
        "query" => {
            let name = require_non_empty(&input, "name")?;
            let sql = require_non_empty(&input, "sql")?;
            let profile = get_connection(store_path, "mysql", name)?.ok_or_else(|| {
                anyhow!("MySQL connection `{name}` not found. Save it first with action: \"save\".")
            })?;
            let bin = resolve_mysql_binary()?;
            let skip_col_names = input
                .get("skip_column_names")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let ignore_warning = input
                .get("ignore_warning")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let timeout_ms = input
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .clamp(1_000, MAX_TIMEOUT_MS);
            let db_override = optional_non_empty(&input, "database")
                .or(profile.database_name.as_deref());

            let mut cmd = Command::new(&bin);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if let Some(host) = profile.host.as_deref() {
                cmd.arg("-h").arg(host);
            }
            if let Some(port) = profile.port {
                cmd.arg("-P").arg(port.to_string());
            }
            if let Some(user) = profile.username.as_deref() {
                cmd.arg("-u").arg(user);
            }
            if let Some(pwd) = profile.password.as_deref() {
                cmd.env("MYSQL_PWD", pwd);
            }
            cmd.arg("--batch");
            if skip_col_names {
                cmd.arg("-N");
            }
            if let Some(db) = db_override {
                cmd.arg("-D").arg(db);
            }
            cmd.arg("-e").arg(sql);

            let out = tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output())
                .await
                .map_err(|_| anyhow!("MySQL query timed out after {timeout_ms}ms"))?
                .with_context(|| format!("Executing {}", bin.display()))?;

            let stdout_raw = String::from_utf8_lossy(&out.stdout);
            let stderr_raw = String::from_utf8_lossy(&out.stderr);
            let filtered_stderr: String = if ignore_warning {
                stderr_raw
                    .lines()
                    .filter(|line| !line.contains("[Warning]"))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                stderr_raw.into_owned()
            };
            if !out.status.success() {
                let err_msg = if !filtered_stderr.trim().is_empty() {
                    filtered_stderr.trim().to_owned()
                } else {
                    stdout_raw.trim().to_owned()
                };
                bail!(
                    "MySQL exited with code {}: {}",
                    out.status.code().unwrap_or(-1),
                    err_msg
                );
            }
            let filtered_stdout = apply_line_filter(&stdout_raw, optional_non_empty(&input, "filter"));
            let (stdout, truncated) = truncate_utf8(&filtered_stdout, MAX_OUTPUT_BYTES);
            let mut resp = json!({
                "engine": "mysql",
                "connection": name,
                "stdout": stdout,
                "truncated": truncated
            });
            if !filtered_stderr.trim().is_empty() {
                resp["stderr"] = json!(filtered_stderr.trim());
            }
            Ok(resp)
        }
        other => bail!("Unknown MySQL action `{other}` (expected query, save, list, delete)"),
    }
}

pub(crate) async fn execute_postgres(input: Value) -> Result<Value> {
    let store_path = default_store_path()?;
    execute_postgres_with_store(&store_path, input).await
}

pub(crate) fn execute_postgres_blocking(input: Value) -> Result<Value> {
    tokio::runtime::Handle::try_current()
        .map(|h| tokio::task::block_in_place(|| h.block_on(execute_postgres(input.clone()))))
        .unwrap_or_else(|_| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(execute_postgres(input))
        })
}

async fn execute_postgres_with_store(store_path: &Path, input: Value) -> Result<Value> {
    let action = optional_non_empty(&input, "action").unwrap_or("query");
    match action {
        "save" => {
            let name = require_non_empty(&input, "name")?;
            let host = require_non_empty(&input, "host")?;
            let username = require_non_empty(&input, "username")?;
            let port = input
                .get("port")
                .and_then(Value::as_u64)
                .map(|p| u16::try_from(p).context("Invalid port"))
                .transpose()?
                .unwrap_or(5432);
            let password = input
                .get("password")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let database = optional_non_empty(&input, "database").map(str::to_owned);
            let record = DbConnectionRecord {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.to_owned(),
                engine: "postgres".to_owned(),
                host: Some(host.to_owned()),
                port: Some(port),
                username: Some(username.to_owned()),
                password,
                database_name: database.clone(),
            };
            save_connection(store_path, &record)?;
            Ok(json!({
                "status": "saved",
                "engine": "postgres",
                "name": name,
                "host": host,
                "port": port,
                "username": username,
                "database": database
            }))
        }
        "list" => {
            let rows = list_connections(store_path, "postgres")?;
            let items: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    json!({
                        "name": r.name,
                        "host": r.host,
                        "port": r.port,
                        "username": r.username,
                        "database": r.database_name
                    })
                })
                .collect();
            Ok(json!({ "engine": "postgres", "connections": items }))
        }
        "delete" => {
            let name = require_non_empty(&input, "name")?;
            let deleted = delete_connection(store_path, "postgres", name)?;
            Ok(json!({ "engine": "postgres", "name": name, "deleted": deleted }))
        }
        "query" => {
            let name = require_non_empty(&input, "name")?;
            let sql = require_non_empty(&input, "sql")?;
            let profile = get_connection(store_path, "postgres", name)?.ok_or_else(|| {
                anyhow!(
                    "Postgres connection `{name}` not found. Save it first with action: \"save\"."
                )
            })?;
            let bin = resolve_psql_binary()?;
            let tuples_only = input
                .get("tuples_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let timeout_ms = input
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .clamp(1_000, MAX_TIMEOUT_MS);
            let db_override = optional_non_empty(&input, "database")
                .or(profile.database_name.as_deref());

            let mut cmd = Command::new(&bin);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if let Some(host) = profile.host.as_deref() {
                cmd.arg("-h").arg(host);
            }
            if let Some(port) = profile.port {
                cmd.arg("-p").arg(port.to_string());
            }
            if let Some(user) = profile.username.as_deref() {
                cmd.arg("-U").arg(user);
            }
            if let Some(db) = db_override {
                cmd.arg("-d").arg(db);
            }
            if let Some(pwd) = profile.password.as_deref() {
                cmd.env("PGPASSWORD", pwd);
            }
            cmd.args(["-X", "-A", "-F", "\t", "-v", "ON_ERROR_STOP=1"]);
            if tuples_only {
                cmd.arg("-t");
            }
            cmd.arg("-c").arg(sql);

            let out = tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output())
                .await
                .map_err(|_| anyhow!("Postgres query timed out after {timeout_ms}ms"))?
                .with_context(|| format!("Executing {}", bin.display()))?;

            let stdout_raw = String::from_utf8_lossy(&out.stdout);
            let stderr_raw = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() {
                let err_msg = if !stderr_raw.trim().is_empty() {
                    stderr_raw.trim().to_owned()
                } else {
                    stdout_raw.trim().to_owned()
                };
                bail!(
                    "psql exited with code {}: {}",
                    out.status.code().unwrap_or(-1),
                    err_msg
                );
            }
            let filtered_stdout = apply_line_filter(&stdout_raw, optional_non_empty(&input, "filter"));
            let (stdout, truncated) = truncate_utf8(&filtered_stdout, MAX_OUTPUT_BYTES);
            let mut resp = json!({
                "engine": "postgres",
                "connection": name,
                "stdout": stdout,
                "truncated": truncated
            });
            if !stderr_raw.trim().is_empty() {
                resp["stderr"] = json!(stderr_raw.trim());
            }
            Ok(resp)
        }
        other => bail!("Unknown Postgres action `{other}` (expected query, save, list, delete)"),
    }
}

pub(crate) fn execute_sqlite(input: Value, cwd: &str) -> Result<Value> {
    let store_path = default_store_path()?;
    execute_sqlite_with_store(&store_path, input, cwd)
}

fn resolve_sqlite_path(raw: &str, cwd: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        Path::new(cwd).join(p)
    }
}

fn format_sqlite_value(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => "NULL".to_owned(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => f.to_string(),
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes)
            .replace('\t', "\\t")
            .replace('\n', "\\n"),
        ValueRef::Blob(bytes) => format!("<blob {} bytes>", bytes.len()),
    }
}

#[derive(Default)]
struct SqliteOutcome {
    statements: usize,
    /// Set once a statement without a result set has run.
    rows_affected: Option<usize>,
    result_sets: Vec<String>,
    row_count: usize,
    truncated: bool,
}

/// Runs the statements in order, each in its own transaction unless the SQL opens one.
/// `max_rows` covers all result sets together.
fn run_sqlite_statements(
    conn: &Connection,
    sql: &str,
    skip_col_names: bool,
    max_rows: usize,
) -> Result<SqliteOutcome> {
    let mut outcome = SqliteOutcome::default();
    let mut batch = rusqlite::Batch::new(conn, sql);
    loop {
        let more = batch
            .next()
            .map_err(anyhow::Error::from)
            .and_then(|stmt| match stmt {
                Some(stmt) => {
                    run_sqlite_statement(conn, stmt, skip_col_names, max_rows, &mut outcome)
                        .map(|()| true)
                }
                None => Ok(false),
            });
        match more {
            Ok(true) => outcome.statements += 1,
            Ok(false) => break,
            Err(error) if outcome.statements == 0 => return Err(error),
            Err(error) => {
                let earlier = if conn.is_autocommit() {
                    "the statements before it were applied"
                } else {
                    "the open transaction was rolled back"
                };
                bail!(
                    "Statement {} failed; {earlier}: {error}",
                    outcome.statements + 1
                );
            }
        }
    }
    if outcome.statements == 0 {
        bail!("`sql` contains no statement");
    }
    if !conn.is_autocommit() {
        bail!("The SQL opened a transaction without COMMIT, so it was rolled back; include COMMIT in the same call");
    }
    Ok(outcome)
}

fn run_sqlite_statement(
    conn: &Connection,
    mut stmt: rusqlite::Statement<'_>,
    skip_col_names: bool,
    max_rows: usize,
    outcome: &mut SqliteOutcome,
) -> Result<()> {
    let col_count = stmt.column_count();
    if col_count == 0 {
        // SQLite keeps the previous count after a statement that changes no rows.
        let total = || conn.query_row("SELECT total_changes()", [], |row| row.get::<_, i64>(0));
        let before = total()?;
        let changed = stmt.execute([])?;
        let changed = if total()? == before { 0 } else { changed };
        *outcome.rows_affected.get_or_insert(0) += changed;
        return Ok(());
    }
    let mut lines: Vec<String> = Vec::new();
    if !skip_col_names {
        lines.push(stmt.column_names().join("\t"));
    }
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if outcome.row_count >= max_rows {
            outcome.truncated = true;
            break;
        }
        let mut cells = Vec::with_capacity(col_count);
        for i in 0..col_count {
            cells.push(format_sqlite_value(row.get_ref(i)?));
        }
        lines.push(cells.join("\t"));
        outcome.row_count += 1;
    }
    outcome.result_sets.push(lines.join("\n"));
    Ok(())
}

fn execute_sqlite_with_store(store_path: &Path, input: Value, cwd: &str) -> Result<Value> {
    let action = optional_non_empty(&input, "action").unwrap_or("query");
    match action {
        "save" => {
            let name = require_non_empty(&input, "name")?;
            let path = require_non_empty(&input, "path")?;
            let resolved = resolve_sqlite_path(path, cwd);
            let resolved_str = resolved.to_string_lossy().into_owned();
            let record = DbConnectionRecord {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.to_owned(),
                engine: "sqlite".to_owned(),
                host: None,
                port: None,
                username: None,
                password: None,
                database_name: Some(resolved_str.clone()),
            };
            save_connection(store_path, &record)?;
            Ok(json!({
                "status": "saved",
                "engine": "sqlite",
                "name": name,
                "path": resolved_str
            }))
        }
        "list" => {
            let rows = list_connections(store_path, "sqlite")?;
            let items: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    json!({
                        "name": r.name,
                        "path": r.database_name
                    })
                })
                .collect();
            Ok(json!({ "engine": "sqlite", "connections": items }))
        }
        "delete" => {
            let name = require_non_empty(&input, "name")?;
            let deleted = delete_connection(store_path, "sqlite", name)?;
            Ok(json!({ "engine": "sqlite", "name": name, "deleted": deleted }))
        }
        "query" => {
            let sql = require_non_empty(&input, "sql")?;
            let db_path = if let Some(path) = optional_non_empty(&input, "path") {
                resolve_sqlite_path(path, cwd)
            } else if let Some(name) = optional_non_empty(&input, "name") {
                let profile = get_connection(store_path, "sqlite", name)?.ok_or_else(|| {
                    anyhow!(
                        "SQLite profile `{name}` not found. Save it first with action: \"save\" or pass `path` directly."
                    )
                })?;
                PathBuf::from(
                    profile
                        .database_name
                        .ok_or_else(|| anyhow!("SQLite profile `{name}` has no path"))?,
                )
            } else {
                bail!("SQLite query requires either `path` or a saved profile `name`")
            };
            let skip_col_names = input
                .get("skip_column_names")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_rows = input
                .get("max_rows")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(DEFAULT_SQLITE_MAX_ROWS)
                .clamp(1, MAX_SQLITE_MAX_ROWS);

            let conn = Connection::open(&db_path)
                .with_context(|| format!("Opening SQLite database {}", db_path.display()))?;
            conn.busy_timeout(Duration::from_secs(5))?;

            let outcome = run_sqlite_statements(&conn, sql, skip_col_names, max_rows)?;
            let mut resp = json!({
                "engine": "sqlite",
                "path": db_path.to_string_lossy(),
            });
            if outcome.statements > 1 {
                resp["statements"] = json!(outcome.statements);
            }
            if let Some(affected) = outcome.rows_affected {
                resp["rows_affected"] = json!(affected);
            }
            if !outcome.result_sets.is_empty() {
                let joined = apply_line_filter(
                    &outcome.result_sets.join("\n\n"),
                    optional_non_empty(&input, "filter"),
                );
                let (stdout, bytes_truncated) = truncate_utf8(&joined, MAX_OUTPUT_BYTES);
                resp["row_count"] = json!(outcome.row_count);
                resp["truncated"] = json!(outcome.truncated || bytes_truncated);
                resp["stdout"] = json!(stdout);
            }
            Ok(resp)
        }
        other => bail!("Unknown SQLite action `{other}` (expected query, save, list, delete)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_tools_are_on_demand_and_not_core() {
        for name in [MYSQL_NAME, POSTGRES_NAME, SQLITE_NAME] {
            assert!(!crate::services::customization::is_core_tool(name), "{name}");
            assert_eq!(
                crate::services::customization::default_loading(name),
                crate::services::customization::ToolLoading {
                    enabled: false,
                    on_demand: true,
                },
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn connection_store_saves_lists_without_passwords_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("db_connections.sqlite");

        let saved = execute_mysql_with_store(
            &store,
            json!({
                "action": "save",
                "name": "luohuo",
                "host": "192.168.31.97",
                "port": 13306,
                "username": "luohuo_im_01",
                "password": "super-secret-password",
                "database": "luohuo_im_01"
            }),
        )
        .await
        .unwrap();
        let saved_str = saved.to_string();
        assert!(!saved_str.contains("super-secret-password"));
        assert!(saved_str.contains("luohuo"));

        let listed = execute_mysql_with_store(&store, json!({"action": "list"}))
            .await
            .unwrap();
        assert!(!listed.to_string().contains("super-secret-password"));
        assert_eq!(listed["connections"].as_array().unwrap().len(), 1);
        assert_eq!(listed["connections"][0]["port"], 13306);

        // Postgres list is isolated by engine
        let pg_list = execute_postgres_with_store(&store, json!({"action": "list"}))
            .await
            .unwrap();
        assert_eq!(pg_list["connections"].as_array().unwrap().len(), 0);

        let deleted = execute_mysql_with_store(
            &store,
            json!({"action": "delete", "name": "luohuo"}),
        )
        .await
        .unwrap();
        assert_eq!(deleted["deleted"], true);
    }

    #[test]
    fn sqlite_tool_supports_direct_path_and_saved_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("db_connections.sqlite");
        let cwd = dir.path().to_string_lossy().into_owned();

        // Create table & insert via direct relative path
        let create = execute_sqlite_with_store(
            &store,
            json!({
                "path": "app.sqlite",
                "sql": "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT)"
            }),
            &cwd,
        )
        .unwrap();
        assert_eq!(create["rows_affected"], 0);

        let insert = execute_sqlite_with_store(
            &store,
            json!({
                "path": "app.sqlite",
                "sql": "INSERT INTO items (id, title) VALUES (1, 'alpha'), (2, 'beta')"
            }),
            &cwd,
        )
        .unwrap();
        assert_eq!(insert["rows_affected"], 2);

        // Save profile and query by name
        execute_sqlite_with_store(
            &store,
            json!({"action": "save", "name": "local_app", "path": "app.sqlite"}),
            &cwd,
        )
        .unwrap();
        let val = execute_sqlite_with_store(
            &store,
            json!({"name": "local_app", "sql": "SELECT id, title FROM items ORDER BY id"}),
            &cwd,
        )
        .unwrap();
        assert_eq!(val["row_count"], 2);
        assert_eq!(val["stdout"], "id\ttitle\n1\talpha\n2\tbeta");

        let no_hdr = execute_sqlite_with_store(
            &store,
            json!({
                "name": "local_app",
                "sql": "SELECT id, title FROM items ORDER BY id",
                "skip_column_names": true,
                "filter": "beta"
            }),
            &cwd,
        )
        .unwrap();
        assert_eq!(no_hdr["stdout"], "2\tbeta");
    }

    #[test]
    fn sqlite_tool_runs_every_statement_in_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("db_connections.sqlite");
        let cwd = dir.path().to_string_lossy().into_owned();
        let run = |sql: &str, max_rows: usize| {
            let input = json!({"path": "app.sqlite", "sql": sql, "max_rows": max_rows});
            execute_sqlite_with_store(&store, input, &cwd)
        };

        let all = run(
            "CREATE TABLE t(v); INSERT INTO t VALUES (1),(2); CREATE TABLE u(v);
             INSERT INTO t VALUES ('a;b'); -- done
             SELECT v FROM t; SELECT count(*) AS n FROM t; -- end",
            200,
        )
        .unwrap();
        assert_eq!(all["statements"], 6);
        assert_eq!(all["rows_affected"], 3);
        assert_eq!(all["row_count"], 4);
        assert_eq!(all["stdout"], "v\n1\n2\na;b\n\nn\n3");
        assert_eq!(all["truncated"], false);

        // The row limit is shared, and later writes still run after it is reached.
        let limited = run("SELECT v FROM t; SELECT v FROM t; DELETE FROM t", 2).unwrap();
        assert_eq!(limited["row_count"], 2);
        assert_eq!(limited["truncated"], true);
        assert_eq!(limited["rows_affected"], 3);

        let error = run("INSERT INTO t VALUES (1); INSERT INTO missing VALUES (2)", 200)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("Statement 2 failed; the statements before it were applied"),
            "{error}"
        );
        let error = run("BEGIN; INSERT INTO t VALUES (2); SELECT nope FROM t; COMMIT", 200)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("Statement 3 failed; the open transaction was rolled back"),
            "{error}"
        );
        let error = run("BEGIN; INSERT INTO t VALUES (3)", 200).unwrap_err();
        assert!(error.to_string().contains("without COMMIT"), "{error}");
        assert!(run("-- nothing", 200).is_err());
        run("BEGIN; INSERT INTO t VALUES (4); COMMIT;", 200).unwrap();
        let rows = run("SELECT v FROM t ORDER BY v", 200).unwrap();
        assert_eq!(rows["stdout"], "v\n1\n4");
        assert!(rows.get("statements").is_none() && rows.get("rows_affected").is_none());
    }
}
