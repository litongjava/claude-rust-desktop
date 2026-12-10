use super::{call, register, server, Router, StatusCode, Value, KEY};
use serde_json::json;

const BASE: &str = "/api/scheduled-tasks";

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let (status, value) = call(app, method, path, Some(KEY), body).await;
    assert_eq!(status, expected, "{method} {path}: {value}");
    value
}

fn task() -> Value {
    json!({"name":"Daily", "description":"Test", "cronExpression":"0 9 * * *", "taskType":"system",
        "taskConfig":"echo scheduler-check", "conversationId":null, "isEnabled":false})
}

#[tokio::test(flavor = "multi_thread")]
async fn manages_tasks_and_run_history() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    let ok = StatusCode::OK;
    let row = request(&app, "POST", BASE, Some(task()), ok).await;
    let path = format!("{BASE}/{}", row["id"].as_str().unwrap());
    assert_eq!(row["name"], "Daily");
    assert_eq!(row["cron_expression"], "0 9 * * *");
    assert_eq!(row["is_enabled"], false);
    assert!(row["next_run_at"].is_string());
    assert_eq!(request(&app, "GET", BASE, None, ok).await, json!([row]));
    assert_eq!(
        request(
            &app,
            "PATCH",
            &path,
            Some(json!({"name":"Weekly", "cronExpression":"15 8 * * 1", "isEnabled":true})),
            ok
        )
        .await,
        Value::Null
    );
    let list = request(&app, "GET", BASE, None, ok).await;
    assert_eq!(list[0]["is_enabled"], true);
    assert_eq!(list[0]["name"], "Weekly");
    assert_eq!(list[0]["cron_expression"], "15 8 * * 1");
    request(&app, "PATCH", &path, Some(json!({"isEnabled":false})), ok).await;
    let disabled = request(&app, "GET", BASE, None, ok).await;
    assert_eq!(disabled[0]["is_enabled"], false);
    assert_eq!(disabled[0]["next_run_at"], list[0]["next_run_at"]);
    let result = request(&app, "POST", &format!("{path}/run"), None, ok).await;
    assert!(result
        .as_str()
        .unwrap()
        .contains("Task executed: success=true"));
    let history = request(&app, "GET", &format!("{path}/runs?limit=1"), None, ok).await;
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(history[0]["task_id"], row["id"]);
    assert_eq!(history[0]["status"], "success");
    assert_eq!(
        history[0]["output"].as_str().unwrap().trim(),
        "scheduler-check"
    );
    assert_eq!(request(&app, "DELETE", &path, None, ok).await, Value::Null);
    assert_eq!(request(&app, "GET", BASE, None, ok).await, json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_invalid_schedules_and_unknown_ids() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    for (method, suffix, body) in [
        ("PATCH", "", Some(json!({"isEnabled":true}))),
        ("DELETE", "", None),
        ("POST", "/run", None),
        ("GET", "/runs", None),
    ] {
        let missing = request(
            &app,
            method,
            &format!("{BASE}/missing{suffix}"),
            body,
            StatusCode::NOT_FOUND,
        )
        .await;
        assert_eq!(missing["error"], "Scheduled task not found");
    }
    let mut invalid = task();
    invalid["cronExpression"] = "0-70 * * * *".into();
    let error = request(&app, "POST", BASE, Some(invalid), StatusCode::BAD_REQUEST).await;
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("Invalid schedule"));
    let row = request(&app, "POST", BASE, Some(task()), StatusCode::OK).await;
    let path = format!("{BASE}/{}", row["id"].as_str().unwrap());
    request(
        &app,
        "PATCH",
        &path,
        Some(json!({"cronExpression":"not cron"})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(
        request(&app, "GET", BASE, None, StatusCode::OK).await,
        json!([row])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn requires_auth_and_respects_account_scope() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    for method in ["GET", "POST"] {
        assert_eq!(
            call(&app, method, BASE, None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    let (token, _) = register(&app, "member").await;
    assert_eq!(
        call(&app, "POST", BASE, Some(&token), Some(task())).await.0,
        StatusCode::FORBIDDEN
    );
    let mut prompt = task();
    prompt["taskType"] = "prompt".into();
    assert_eq!(
        call(&app, "POST", BASE, Some(&token), Some(prompt)).await.0,
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "GET", BASE, None, StatusCode::OK).await,
        json!([])
    );
}
