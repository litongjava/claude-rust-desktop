//! dcd-server's remote MCP endpoint through a real Bridge: OAuth metadata, the
//! consent form, the code exchange with PKCE, mode-bound tokens, and MCP calls.

use deepseek_desktop_tauri_lib::bridge::server_mode::ServeOptions;
use deepseek_desktop_tauri_lib::bridge::BridgeServer;
use deepseek_desktop_tauri_lib::runtime::RuntimePaths;
use serde_json::{json, Value};

const TOKEN: &str = "mcp-endpoint-test-token-0123456789";

async fn start(enable: bool) -> (tempfile::TempDir, String, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let workspace = dir.path().join("work").canonicalize().unwrap_or_else(|_| {
        std::fs::create_dir_all(dir.path().join("work")).unwrap();
        dir.path().join("work").canonicalize().unwrap()
    });
    std::fs::write(workspace.join("note.txt"), "remote read ok\n").unwrap();
    let paths = RuntimePaths::new(data.clone()).unwrap();
    let db = paths.open_database().unwrap();
    std::fs::create_dir_all(data.join("mcp/server")).unwrap();
    std::fs::write(
        data.join("mcp/server/config.json"),
        json!({"workspace_roots": [workspace]}).to_string(),
    )
    .unwrap();
    let bridge = BridgeServer::new(data, db);
    let port = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut options = ServeOptions::local(port);
    options.try_next_ports = false;
    options.access_token = Some(TOKEN.into());
    options.enable_mcp_server = enable;
    tokio::spawn(async move { bridge.serve(options).await });
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    for _ in 0..100 {
        if client
            .get(format!("{base}/health"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return (dir, base, workspace);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("server did not start");
}

fn challenge(verifier: &str) -> String {
    deepseek_code_core::mcp::server::oauth::pkce_challenge(verifier)
}

#[tokio::test]
async fn disabled_endpoint_is_not_served() {
    let (_dir, base, _) = start(false).await;
    let client = reqwest::Client::new();
    let response = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401, "falls under the normal API auth");
    let metadata = client
        .get(format!("{base}/.well-known/oauth-authorization-server"))
        .send()
        .await
        .unwrap();
    assert_ne!(metadata.status(), 200);
}

#[tokio::test]
async fn oauth_flow_and_mcp_calls() {
    let (dir, base, workspace) = start(true).await;
    let data = dir.path().join("data");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let credentials = deepseek_code_core::mcp::server::oauth::load_or_create_client(&data).unwrap();

    // Unauthenticated calls point at the resource metadata.
    let response = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .header("x-forwarded-proto", "https")
        .header("host", "mcp.example")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    let header = response.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        header.contains("resource_metadata=\"https://mcp.example/.well-known/oauth-protected-resource/api/mcp/code/gemini\""),
        "{header}"
    );
    let resource: Value = client
        .get(format!(
            "{base}/.well-known/oauth-protected-resource/api/mcp/code/gemini"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(resource["resource"]
        .as_str()
        .unwrap()
        .ends_with("/api/mcp/code/gemini"));
    let metadata: Value = client
        .get(format!("{base}/.well-known/oauth-authorization-server"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        metadata["code_challenge_methods_supported"],
        json!(["S256"])
    );

    // The bare mode path is not the MCP endpoint; it stays behind the API auth.
    let bare = client
        .post(format!("{base}/api/mcp/code"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(bare.status(), 401);
    assert!(!bare.headers().contains_key("www-authenticate"));

    // Server management stays behind the access token.
    let servers = client
        .get(format!("{base}/api/mcp/servers"))
        .send()
        .await
        .unwrap();
    assert_eq!(servers.status(), 401);

    // Consent page, then approval with the server access token.
    let verifier = "a-very-long-pkce-verifier-0123456789-0123456789";
    let redirect = "https://client.example/callback";
    let page = client
        .get(format!("{base}/api/mcp/oauth/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", credentials.client_id.as_str()),
            ("redirect_uri", redirect),
            ("code_challenge", challenge(verifier).as_str()),
            ("code_challenge_method", "S256"),
            ("state", "xyz"),
            ("resource", &format!("{base}/api/mcp/code/gemini")),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    let html = page.text().await.unwrap();
    assert!(
        html.contains("name=\"access_token\""),
        "not signed in, so the token is asked"
    );

    let form = |token: &str, decision: &str| {
        vec![
            ("client_id".to_owned(), credentials.client_id.clone()),
            ("redirect_uri".to_owned(), redirect.to_owned()),
            ("code_challenge".to_owned(), challenge(verifier)),
            ("code_challenge_method".to_owned(), "S256".to_owned()),
            ("state".to_owned(), "xyz".to_owned()),
            ("mode".to_owned(), "code".to_owned()),
            (
                "workspace".to_owned(),
                workspace.to_string_lossy().into_owned(),
            ),
            ("access_token".to_owned(), token.to_owned()),
            ("decision".to_owned(), decision.to_owned()),
        ]
    };
    let wrong = client
        .post(format!("{base}/api/mcp/oauth/authorize"))
        .form(&form("wrong", "allow"))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let denied = client
        .post(format!("{base}/api/mcp/oauth/authorize"))
        .form(&form("", "deny"))
        .send()
        .await
        .unwrap();
    let location = denied.headers()["location"].to_str().unwrap().to_owned();
    assert!(
        location.starts_with(redirect)
            && location.contains("error=access_denied")
            && location.contains("state=xyz"),
        "{location}"
    );

    let approved = client
        .post(format!("{base}/api/mcp/oauth/authorize"))
        .form(&form(TOKEN, "allow"))
        .send()
        .await
        .unwrap();
    assert!(approved.status().is_redirection(), "{}", approved.status());
    let location = reqwest::Url::parse(approved.headers()["location"].to_str().unwrap()).unwrap();
    let pairs: std::collections::HashMap<_, _> = location.query_pairs().into_owned().collect();
    assert_eq!(pairs["state"], "xyz");
    let code = pairs["code"].clone();

    // Code exchange with client_secret_basic.
    let tokens: Value = client
        .post(format!("{base}/api/mcp/oauth/token"))
        .basic_auth(&credentials.client_id, Some(&credentials.client_secret))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let access = tokens["access_token"]
        .as_str()
        .expect("access token")
        .to_owned();
    assert_eq!(tokens["token_type"], "Bearer");
    // The code is single use.
    let reuse = client
        .post(format!("{base}/api/mcp/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect),
            ("code_verifier", verifier),
            ("client_id", credentials.client_id.as_str()),
            ("client_secret", credentials.client_secret.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(reuse.status(), 400);

    // The token is bound to its mode.
    let other = client
        .post(format!("{base}/api/mcp/pi/gemini"))
        .bearer_auth(&access)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 403);
    // The server access token is not an MCP token.
    let server_token = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .bearer_auth(TOKEN)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(server_token.status(), 401);

    // MCP session.
    let init = client.post(format!("{base}/api/mcp/code/gemini")).bearer_auth(&access)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}))
        .send().await.unwrap();
    assert_eq!(init.status(), 200);
    let session = init.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let body: Value = init.json().await.unwrap();
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18");

    let notified = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .bearer_auth(&access)
        .header("mcp-session-id", &session)
        .json(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .send()
        .await
        .unwrap();
    assert_eq!(notified.status(), 202);

    let missing = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .bearer_auth(&access)
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 400);
    let unknown = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .bearer_auth(&access)
        .header("mcp-session-id", "nope")
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);
    // A session the server lost (restart) is resumed under the client's id.
    let lost = "0b5c3f4e-2d7a-4f63-9a51-3c1f1d6e8a90";
    let resumed = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .bearer_auth(&access)
        .header("mcp-session-id", lost)
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resumed.status(), 200);
    assert_eq!(resumed.headers()["mcp-session-id"], lost);
    let resumed: Value = resumed.json().await.unwrap();
    assert!(resumed["result"]["tools"]
        .as_array()
        .is_some_and(|t| !t.is_empty()));
    // Without a valid token nothing is resumed.
    let stranger = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .header("mcp-session-id", lost)
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(stranger.status(), 401);

    let list: Value = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .bearer_auth(&access)
        .header("mcp-session-id", &session)
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        names.contains(&"get_project_context") && names.contains(&"Read"),
        "{names:?}"
    );

    let read: Value = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .bearer_auth(&access)
        .header("mcp-session-id", &session)
        .json(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "Read", "arguments": {"file_path": workspace.join("note.txt")}}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read["result"]["isError"], false, "{read}");
    assert!(read["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("remote read ok"));

    let context: Value = client.post(format!("{base}/api/mcp/code/gemini")).bearer_auth(&access).header("mcp-session-id", &session)
        .json(&json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "get_project_context"}}))
        .send().await.unwrap().json().await.unwrap();
    let text = context["result"]["content"][0]["text"].as_str().unwrap();
    let value: Value = serde_json::from_str(text).unwrap();
    assert_eq!(value["workspace"], json!(workspace));

    // Refresh rotates the pair.
    let refreshed: Value = client
        .post(format!("{base}/api/mcp/oauth/token"))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", tokens["refresh_token"].as_str().unwrap()),
            ("client_id", credentials.client_id.as_str()),
            ("client_secret", credentials.client_secret.as_str()),
        ])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(refreshed["access_token"].is_string());
    let stale = client
        .post(format!("{base}/api/mcp/code/gemini"))
        .bearer_auth(&access)
        .header("mcp-session-id", &session)
        .json(&json!({"jsonrpc": "2.0", "id": 5, "method": "ping"}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 401);
}
