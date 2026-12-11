use super::*;
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

type Calls = Arc<Mutex<Vec<Value>>>;

pub(crate) async fn mock() -> (Backend, Calls) {
    async fn command(State(calls): State<Calls>, Json(body): Json<Value>) -> Json<Value> {
        calls.lock().unwrap().push(body.clone());
        let (mut ok, mut msg) = (true, "");
        let data = match body["method"].as_str().unwrap() {
            "commands" => {
                let steps = body["params"]["commands"].as_array().unwrap();
                let mut results = Vec::new();
                for (index, step) in steps.iter().enumerate() {
                    let method = step.as_object().unwrap().keys().next().unwrap();
                    let success = method != "wait_for_text";
                    results.push(json!({"index":index,"command":method,"ok":success}));
                    if !success {
                        ok = false;
                        msg = "text not found";
                        if body["params"]["stopOnError"] == true {
                            break;
                        }
                    }
                }
                json!({"count":results.len(),"notExecuted":steps.len()-results.len(),"results":results})
            }
            "wait_for_load" => {
                tokio::time::sleep(Duration::from_secs(4)).await;
                json!({})
            }
            "get_browser_state" => {
                json!({"text":"界".repeat(5000),"indicesUsable":false,"environmentIdentity":"noise"})
            }
            "get_url" => json!({"url":"about:blank"}),
            _ => json!({"title":"Fixture"}),
        };
        Json(json!({"ok":ok,"code":if ok { 1 } else { 0 },"msg":msg,"data":data}))
    }
    let calls = Calls::default();
    let app = Router::new()
        .route("/playwright/command", post(command))
        .route(
            "/playwright/health",
            get(|| async { Json(json!({"ok":true,"data":{"name":"playwright-server"}})) }),
        )
        .with_state(calls.clone());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    (Backend::new(&base, None).unwrap(), calls)
}

#[tokio::test]
async fn single_command_and_session_binding() {
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert!(b
        .execute(root, "A", &json!({"method":"get_title"}))
        .await
        .is_err());
    let result = b
        .execute(
            root,
            "A",
            &json!({"method":"get_title","task_id":"9007199254740993"}),
        )
        .await
        .unwrap();
    assert!(result.contains("title: Fixture"));
    let reopened = Backend::new(&b.base, None).unwrap();
    reopened
        .execute(root, "A", &json!({"method":"get_url"}))
        .await
        .unwrap();
    assert!(reopened
        .execute(root, "A", &json!({"method":"close","task_id":50}))
        .await
        .is_err());
    reopened
        .execute(root, "B", &json!({"method":"start"}))
        .await
        .unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[0],
        json!({"id":"9007199254740993","method":"get_title","params":{},"responseMode":"compact"})
    );
    assert_eq!(calls[1]["id"], calls[0]["id"]);
    assert_ne!(calls[2]["id"], calls[0]["id"]);
}

#[tokio::test]
async fn ordered_steps_stop_or_continue() {
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir().unwrap();
    for (methods, keep, count, ok) in [
        (["get_title", "get_url", "get_title"], false, 3, true),
        (["get_title", "wait_for_text", "get_url"], false, 2, false),
        (["get_title", "wait_for_text", "get_url"], true, 3, false),
    ] {
        let steps = methods.map(|m| json!({m:{}}));
        let result = b
            .execute(
                tmp.path(),
                "A",
                &json!({"steps":steps,"keep_going":keep,"task_id":33}),
            )
            .await;
        assert_eq!(result.is_ok(), ok);
        let text = result.unwrap_or_else(|e| e.to_string());
        assert!(text.contains(&format!("count: {count}")));
        if !ok {
            assert!(text.contains("[1] wait_for_text FAILED"));
        }
        assert_eq!(
            calls.lock().unwrap().last().unwrap()["params"],
            json!({"commands":steps,"stopOnError":!keep})
        );
    }
    assert_eq!(calls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn timeout_does_not_replay() {
    let (mut b, calls) = mock().await;
    b.timeout = Duration::from_millis(250);
    let tmp = tempfile::tempdir().unwrap();
    let error = b
        .execute(
            tmp.path(),
            "T",
            &json!({"method":"wait_for_load","task_id":9}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("outcome unknown"));
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn compact_state_spills_complete_text() {
    let (b, _) = mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let text = b
        .execute(
            tmp.path(),
            "S",
            &json!({"method":"get_browser_state","task_id":10}),
        )
        .await
        .unwrap();
    let (preview, path) = text.split_once("\n[truncated; full output: ").unwrap();
    assert_eq!(preview.chars().count(), 4000);
    let full = std::fs::read_to_string(path.strip_suffix(']').unwrap()).unwrap();
    assert!(full.contains("indicesUsable: false"));
    assert!(full.contains(&"界".repeat(5000)));
    assert!(!full.contains("environmentIdentity"));
}

#[tokio::test]
async fn discovery_and_admission_do_not_start_a_task() {
    let (mut b, calls) = mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let config = json!({"host":"config-host","port":10055});
    assert_eq!(
        http::endpoint(None, None, &config).unwrap(),
        "http://config-host:10055"
    );
    assert_eq!(
        http::endpoint(Some("::1".into()), Some("10050".into()), &config).unwrap(),
        "http://[::1]:10050"
    );
    assert!(b.reachable().await);
    b.host_task = Some(123);
    for input in [
        json!({"task_id":456,"method":"start"}),
        json!({"steps":[{"get_url":{}},{"shutdown":{}}]}),
        json!({"method":"close","params":{"closeBrowser":true}}),
    ] {
        assert!(b.execute(tmp.path(), "H", &input).await.is_err());
    }
    assert!(calls.lock().unwrap().is_empty());
    b.execute(tmp.path(), "H", &json!({"method":"get_title"}))
        .await
        .unwrap();
    assert_eq!(calls.lock().unwrap()[0]["id"], "123");
}

#[tokio::test]
#[ignore = "requires a running dsb service and creates its own browser task"]
async fn live_owned_blank_page() -> Result<()> {
    let mut b = Backend::discover()?;
    b.host_task = None; // Never operate on a manual round's inherited ID.
    let tmp = tempfile::tempdir()?;
    let start = b
        .execute(
            tmp.path(),
            "live",
            &json!({"method":"start","params":{"headless":true}}),
        )
        .await?;
    println!("{}", start.lines().next().unwrap_or_default());
    let state = b
        .execute(
            tmp.path(),
            "live",
            &json!({"steps":[{"go_to_url":{"url":"about:blank"}},{"get_browser_state":{}}]}),
        )
        .await;
    let close = b
        .execute(tmp.path(), "live", &json!({"method":"close"}))
        .await?;
    println!("{}", close.lines().next().unwrap_or_default());
    let state = state?;
    ensure!(
        state.contains("[1] get_browser_state OK") && state.contains("about:blank"),
        "No about:blank state in {state}"
    );
    println!("Verified get_browser_state for about:blank after navigation");
    Ok(())
}
