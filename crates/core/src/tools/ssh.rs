//! On-demand `SSH` tool: runs one command on a remote host through the local
//! OpenSSH client, using a saved connection profile. Profiles are kept in the
//! same file as the database connections, in a table of their own, so an SSH
//! and a database connection can share a name.

use anyhow::{anyhow, bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use super::database::{default_store_path, find_on_path, open_store};
use super::database::{optional_non_empty, require_non_empty};
use super::ToolDefinition;

pub(crate) const SSH_NAME: &str = "SSH";

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Set only on the `ssh` process, which starts this executable to ask for it.
const ASKPASS_ENV: &str = "DEEPSEEK_CODE_SSH_PASSWORD";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Profile {
    name: String,
    host: String,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
    identity_file: Option<String>,
}

impl Profile {
    fn describe(&self) -> Value {
        json!({
            "name": self.name,
            "host": self.host,
            "port": self.port,
            "username": self.username,
            "auth": if self.password.is_some() { "password" } else { "key" },
            "identity_file": self.identity_file,
        })
    }
}

pub(crate) fn definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some(
            "Run commands on remote hosts over SSH using saved connection profiles (save/list/delete/run), with password or key login"
                .into(),
        ),
        name: SSH_NAME.into(),
        description: "Run a command on a remote host over SSH using a saved connection profile. \
Use `action: \"save\"` once to store `{name, host, port?, username?, password? | identity_file?}`, \
then run commands with `{\"name\":\"<profile>\",\"command\":\"...\"}` (defaults to `action: \"run\"`). \
Leave out `password` for key login: the SSH agent, the default keys and `~/.ssh/config` are used, and `host` may be an alias from that file. \
The command is passed to the remote login shell exactly as written, so it needs no extra quoting for a local shell. \
Each call is a new non-interactive session: the remote directory and variables are not kept. \
Also supports `action: \"list\"` and `action: \"delete\"`; passwords are never echoed back."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["run", "save", "list", "delete"],
                    "default": "run",
                    "description": "Operation to perform: run a command (default), save a connection profile, list saved profiles, or delete a profile."
                },
                "name": {
                    "type": "string",
                    "description": "Saved connection profile name (required for run, save, delete)."
                },
                "command": {
                    "type": "string",
                    "description": "Command for the remote shell (required for action=\"run\")."
                },
                "host": {
                    "type": "string",
                    "description": "Host name, address, or (with key login) alias from ~/.ssh/config (required for action=\"save\")."
                },
                "port": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 65535,
                    "description": "SSH port (for action=\"save\"; default 22 or the value in ~/.ssh/config)."
                },
                "username": {
                    "type": "string",
                    "description": "Remote user (for action=\"save\"; required with a password)."
                },
                "password": {
                    "type": "string",
                    "description": "Login password (for action=\"save\"; stored locally and never echoed). Leave out for key login."
                },
                "identity_file": {
                    "type": "string",
                    "description": "Private key file for key login (for action=\"save\"; only needed when it is not a default key)."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1000,
                    "maximum": MAX_TIMEOUT_MS,
                    "default": DEFAULT_TIMEOUT_MS,
                    "description": "Command timeout in milliseconds (default 120000)."
                }
            },
            "additionalProperties": false
        }),
    }
}

/// Answers the `ssh` process that asks for the password of its connection.
/// Returns the exit code when this process was started for that purpose.
pub(super) fn run_askpass_from_env() -> Option<i32> {
    let password = std::env::var(ASKPASS_ENV).ok()?;
    println!("{password}");
    Some(0)
}

fn open(store_path: &Path) -> Result<Connection> {
    let conn = open_store(store_path)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ssh_connections (
             name TEXT PRIMARY KEY,
             host TEXT NOT NULL,
             port INTEGER,
             username TEXT,
             password TEXT,
             identity_file TEXT,
             updated_at TEXT NOT NULL
         );",
    )?;
    Ok(conn)
}

const COLUMNS: &str = "name, host, port, username, password, identity_file";

fn read_profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<Profile> {
    Ok(Profile {
        name: row.get(0)?,
        host: row.get(1)?,
        port: row.get(2)?,
        username: row.get(3)?,
        password: row.get(4)?,
        identity_file: row.get(5)?,
    })
}

fn save(store_path: &Path, profile: &Profile) -> Result<()> {
    open(store_path)?.execute(
        "INSERT OR REPLACE INTO ssh_connections
             (name, host, port, username, password, identity_file, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            profile.name,
            profile.host,
            profile.port,
            profile.username,
            profile.password,
            profile.identity_file,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}

fn get(store_path: &Path, name: &str) -> Result<Profile> {
    open(store_path)?
        .query_row(
            &format!("SELECT {COLUMNS} FROM ssh_connections WHERE name = ?1"),
            [name],
            read_profile,
        )
        .optional()?
        .ok_or_else(|| {
            anyhow!("SSH connection `{name}` not found. Save it first with action: \"save\".")
        })
}

fn list(store_path: &Path) -> Result<Vec<Value>> {
    let conn = open(store_path)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM ssh_connections ORDER BY name"
    ))?;
    let rows = stmt.query_map([], read_profile)?;
    rows.map(|row| Ok(row?.describe())).collect()
}

fn profile_from_input(input: &Value, cwd: &str) -> Result<Profile> {
    let mut host = require_non_empty(input, "host")?;
    let mut username = optional_non_empty(input, "username");
    if let (None, Some((user, rest))) = (username, host.rsplit_once('@')) {
        username = Some(user);
        host = rest;
    }
    // A leading dash would be read as an option of the local client.
    ensure!(
        !host.is_empty() && !host.starts_with('-') && !host.contains(char::is_whitespace),
        "Invalid SSH host"
    );
    let password = input["password"]
        .as_str()
        .filter(|password| !password.is_empty());
    let identity_file = optional_non_empty(input, "identity_file");
    ensure!(
        password.is_none() || identity_file.is_none(),
        "Use either `password` or `identity_file`, not both"
    );
    ensure!(
        password.is_none() || username.is_some(),
        "`username` is required with a password"
    );
    Ok(Profile {
        name: require_non_empty(input, "name")?.to_owned(),
        host: host.to_owned(),
        port: match input["port"].as_u64() {
            Some(port) => Some(
                u16::try_from(port)
                    .ok()
                    .filter(|port| *port > 0)
                    .context("Invalid port")?,
            ),
            None => None,
        },
        username: username.map(str::to_owned),
        password: password.map(str::to_owned),
        identity_file: identity_file.map(|path| {
            if path.starts_with('~') {
                path.to_owned()
            } else {
                Path::new(cwd).join(path).to_string_lossy().into_owned()
            }
        }),
    })
}

/// The program `ssh` starts to read the password: this executable.
fn askpass_program() -> Result<PathBuf> {
    // Still valid after an update has replaced the installed file.
    #[cfg(target_os = "linux")]
    return Ok(format!("/proc/{}/exe", std::process::id()).into());
    #[cfg(not(target_os = "linux"))]
    std::env::current_exe().context("Locating the executable that answers the SSH password prompt")
}

fn ssh_command(ssh: &Path, profile: &Profile, command: &str) -> Result<Command> {
    let mut cmd = Command::new(ssh);
    cmd.args(["-T", "-o", "ConnectTimeout=10"]);
    cmd.args(["-o", "ServerAliveInterval=15"]);
    // Records a new host's key; a changed key is still refused.
    cmd.args(["-o", "StrictHostKeyChecking=accept-new"]);
    if let Some(password) = &profile.password {
        // Without the configuration files no jump host can be asked for, and
        // so receive, a password that belongs to the target.
        cmd.args(["-F", "none", "-o", "PubkeyAuthentication=no"]);
        cmd.args([
            "-o",
            "PreferredAuthentications=password,keyboard-interactive",
        ]);
        cmd.args(["-o", "NumberOfPasswordPrompts=1"]);
        cmd.env("SSH_ASKPASS", askpass_program()?)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ASKPASS_ENV, password);
        // Clients before 8.4 ignore SSH_ASKPASS_REQUIRE but need a display.
        if std::env::var_os("DISPLAY").is_none() {
            cmd.env("DISPLAY", ":0");
        }
    } else {
        cmd.args(["-o", "BatchMode=yes"]);
        if let Some(path) = &profile.identity_file {
            cmd.args(["-o", "IdentitiesOnly=yes", "-i", path]);
        }
    }
    if let Some(port) = profile.port {
        cmd.arg("-p").arg(port.to_string());
    }
    if let Some(username) = &profile.username {
        cmd.arg("-l").arg(username);
    }
    // The client also reads options after the host, so `--` has to follow it.
    cmd.arg(&profile.host).arg("--").arg(command);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(super::CREATE_NO_WINDOW);
    Ok(cmd)
}

#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Captured {
    /// Reads to the end so the remote command is never blocked, and keeps the start.
    async fn fill(&mut self, reader: Option<impl AsyncRead + Unpin>) -> std::io::Result<()> {
        let Some(mut reader) = reader else {
            return Ok(());
        };
        let mut chunk = [0u8; 8192];
        loop {
            let read = reader.read(&mut chunk).await?;
            if read == 0 {
                return Ok(());
            }
            let room = MAX_OUTPUT_BYTES - self.bytes.len();
            self.bytes.extend_from_slice(&chunk[..read.min(room)]);
            self.truncated |= read > room;
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).trim_end().to_owned()
    }
}

async fn run(mut cmd: Command, timeout_ms: u64) -> Result<Value> {
    let mut child = cmd.spawn().context("Starting the ssh client")?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (mut out, mut err) = (Captured::default(), Captured::default());
    let finished = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
        tokio::try_join!(child.wait(), out.fill(stdout), err.fill(stderr))
    })
    .await;
    let mut result = json!({
        "stdout": out.text(),
        "stderr": err.text(),
    });
    if out.truncated {
        result["stdout_truncated"] = json!(true);
    }
    if err.truncated {
        result["stderr_truncated"] = json!(true);
    }
    match finished {
        Ok(done) => {
            let status = done.context("Running the ssh client")?.0;
            result["success"] = json!(status.success());
            result["exit_code"] = json!(status.code());
        }
        Err(_) => {
            let _ = child.kill().await;
            result["success"] = json!(false);
            result["timed_out"] = json!(true);
            result["error"] = json!(format!(
                "No result after {timeout_ms}ms; the connection was closed, but the remote command may still be running"
            ));
        }
    }
    Ok(result)
}

pub(crate) async fn execute(input: Value, cwd: &str) -> Result<Value> {
    execute_with_store(&default_store_path()?, input, cwd).await
}

pub(crate) fn execute_blocking(input: Value, cwd: &str) -> Result<Value> {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(execute(input, cwd))),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(execute(input, cwd)),
    }
}

async fn execute_with_store(store_path: &Path, input: Value, cwd: &str) -> Result<Value> {
    match optional_non_empty(&input, "action").unwrap_or("run") {
        "save" => {
            let profile = profile_from_input(&input, cwd)?;
            save(store_path, &profile)?;
            let mut saved = profile.describe();
            saved["status"] = json!("saved");
            Ok(saved)
        }
        "list" => Ok(json!({ "connections": list(store_path)? })),
        "delete" => {
            let name = require_non_empty(&input, "name")?;
            let deleted =
                open(store_path)?.execute("DELETE FROM ssh_connections WHERE name = ?1", [name])?;
            Ok(json!({ "name": name, "deleted": deleted > 0 }))
        }
        "run" => {
            let profile = get(store_path, require_non_empty(&input, "name")?)?;
            let command = require_non_empty(&input, "command")?;
            let ssh = find_on_path("ssh").context("ssh client not found on PATH")?;
            let timeout_ms = input["timeout_ms"]
                .as_u64()
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .clamp(1_000, MAX_TIMEOUT_MS);
            run(ssh_command(&ssh, &profile, command)?, timeout_ms).await
        }
        other => bail!("Unknown SSH action `{other}` (expected run, save, list, delete)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(cmd: &Command) -> Vec<String> {
        cmd.as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn env(cmd: &Command, name: &str) -> Option<String> {
        let (_, value) = cmd.as_std().get_envs().find(|(key, _)| *key == name)?;
        value.map(|value| value.to_string_lossy().into_owned())
    }

    #[tokio::test]
    async fn profiles_are_saved_listed_without_passwords_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("db_connections.sqlite");
        let cwd = dir.path().to_string_lossy().into_owned();
        let call = |input: Value| execute_with_store(&store, input, &cwd);

        let saved = call(json!({"action": "save", "name": "test", "host": "root@10.0.0.1", "password": " s3cret "}))
            .await
            .unwrap();
        assert_eq!(saved["username"], "root");
        assert_eq!(saved["host"], "10.0.0.1");
        assert_eq!(saved["auth"], "password");
        call(
            json!({"action": "save", "name": "keys", "host": "build", "identity_file": "id_test"}),
        )
        .await
        .unwrap();
        let listed = call(json!({"action": "list"})).await.unwrap();
        assert!(!format!("{saved}{listed}").contains("s3cret"));
        assert_eq!(listed["connections"][0]["name"], "keys");
        assert_eq!(listed["connections"][0]["auth"], "key");
        assert_eq!(get(&store, "test").unwrap().password.unwrap(), " s3cret ");
        let key = get(&store, "keys").unwrap().identity_file.unwrap();
        assert_eq!(Path::new(&key), dir.path().join("id_test"));

        // Saving again without a password switches the profile to key login.
        call(json!({"action": "save", "name": "test", "host": "10.0.0.1"}))
            .await
            .unwrap();
        assert_eq!(get(&store, "test").unwrap().password, None);
        let deleted = call(json!({"action": "delete", "name": "test"})).await;
        assert_eq!(deleted.unwrap()["deleted"], true);
        let missing = call(json!({"name": "test", "command": "id"})).await;
        assert!(missing.unwrap_err().to_string().contains("not found"));
    }

    #[test]
    fn unusable_profiles_are_refused() {
        for input in [
            json!({"name": "a", "host": "-oProxyCommand=id"}),
            json!({"name": "a", "host": "root@-oProxyCommand=id"}),
            json!({"name": "a", "host": "h", "password": "p"}),
            json!({"name": "a", "host": "h", "username": "u", "password": "p", "identity_file": "k"}),
            json!({"name": "a", "host": "h", "port": 70000}),
            json!({"host": "h"}),
        ] {
            assert!(profile_from_input(&input, "/").is_err(), "{input}");
        }
    }

    #[test]
    fn password_stays_out_of_the_arguments_and_the_command_is_not_parsed() {
        let mut profile = Profile {
            name: "test".into(),
            host: "10.0.0.1".into(),
            port: Some(2222),
            username: Some("root".into()),
            password: Some("s3cret".into()),
            identity_file: None,
        };
        let cmd = ssh_command(Path::new("ssh"), &profile, "-oProxyCommand=id").unwrap();
        let shown = args(&cmd);
        assert!(!shown.iter().any(|arg| arg.contains("s3cret")));
        assert!(shown.windows(2).any(|pair| pair == ["-F", "none"]));
        assert!(shown.ends_with(
            &[
                "-p",
                "2222",
                "-l",
                "root",
                "10.0.0.1",
                "--",
                "-oProxyCommand=id"
            ]
            .map(str::to_owned)
        ));
        assert_eq!(env(&cmd, ASKPASS_ENV).as_deref(), Some("s3cret"));
        assert_eq!(env(&cmd, "SSH_ASKPASS_REQUIRE").as_deref(), Some("force"));

        profile.password = None;
        profile.identity_file = Some("/keys/id".into());
        let cmd = ssh_command(Path::new("ssh"), &profile, "id").unwrap();
        let shown = args(&cmd);
        assert!(shown.contains(&"BatchMode=yes".to_owned()) && !shown.contains(&"-F".to_owned()));
        assert!(shown.windows(2).any(|pair| pair == ["-i", "/keys/id"]));
        assert_eq!(env(&cmd, ASKPASS_ENV), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn results_keep_exit_codes_partial_output_and_the_size_limit() {
        let shell = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            cmd
        };
        let failed = run(shell("echo out; echo err >&2; exit 3"), 10_000).await;
        let failed = failed.unwrap();
        assert_eq!(failed["stdout"], "out");
        assert_eq!(failed["stderr"], "err");
        assert_eq!(failed["exit_code"], 3);
        assert_eq!(failed["success"], false);

        let late = run(shell("echo first; exec sleep 30"), 1_000)
            .await
            .unwrap();
        assert_eq!(late["stdout"], "first");
        assert_eq!(late["timed_out"], true);

        let large = run(shell("head -c 200000 /dev/zero | tr '\\0' x"), 10_000).await;
        let large = large.unwrap();
        assert_eq!(large["stdout"].as_str().unwrap().len(), MAX_OUTPUT_BYTES);
        assert_eq!(large["stdout_truncated"], true);
        assert_eq!(large["success"], true);
    }
}
