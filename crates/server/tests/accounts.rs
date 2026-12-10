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

const KEY: &str = "owner-access-key-0123456789";

fn server(root: &std::path::Path, key_login: bool) -> Router {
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
