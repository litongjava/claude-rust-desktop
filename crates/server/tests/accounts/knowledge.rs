use super::{call, register, server, Router, StatusCode, Value, KEY};
use deepseek_code_core::{data_layout::DataLayout, knowledge::KnowledgeBase};
use serde_json::json;

const BASE: &str = "/api/knowledge";

async fn request(
    app: &Router,
    method: &str,
    suffix: &str,
    body: Option<Value>,
    status: StatusCode,
) -> Value {
    let path = format!("{BASE}{suffix}");
    let (actual, value) = call(app, method, &path, Some(KEY), body).await;
    assert_eq!(actual, status, "{method} {path}: {value}");
    value
}

fn note() -> Value {
    json!({ "id": "note-1", "title": "Manual", "content": "", "tags": ["needle"], "links": [],
        "backlinks": [], "created_at": "2026-01-01", "updated_at": "2026-01-01", "source": "manual", "file_path": null })
}

#[tokio::test(flavor = "multi_thread")]
async fn nodes_round_trip() {
    let root = tempfile::tempdir().unwrap();
    let store = KnowledgeBase::new(DataLayout::from_root(root.path()).knowledge());
    let seed = store
        .import_markdown("seed.md", "A persisted note")
        .await
        .unwrap();
    let app = server(root.path(), true);
    let ok = StatusCode::OK;
    let list = request(&app, "GET", "", None, ok).await;
    assert_eq!(list[0]["id"], seed);
    let note = note();
    assert_eq!(
        request(&app, "POST", "", Some(note.clone()), ok).await,
        Value::Null
    );
    assert_eq!(request(&app, "GET", "/note-1", None, ok).await, note);
    assert_eq!(
        request(&app, "GET", "/search?q=NEEDLE", None, ok).await,
        json!([note])
    );

    let id = request(
        &app,
        "POST",
        "/import",
        Some(json!({"fileName":"paste.md", "content":"#tag [[note-1]]"})),
        ok,
    )
    .await;
    let imported = request(&app, "GET", &format!("/{}", id.as_str().unwrap()), None, ok).await;
    assert_eq!(imported["content"], "#tag [[note-1]]");
    assert_eq!(imported["title"], "paste");
    assert_eq!(imported["tags"], json!(["tag"]));
    let graph = request(&app, "GET", "/graph", None, ok).await;
    assert_eq!(graph["nodes"].as_array().unwrap().len(), 3);
    assert_eq!(
        graph["edges"],
        json!([{"source": id, "target": "note-1", "weight": 1.0}])
    );
    assert_eq!(
        request(&app, "DELETE", "/note-1", None, ok).await,
        Value::Null
    );
    store.load().await;
    assert!(store.get_node("note-1").await.is_none());
    assert!(store.get_node(id.as_str().unwrap()).await.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_bad_input_and_missing_nodes() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    for method in ["GET", "DELETE"] {
        let error = request(&app, method, "/missing", None, StatusCode::NOT_FOUND).await;
        assert_eq!(error["error"], "Knowledge node not found");
    }
    let mut blank = note();
    blank["title"] = " ".into();
    let mut invalid = note();
    invalid["id"] = "subdir/id".into();
    for (method, suffix, body) in [
        ("GET", "/search?q=%20", None),
        ("POST", "", Some(blank)),
        ("POST", "", Some(invalid)),
        (
            "POST",
            "/import",
            Some(json!({"fileName":"paste.md", "content":" "})),
        ),
        (
            "POST",
            "/import",
            Some(json!({"fileName":"dir/paste.md", "content":"text"})),
        ),
    ] {
        let error = request(&app, method, suffix, body, StatusCode::BAD_REQUEST).await;
        assert!(error["error"].as_str().is_some_and(|s| !s.is_empty()));
    }
    assert_eq!(
        request(&app, "GET", "", None, StatusCode::OK).await,
        json!([])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn requires_auth_and_isolates_accounts() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    for method in ["GET", "POST"] {
        let (status, _) = call(&app, method, BASE, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (member, _) = register(&app, "member").await;
    request(&app, "POST", "", Some(note()), StatusCode::OK).await;
    assert_eq!(
        call(&app, "GET", BASE, Some(&member), None).await,
        (StatusCode::OK, json!([]))
    );
}
