//! A multi-user server keeps every account's data apart and only lets
//! signed-in accounts reach the API.
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use deepseek_code_server::bridge::accounts::{AccountsHost, AccountsOptions};
use deepseek_code_server::bridge::server_mode::AccessPolicy;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

#[path = "accounts/knowledge.rs"]
mod knowledge;
#[path = "accounts/peripheral.rs"]
mod peripheral;
#[path = "accounts/scheduled_tasks.rs"]
mod scheduled_tasks;

const KEY: &str = "owner-access-key-0123456789";

fn server(root: &std::path::Path, key_login: bool) -> Router {
    server_with(root, key_login, false)
}

fn server_with(root: &std::path::Path, key_login: bool, mcp_server: bool) -> Router {
    AccountsHost::open(AccountsOptions {
        root: root.to_path_buf(),
        https: false,
        key_login,
        static_dir: None,
        policy: AccessPolicy {
            keys: vec![KEY.into()],
            server_mode: true,
            allowed_origins: vec![],
            mcp_server: false,
        },
        permissions: Default::default(),
        mcp_server,
        mcp_public_url: None,
    })
    .unwrap()
    .router()
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn register(app: &Router, username: &str) -> (String, Value) {
    let (status, body) = call(
        app,
        "POST",
        "/api/auth/register",
        None,
        Some(json!({"username": username, "password": "correct horse"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (
        body["token"].as_str().unwrap().to_owned(),
        body["user"].clone(),
    )
}

async fn titles(app: &Router, token: &str) -> Vec<String> {
    let (status, body) = call(app, "GET", "/api/conversations", Some(token), None).await;
    assert_eq!(status, StatusCode::OK);
    body["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["title"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn accounts_have_separate_sessions_and_settings() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);

    let (alice, alice_user) = register(&app, "alice").await;
    let (bob, bob_user) = register(&app, "bob").await;
    assert_eq!(alice_user["role"], "admin");
    assert_eq!(bob_user["role"], "member");

    let (status, _) = call(
        &app,
        "POST",
        "/api/conversations",
        Some(&bob),
        Some(json!({"title": "bob's plan"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(titles(&app, &bob).await, vec!["bob's plan"]);
    assert!(titles(&app, &alice).await.is_empty());
    assert!(
        titles(&app, KEY).await.is_empty(),
        "the owner keeps the server's own data"
    );

    // Settings read the data directory through the global lookup; each account
    // must still get its own.
    let (status, body) = call(
        &app,
        "PUT",
        "/api/customization?section=prompts",
        Some(&bob),
        Some(json!({"system_prompt": {"mode": "append", "text": "Bob prefers short answers."}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, alice_settings) = call(&app, "GET", "/api/customization", Some(&alice), None).await;
    assert!(!alice_settings.to_string().contains("Bob prefers"));
    let (_, bob_settings) = call(&app, "GET", "/api/customization", Some(&bob), None).await;
    assert!(bob_settings.to_string().contains("Bob prefers"));

    let bob_dir = root
        .path()
        .join("accounts")
        .join(bob_user["id"].as_str().unwrap());
    let found = walk(&bob_dir)
        .into_iter()
        .any(|path| std::fs::read_to_string(&path).is_ok_and(|text| text.contains("Bob prefers")));
    assert!(found, "bob's prompt is stored under his own directory");
    let leaked = walk(root.path())
        .into_iter()
        .filter(|path| !path.starts_with(&bob_dir))
        .any(|path| std::fs::read_to_string(&path).is_ok_and(|text| text.contains("Bob prefers")));
    assert!(!leaked, "bob's prompt is stored nowhere else");
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[tokio::test(flavor = "multi_thread")]
async fn the_api_requires_a_signed_in_account() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    let (status, body) = call(&app, "GET", "/api/conversations", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthenticated");
    let (status, _) = call(&app, "GET", "/api/conversations", Some("dcu_forged"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (_, status_body) = call(&app, "GET", "/api/auth/status", None, None).await;
    assert_eq!(status_body["authenticated"], false);
    assert_eq!(status_body["registration_open"], true);
    assert_eq!(status_body["has_users"], false);

    let (status, body) = call(
        &app,
        "POST",
        "/api/auth/login",
        None,
        Some(json!({"username": "nobody", "password": "correct horse"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "invalid_credentials");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_administrators_manage_accounts() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    let (alice, _) = register(&app, "alice").await;
    let (bob, bob_user) = register(&app, "bob").await;
    let bob_id = bob_user["id"].as_str().unwrap();

    let (status, _) = call(&app, "GET", "/api/admin/users", Some(&bob), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = call(&app, "GET", "/api/admin/users", Some(&alice), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["users"].as_array().unwrap().len(), 2);

    // Closing registration blocks sign-up; an administrator can still add people.
    let (status, _) = call(
        &app,
        "PUT",
        "/api/admin/settings",
        Some(&alice),
        Some(json!({"registration_open": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &app,
        "POST",
        "/api/auth/register",
        None,
        Some(json!({"username": "carol", "password": "correct horse"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "registration_closed");
    let (status, _) = call(
        &app,
        "POST",
        "/api/admin/users",
        Some(&alice),
        Some(json!({"username": "carol", "password": "correct horse"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Disabling bob ends his login at once.
    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/api/admin/users/{bob_id}"),
        Some(&alice),
        Some(json!({"disabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", "/api/conversations", Some(&bob), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn key_login_can_be_hidden_without_locking_out_api_clients() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), false);
    let (_, status_body) = call(&app, "GET", "/api/auth/status", None, None).await;
    assert_eq!(status_body["key_login"], false);
    let (status, body) = call(
        &app,
        "POST",
        "/api/auth/login",
        None,
        Some(json!({"token": KEY})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "key_login_disabled");
    let (status, _) = call(&app, "GET", "/api/conversations", Some(KEY), None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn accounts_stay_in_their_workspace_but_the_owner_does_not() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    let (bob, bob_user) = register(&app, "bob").await;
    let workspace = root
        .path()
        .join("accounts")
        .join(bob_user["id"].as_str().unwrap())
        .join("workspace");

    for path in ["/etc", "~/.ssh", "../../..", "%2Fetc"] {
        let (status, body) = call(
            &app,
            "GET",
            &format!("/api/filesystem/tree?path={path}"),
            Some(&bob),
            None,
        )
        .await;
        let expected = if path == "%2Fetc" { "/etc" } else { path };
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_eq!(body["code"], "outside_workspace");
        assert!(body["error"].as_str().unwrap().starts_with(expected));
    }
    // Paths in JSON bodies are checked too, at any depth.
    let (status, body) = call(
        &app,
        "POST",
        "/api/terminal/create",
        Some(&bob),
        Some(json!({"cwd": "/tmp"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    std::fs::write(workspace.join("notes.md"), "hi").unwrap();
    let (status, body) = call(&app, "GET", "/api/filesystem/tree", Some(&bob), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.to_string().contains("notes.md"),
        "the default listing is the workspace: {body}"
    );
    let inside = workspace.join("notes.md");
    let (status, _) = call(
        &app,
        "GET",
        &format!(
            "/api/filesystem/tree?path={}",
            inside.parent().unwrap().display()
        ),
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let elsewhere = tempfile::tempdir().unwrap();
    let query = format!("/api/filesystem/tree?path={}", elsewhere.path().display());
    let (status, _) = call(&app, "GET", &query, Some(&bob), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, "GET", &query, Some(KEY), None).await;
    assert_eq!(status, StatusCode::OK, "the owner is not confined");
}

/// A raw request: status, headers and body text.
async fn send(app: &Router, request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, String) {
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    (
        parts.status,
        parts.headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn post_form(path: &str, cookie: Option<&str>, body: String) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    request.body(Body::from(body)).unwrap()
}

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const REDIRECT: &str = "https://client.example/callback";

/// Signs `username` in on the consent page and approves `workspace`; returns
/// the redirect the client receives.
async fn approve(
    app: &Router,
    client_id: &str,
    username: &str,
    workspace: Option<&str>,
) -> (StatusCode, String) {
    let query = form(&[
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", REDIRECT),
        ("code_challenge", CHALLENGE),
        ("code_challenge_method", "S256"),
        ("state", "s1"),
    ]);
    let authorize = format!("/api/mcp/oauth/authorize?{query}");
    // Arriving from the client's site, the browser sends no cookie: sign in first.
    let (status, _, page) = send(app, Request::get(&authorize).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains("Sign in") && page.contains("name=\"password\""),
        "{page}"
    );

    let (status, _, page) = send(
        app,
        post_form(
            "/api/mcp/oauth/authorize",
            None,
            form(&[
                ("decision", "signin"),
                ("query", &query),
                ("username", username),
                ("password", "wrong password"),
            ]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(page.contains("Wrong username or password"));

    let (status, headers, _) = send(
        app,
        post_form(
            "/api/mcp/oauth/authorize",
            None,
            form(&[
                ("decision", "signin"),
                ("query", &query),
                ("username", username),
                ("password", "correct horse"),
            ]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], authorize.as_str());
    let cookie = headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let (status, _, consent) = send(
        app,
        Request::get(&authorize)
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(consent.contains("Starting workspace"), "{consent}");
    assert!(consent.contains(&format!("<strong>{username}</strong>")), "{consent}");

    let mut fields = vec![
        ("decision", "allow"),
        ("client_id", client_id),
        ("redirect_uri", REDIRECT),
        ("code_challenge", CHALLENGE),
        ("code_challenge_method", "S256"),
        ("state", "s1"),
        ("mode", "code"),
    ];
    if let Some(workspace) = workspace {
        fields.push(("workspace", workspace));
    }
    let (status, headers, body) = send(
        app,
        post_form("/api/mcp/oauth/authorize", Some(&cookie), form(&fields)),
    )
    .await;
    let location = headers
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_owned());
    (status, location.unwrap_or(body))
}

async fn exchange(
    app: &Router,
    client: &deepseek_code_core::mcp::server::oauth::ClientCredentials,
    redirect: &str,
) -> String {
    let code = reqwest_free_query(redirect, "code");
    let (status, _, body) = send(
        app,
        post_form(
            "/api/mcp/oauth/token",
            None,
            form(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", REDIRECT),
                ("code_verifier", VERIFIER),
                ("client_id", &client.client_id),
                ("client_secret", &client.client_secret),
            ]),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn reqwest_free_query(url: &str, name: &str) -> String {
    url.split_once('?')
        .unwrap()
        .1
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .map(|v| urlencoding::decode(v).unwrap().into_owned())
        .unwrap()
}

async fn mcp(app: &Router, token: &str, message: Value) -> (StatusCode, Value) {
    mcp_in(app, token, None, message).await.0
}

/// One MCP request, in `session` when given; returns the reply and the session id.
async fn mcp_in(
    app: &Router,
    token: &str,
    session: Option<&str>,
    message: Value,
) -> ((StatusCode, Value), Option<String>) {
    let mut request = Request::post("/api/mcp/code/gemini")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    let request = request.body(Body::from(message.to_string())).unwrap();
    let (status, headers, body) = send(app, request).await;
    let session = headers
        .get("mcp-session-id")
        .map(|v| v.to_str().unwrap().to_owned());
    (
        (status, serde_json::from_str(&body).unwrap_or(Value::Null)),
        session,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn each_account_approves_its_own_mcp_clients() {
    let root = tempfile::tempdir().unwrap();
    let app = server_with(root.path(), true, true);
    let (admin, alice) = register(&app, "alice").await;
    let (_, bob) = register(&app, "bob").await;
    let client =
        deepseek_code_core::mcp::server::oauth::load_or_create_client(root.path()).unwrap();
    let workspace = |user: &Value| {
        root.path()
            .join("accounts")
            .join(user["id"].as_str().unwrap())
            .join("workspace")
            .canonicalize()
            .unwrap_or_else(|_| {
                root.path()
                    .join("accounts")
                    .join(user["id"].as_str().unwrap())
                    .join("workspace")
            })
    };

    // A folder outside the account is refused; the account's workspace is the default.
    let (status, page) = approve(&app, &client.client_id, "bob", Some("/etc")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{page}");
    let (status, redirect) = approve(&app, &client.client_id, "bob", None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        redirect.starts_with(REDIRECT) && redirect.contains("state=s1"),
        "{redirect}"
    );
    let bob_token = exchange(&app, &client, &redirect).await;

    let alice_workspace = workspace(&alice).to_string_lossy().into_owned();
    let (_, redirect) = approve(&app, &client.client_id, "alice", Some(&alice_workspace)).await;
    let alice_token = exchange(&app, &client, &redirect).await;

    // One store for the server, each grant naming its account.
    let grants = std::fs::read_to_string(root.path().join("mcp/server/grants.json")).unwrap();
    assert!(
        grants.contains(bob["id"].as_str().unwrap())
            && grants.contains(alice["id"].as_str().unwrap())
    );

    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}});
    let context = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "get_project_context", "arguments": {}}});
    let mut bob_session = None;
    for (token, user) in [(&bob_token, &bob), (&alice_token, &alice)] {
        let ((status, reply), session) = mcp_in(&app, token, None, initialize.clone()).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let ((status, reply), _) = mcp_in(&app, token, session.as_deref(), context.clone()).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        // Tools run in the account that approved the client.
        let text = reply.to_string();
        assert!(text.contains(user["id"].as_str().unwrap()), "{text}");
        if user == &bob {
            bob_session = session;
        }
    }
    // A confined account cannot create a workspace outside its own.
    let create = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "workspace_create", "arguments": {"name": "x", "path": root.path().join("elsewhere").to_string_lossy()}}});
    let ((status, reply), _) = mcp_in(&app, &bob_token, bob_session.as_deref(), create).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert!(!root.path().join("elsewhere").exists());
    // Without a path the workspace lands in the account's own.
    let create = json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "workspace_create", "arguments": {"name": "notes"}}});
    let ((status, reply), _) = mcp_in(&app, &bob_token, bob_session.as_deref(), create).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    assert!(workspace(&bob).join("notes").is_dir(), "{reply}");

    // Disabling bob ends his MCP access; alice keeps hers.
    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/api/admin/users/{}", bob["id"].as_str().unwrap()),
        Some(&admin),
        Some(json!({"disabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = mcp(&app, &bob_token, initialize.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = mcp(&app, &alice_token, initialize.clone()).await;
    assert_eq!(status, StatusCode::OK);
    // So does a password change.
    let (status, _) = call(
        &app,
        "POST",
        "/api/auth/password",
        Some(&admin),
        Some(json!({"current": "correct horse", "new": "battery staple"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = mcp(&app, &alice_token, initialize).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
