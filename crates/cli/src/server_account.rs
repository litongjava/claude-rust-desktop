//! `dcl server`: sign in to an account on a dc-server and chat with it from
//! the terminal. Without a login dcl keeps running on this computer; the
//! saved session lives in `config/server-login.json` of the data directory.
use anyhow::{bail, Context, Result};
use deepseek_code_core::{data_layout::DataLayout, runtime::RuntimePaths};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::args::ServerCommands;

const LOGIN_FILE: &str = "server-login.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Login {
    pub server: String,
    pub token: String,
    pub username: Option<String>,
}

fn login_file(data_dir: &Path) -> PathBuf {
    DataLayout::from_root(&data_dir).config_file(LOGIN_FILE)
}

pub fn saved(data_dir: &Path) -> Option<Login> {
    serde_json::from_slice(&std::fs::read(login_file(data_dir)).ok()?).ok()
}

fn save(data_dir: &Path, login: &Login) -> Result<()> {
    let path = login_file(data_dir);
    let dir = path.parent().context("config directory")?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(&serde_json::to_vec_pretty(login)?)?;
    file.persist(&path).map_err(|e| e.error)?;
    Ok(())
}

/// `dc.example.com` means https; loopback and private hosts may use http.
pub fn normalize_server(input: &str) -> Result<String> {
    let input = input.trim().trim_end_matches('/');
    if input.is_empty() {
        bail!("Enter the server address, such as https://dc.example.com");
    }
    let url = if input.starts_with("http://") || input.starts_with("https://") {
        input.to_owned()
    } else if input.starts_with("localhost")
        || input.starts_with("127.")
        || input.starts_with("[::1]")
    {
        format!("http://{input}")
    } else {
        format!("https://{input}")
    };
    reqwest::Url::parse(&url).with_context(|| format!("{input} is not a server address"))?;
    Ok(url)
}

fn client(timeout: Option<Duration>) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(15));
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    Ok(builder.build()?)
}

/// The server's `{error, code}` body as a message, or the HTTP status.
async fn failure(response: reqwest::Response) -> anyhow::Error {
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if status == reqwest::StatusCode::UNAUTHORIZED && body["code"] != "invalid_credentials" {
        return anyhow::anyhow!("Your server session has ended. Run `dcl server login` again.");
    }
    match body["error"].as_str() {
        Some(message) if message == "Chat model unavailable" => anyhow::anyhow!(
            "{message}. Add a model provider in the server's settings, or pick one with --chat-model provider::model."
        ),
        Some(message) => anyhow::anyhow!("{message}"),
        None => anyhow::anyhow!("The server answered {status}"),
    }
}

pub async fn run(paths: &RuntimePaths, command: &ServerCommands) -> Result<()> {
    let data_dir = &paths.data_dir;
    match command {
        ServerCommands::Login {
            server,
            username,
            password_stdin,
        } => {
            let server = normalize_server(server)?;
            let username = match username {
                Some(name) => name.clone(),
                None => read_line("Username: ").await?,
            };
            let password = if *password_stdin {
                read_stdin_line().await?
            } else if let Ok(password) = std::env::var("DCL_SERVER_PASSWORD") {
                password
            } else {
                tokio::task::spawn_blocking(|| read_hidden("Password: ")).await??
            };
            let login = sign_in(&server, username.trim(), &password).await?;
            save(data_dir, &login)?;
            command_eprintln!(
                "Signed in to {} as {}. Use `dcl server chat` to talk to your account there.",
                login.server,
                login.username.as_deref().unwrap_or("the server owner")
            );
        }
        ServerCommands::Logout => match saved(data_dir) {
            Some(login) => {
                // Forget the session locally even when the server is unreachable.
                let _ = client(Some(Duration::from_secs(10)))?
                    .post(format!("{}/api/auth/logout", login.server))
                    .bearer_auth(&login.token)
                    .send()
                    .await;
                std::fs::remove_file(login_file(data_dir))?;
                command_eprintln!(
                    "Signed out of {}. dcl runs on this computer again.",
                    login.server
                );
            }
            None => command_eprintln!("Not signed in to a server."),
        },
        ServerCommands::Status => match saved(data_dir) {
            Some(login) => {
                let status = auth_status(&login).await?;
                if status["authenticated"] == true {
                    let name = status["user"]["username"]
                        .as_str()
                        .unwrap_or("the server owner");
                    let role = if status["user"]["role"] == "admin" {
                        ", administrator"
                    } else {
                        ""
                    };
                    command_println!("Signed in to {} as {name}{role}.", login.server);
                } else {
                    command_println!(
                        "The session for {} has ended. Run `dcl server login {}` again.",
                        login.server,
                        login.server
                    );
                }
            }
            None => command_println!("Not signed in to a server. dcl runs on this computer."),
        },
        ServerCommands::Chat {
            prompt,
            conversation,
            mode,
            chat_model,
        } => {
            let login = saved(data_dir)
                .context("Not signed in to a server. Run `dcl server login URL` first.")?;
            let conversation = match conversation {
                Some(id) => id.clone(),
                None => start_conversation(&login, prompt.as_deref()).await?,
            };
            let model = match chat_model {
                Some(model) => Some(model.clone()),
                None => default_model(&login, &conversation).await?,
            };
            let mut chat = Chat {
                login,
                model,
                conversation,
                permission_mode: mode.clone(),
            };
            command_eprintln!(
                "Conversation {} on {}",
                chat.conversation,
                chat.login.server
            );
            match prompt {
                Some(prompt) => chat.turn(prompt, &mut std::io::stdout()).await?,
                None => chat.repl().await?,
            }
        }
    }
    Ok(())
}

pub async fn sign_in(server: &str, username: &str, password: &str) -> Result<Login> {
    let http = client(Some(Duration::from_secs(30)))?;
    let status: Value = http
        .get(format!("{server}/api/auth/status"))
        .send()
        .await
        .with_context(|| format!("Could not reach {server}"))?
        .json()
        .await
        .unwrap_or(Value::Null);
    if status["accounts"] != true {
        bail!("{server} does not have accounts. Sign in on its web page with the access token instead.");
    }
    let response = http
        .post(format!("{server}/api/auth/login"))
        .json(&json!({"username": username, "password": password}))
        .send()
        .await
        .with_context(|| format!("Could not reach {server}"))?;
    if !response.status().is_success() {
        return Err(failure(response).await);
    }
    let body: Value = response.json().await?;
    let token = body["token"]
        .as_str()
        .context("The server did not return a session")?;
    Ok(Login {
        server: server.to_owned(),
        token: token.to_owned(),
        username: body["user"]["username"].as_str().map(str::to_owned),
    })
}

async fn auth_status(login: &Login) -> Result<Value> {
    let response = client(Some(Duration::from_secs(15)))?
        .get(format!("{}/api/auth/status", login.server))
        .bearer_auth(&login.token)
        .send()
        .await
        .with_context(|| format!("Could not reach {}", login.server))?;
    Ok(response.json().await.unwrap_or(Value::Null))
}

pub async fn start_conversation(login: &Login, prompt: Option<&str>) -> Result<String> {
    let title: Option<String> = prompt.map(|p| p.chars().take(60).collect());
    let response = client(Some(Duration::from_secs(30)))?
        .post(format!("{}/api/conversations", login.server))
        .bearer_auth(&login.token)
        .json(&json!({"title": title}))
        .send()
        .await
        .with_context(|| format!("Could not reach {}", login.server))?;
    if !response.status().is_success() {
        return Err(failure(response).await);
    }
    let body: Value = response.json().await?;
    Ok(body["id"]
        .as_str()
        .context("The server did not return a conversation")?
        .to_owned())
}

/// The conversation's model, else the account's first enabled model on the
/// server, as the `provider::model` key the web app sends.
pub async fn default_model(login: &Login, conversation: &str) -> Result<Option<String>> {
    let http = client(Some(Duration::from_secs(30)))?;
    let get = |path: String| {
        http.get(format!("{}{path}", login.server))
            .bearer_auth(&login.token)
            .send()
    };
    if let Ok(response) = get(format!("/api/conversations/{conversation}")).await {
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if let Some(model) = body["model"].as_str().filter(|m| !m.is_empty()) {
            return Ok(Some(model.to_owned()));
        }
    }
    let response = get("/api/providers/models".into()).await?;
    if !response.status().is_success() {
        return Err(failure(response).await);
    }
    let body: Value = response.json().await?;
    Ok(body["models"]
        .as_array()
        .and_then(|models| models.first())
        .and_then(|model| {
            Some(format!(
                "{}::{}",
                encode_component(model["providerId"].as_str()?),
                model["id"].as_str()?
            ))
        }))
}

/// JavaScript's encodeURIComponent, which the web app uses for provider keys.
fn encode_component(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub struct Chat {
    pub login: Login,
    pub model: Option<String>,
    pub conversation: String,
    pub permission_mode: Option<String>,
}

impl Chat {
    async fn repl(&mut self) -> Result<()> {
        command_eprintln!("Type a message and press Enter. /exit or Ctrl+D quits.");
        loop {
            let line = match read_prompt_line("> ").await? {
                Some(line) => line,
                None => return Ok(()),
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line == "/exit" || line == "/quit" {
                return Ok(());
            }
            if let Err(error) = self.turn(line, &mut std::io::stdout()).await {
                command_eprintln!("Error: {error:#}");
            }
        }
    }

    /// Sends one message and writes the reply text to `out` as it streams.
    /// Tool activity and questions go to stderr.
    pub async fn turn(&mut self, message: &str, out: &mut dyn Write) -> Result<()> {
        let response = client(None)?
            .post(format!("{}/api/chat", self.login.server))
            .bearer_auth(&self.login.token)
            .json(&json!({
                "conversation_id": self.conversation,
                // The server keeps earlier turns; the request carries the new one.
                "messages": [{"role": "user", "content": message}],
                // Empty uses the conversation's model, then the server default.
                "model": self.model.as_deref().unwrap_or(""),
                "permission_mode": self.permission_mode,
            }))
            .send()
            .await
            .with_context(|| format!("Could not reach {}", self.login.server))?;
        if !response.status().is_success() {
            return Err(failure(response).await);
        }
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        let mut wrote_text = false;
        let mut error = None;
        'stream: while let Some(chunk) = stream.next().await {
            buffer.extend_from_slice(&chunk?);
            while let Some(end) = buffer.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=end).collect();
                let line = String::from_utf8_lossy(&line);
                let Some(data) = line.trim_end().strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim_start();
                if data == "[DONE]" {
                    break 'stream;
                }
                let Ok(event) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                match event["type"].as_str().unwrap_or("") {
                    "content_block_delta" if event["delta"]["type"] == "text_delta" => {
                        if let Some(text) = event["delta"]["text"].as_str() {
                            out.write_all(text.as_bytes())?;
                            out.flush()?;
                            wrote_text = !text.ends_with('\n');
                        }
                    }
                    "tool_use_start" => {
                        let title = event["display_title"]
                            .as_str()
                            .filter(|t| !t.is_empty())
                            .or(event["tool_name"].as_str())
                            .unwrap_or("Tool");
                        if wrote_text {
                            writeln!(out)?;
                            wrote_text = false;
                        }
                        command_eprintln!("● {title}");
                    }
                    "tool_use_done" if event["is_error"] == true => {
                        let name = event["tool_name"].as_str().unwrap_or("Tool");
                        command_eprintln!("  {name} failed");
                    }
                    "tool_permission" => self.answer_permission(&event).await?,
                    "error" => {
                        error = Some(
                            event["error"]
                                .as_str()
                                .or(event["message"].as_str())
                                .unwrap_or("The server stopped the turn")
                                .to_owned(),
                        );
                    }
                    _ => {}
                }
            }
        }
        if wrote_text {
            writeln!(out)?;
        }
        match error {
            Some(error) => bail!("{error}"),
            None => Ok(()),
        }
    }

    /// Asks in the terminal; without one the tool is denied.
    async fn answer_permission(&self, event: &Value) -> Result<()> {
        let tool = event["tool_name"].as_str().unwrap_or("A tool");
        let input = event["input"]["command"]
            .as_str()
            .or(event["input"]["file_path"].as_str())
            .or(event["input"]["path"].as_str())
            .map(|s| s.to_owned())
            .unwrap_or_else(|| event["input"].to_string().chars().take(160).collect());
        let behavior = if std::io::stdin().is_terminal() {
            let answer = read_prompt_line(&format!(
                "Allow {tool}: {input}? [y]es, [a]lways this session, [N]o: "
            ))
            .await?
            .unwrap_or_default();
            match answer.trim().to_lowercase().as_str() {
                "y" | "yes" => "allow",
                "a" | "always" if event["allow_session"] == true => "allow_session",
                "a" | "always" => "allow",
                _ => "deny",
            }
        } else {
            command_eprintln!(
                "Denied {tool}: no terminal to ask. Use --mode acceptEdits to allow edits."
            );
            "deny"
        };
        let response = client(Some(Duration::from_secs(30)))?
            .post(format!(
                "{}/api/conversations/{}/permission",
                self.login.server, self.conversation
            ))
            .bearer_auth(&self.login.token)
            .json(&json!({
                "request_id": event["request_id"],
                "tool_use_id": event["tool_use_id"],
                "behavior": behavior,
            }))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(failure(response).await);
        }
        Ok(())
    }
}

async fn read_line(prompt: &str) -> Result<String> {
    read_prompt_line(prompt).await?.context("No input")
}

/// One line from stdin after a prompt on stderr; `None` at end of input.
async fn read_prompt_line(prompt: &str) -> Result<Option<String>> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line)?;
        Ok(if read == 0 {
            None
        } else {
            Some(line.trim_end_matches(['\r', '\n']).to_owned())
        })
    })
    .await?
}

async fn read_stdin_line() -> Result<String> {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    })
    .await?
}

fn read_hidden(prompt: &str) -> Result<String> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    if !std::io::stdin().is_terminal() {
        bail!("No terminal to ask for the password. Use --password-stdin or DCL_SERVER_PASSWORD.");
    }
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    crossterm::terminal::enable_raw_mode()?;
    let result = (|| {
        let mut password = String::new();
        loop {
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Enter => return Ok(password),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    bail!("Sign-in cancelled")
                }
                KeyCode::Backspace => {
                    password.pop();
                }
                KeyCode::Char(c) => password.push(c),
                _ => {}
            }
        }
    })();
    let _ = crossterm::terminal::disable_raw_mode();
    eprintln!();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::{get, post},
        Json, Router,
    };

    fn authorized(headers: &HeaderMap) -> bool {
        headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer dcu_test")
    }

    async fn mock_server() -> String {
        let app = Router::new()
            .route("/api/auth/status", get(|| async { Json(json!({"accounts": true})) }))
            .route(
                "/api/auth/login",
                post(|Json(body): Json<Value>| async move {
                    if body["password"] == "correct horse" {
                        (StatusCode::OK, Json(json!({"token": "dcu_test", "user": {"username": "alice"}})))
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": "Wrong username or password.", "code": "invalid_credentials"})),
                        )
                    }
                }),
            )
            .route(
                "/api/conversations",
                post(|headers: HeaderMap| async move {
                    if !authorized(&headers) {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "Sign in first"})));
                    }
                    (StatusCode::OK, Json(json!({"id": "conv-1"})))
                }),
            )
            .route(
                "/api/conversations/{id}",
                get(|| async { Json(json!({"id": "conv-1", "model": ""})) }),
            )
            .route(
                "/api/providers/models",
                get(|| async { Json(json!({"models": [{"providerId": "team ds", "id": "deepseek-chat"}]})) }),
            )
            .route(
                "/api/chat",
                post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                    if !authorized(&headers) || body["conversation_id"] != "conv-1" || body["messages"][0]["content"] != "hi"
                        || body["model"] != "team%20ds::deepseek-chat"
                    {
                        return (StatusCode::UNAUTHORIZED, String::new());
                    }
                    let delta = |t: &str| json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": t}});
                    let body = format!(
                        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        delta("Hello, "),
                        json!({"type": "tool_use_start", "tool_name": "Read"}),
                        delta("alice")
                    );
                    (StatusCode::OK, body)
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{address}")
    }

    #[test]
    fn server_addresses_default_to_https_except_loopback() {
        assert_eq!(
            normalize_server("dc.example.com/").unwrap(),
            "https://dc.example.com"
        );
        assert_eq!(
            normalize_server("127.0.0.1:30190").unwrap(),
            "http://127.0.0.1:30190"
        );
        assert_eq!(
            normalize_server("http://10.0.0.2:8080").unwrap(),
            "http://10.0.0.2:8080"
        );
        assert!(normalize_server("  ").is_err());
    }

    #[tokio::test]
    async fn signs_in_saves_the_session_and_streams_a_reply() {
        let server = mock_server().await;
        let error = sign_in(&server, "alice", "wrong password")
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Wrong username or password.");

        let login = sign_in(&server, "alice", "correct horse").await.unwrap();
        assert_eq!(login.username.as_deref(), Some("alice"));
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &login).unwrap();
        assert_eq!(saved(dir.path()), Some(login.clone()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(login_file(dir.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let conversation = start_conversation(&login, Some("hi")).await.unwrap();
        let model = default_model(&login, &conversation).await.unwrap();
        assert_eq!(model.as_deref(), Some("team%20ds::deepseek-chat"));
        let mut chat = Chat {
            login,
            model,
            conversation,
            permission_mode: None,
        };
        let mut out = Vec::new();
        chat.turn("hi", &mut out).await.unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "Hello, \nalice\n");
    }

    #[tokio::test]
    async fn an_ended_session_says_how_to_sign_in_again() {
        let server = mock_server().await;
        let login = Login {
            server,
            token: "dcu_old".into(),
            username: None,
        };
        let error = start_conversation(&login, None).await.unwrap_err();
        assert!(error.to_string().contains("dcl server login"), "{error}");
    }
}
