use super::*;
use axum::{http::StatusCode, routing::post, Json, Router};

#[tokio::test]
async fn login_requires_a_fresh_token_before_writing_state() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/open-apis", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/open-apis/auth/v3/tenant_access_token/internal",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["app_id"], "cli_fixture");
            let (status, payload) = match body["app_secret"].as_str().unwrap() {
                "accepted" => (
                    StatusCode::OK,
                    json!({"code":0,"tenant_access_token":"fixture-access-token"}),
                ),
                "blank" => (StatusCode::OK, json!({"code":0,"tenant_access_token":" "})),
                "missing" => (
                    StatusCode::OK,
                    json!({"tenant_access_token":"fixture-access-token"}),
                ),
                "bad-status" => (
                    StatusCode::BAD_GATEWAY,
                    json!({"code":0,"tenant_access_token":"fixture-access-token"}),
                ),
                _ => (
                    StatusCode::OK,
                    json!({"code":10014,"msg":"app secret invalid: rejected-secret"}),
                ),
            };
            (status, Json(payload))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let account = |secret: &str| FeishuAccount {
        app_id: "cli_fixture".into(),
        app_secret: secret.into(),
        verification_token: None,
    };
    let channel = FeishuChannel::new("lark", "Lark", &api, state.clone()).unwrap();
    for secret in ["rejected-secret", "blank", "missing", "bad-status"] {
        let error = channel.login(account(secret), None).await.unwrap_err();
        if secret == "rejected-secret" {
            let message = error.to_string();
            assert!(message.contains("10014") && message.contains("app secret invalid"));
            assert!(!message.contains(secret));
        }
        assert!(!state.path().exists());
    }
    channel
        .login(account("accepted"), Some("Global Lark"))
        .await
        .unwrap();
    let saved = state.get_account("lark", "cli_fixture").await.unwrap();
    assert_eq!(saved.display_name.as_deref(), Some("Global Lark"));
    let before = std::fs::read_to_string(state.path()).unwrap();
    assert!(!before.contains("fixture-access-token"));
    // Even when the last login cached a valid token, a bad replacement must not be saved.
    assert!(channel
        .login(account("rejected-secret"), Some("replacement"))
        .await
        .is_err());
    assert_eq!(std::fs::read_to_string(state.path()).unwrap(), before);
    server.abort();
}
