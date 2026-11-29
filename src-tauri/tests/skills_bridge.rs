use deepseek_desktop_tauri_lib::{
    bridge::BridgeServer,
    runtime::{RuntimePaths, SessionStore},
    skills::SkillsManager,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[tokio::test]
async fn skills_bridge_streams_with_permissions_rejects_disabled_and_supports_explicit_stop() {
    deepseek_desktop_tauri_lib::config::OrchestrationConfig::init_global().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let app = axum::Router::new().route("/v1/chat/completions", axum::routing::post(move |axum::Json(body):axum::Json<Value>| { let calls = calls.clone(); async move {
        calls.fetch_add(1, Ordering::SeqCst);
        let messages = body["messages"].as_array().unwrap();
        assert!(messages[0]["content"].as_str().unwrap().contains("bridge skill marker"));
        // The prompt may follow attached context, in a string or in text blocks.
        let cancel = messages.iter().any(|m| m["role"] == "user" && m["content"].to_string().contains("cancel this"));
        let (delta, finish) = if messages.iter().any(|m| m["role"] == "tool") {
            (json!({"content":"skill execution completed"}), "stop")
        } else {
            let (shell, command) = if cfg!(windows) {
                ("powershell", if cancel { "Set-Content started.txt ready; Start-Sleep -Milliseconds 2000; Set-Content late.txt unexpected" } else { "Set-Content approved.txt done" })
            } else { ("sh", if cancel { "echo ready > started.txt; sleep 2; echo unexpected > late.txt" } else { "echo done > approved.txt" }) };
            (json!({"content":"partial skill evidence", "tool_calls":[{"index":0,"id":"bash-call","type":"function","function":{"name":"Bash","arguments":json!({"shell":shell,"command":command,"timeout":10000}).to_string()}}]}), "tool_calls")
        };
        let stream = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]}));
        ([("content-type","text/event-stream")],stream)
    }}));
    let model_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model_addr = model_listener.local_addr().unwrap();
    let model = tokio::spawn(async move {
        axum::serve(model_listener, app).await.unwrap();
    });
    let config = json!({"providers":[{"id":"fixture","name":"Fixture","provider_type":"openai","api_key":"test","base_url":format!("http://{model_addr}"),"enabled":true,"is_default":true,"settings":{},"supports_web_search":false,"models":[{"id":"fixture-model","name":"Fixture","enabled":true,"max_tokens":1000,"supports_vision":false,"supports_tools":true,"supports_streaming":true}]}]});
    deepseek_code_core::data_layout::write_config_file(
        dir.path().join("config/config.json"),
        config.to_string(),
    )
    .unwrap();
    let skills = SkillsManager::with_path(dir.path().join("skills"));
    let skill = skills
        .create_skill(
            "bridge-fixture",
            "fixture",
            "---\nname: bridge-fixture\ndescription: fixture\n---\nbridge skill marker",
        )
        .unwrap();
    std::fs::write(dir.path().join("outside-secret.txt"), "private").unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let db = paths.open_database().unwrap();
    let sessions = SessionStore::new(db.clone());
    let conversation = sessions
        .create(dir.path(), "fixture-model", "fixture")
        .unwrap();
    let bridge = BridgeServer::new(dir.path().into(), db.clone());
    let key = bridge.get_api_key().to_string();
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let server = tokio::spawn(async move {
        bridge.start(port).await.unwrap();
    });
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if client.get(format!("{base}/health")).send().await.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let endpoint = format!("{base}/api/skills/{}", urlencoding::encode(&skill.id));
    let escape = client
        .get(format!("{endpoint}/file"))
        .header("x-api-key", &key)
        .query(&[("path", "../../outside-secret.txt")])
        .send()
        .await
        .unwrap();
    assert_eq!(escape.status(), reqwest::StatusCode::BAD_REQUEST);
    let disabled = client
        .patch(format!("{endpoint}/toggle"))
        .header("x-api-key", &key)
        .json(&json!({"enabled":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled.json::<Value>().await.unwrap()["ok"], true);
    let request = json!({"input":"do this","conversation_id":conversation,"model":"fixture-model","provider_id":"fixture","workspace_path":dir.path()});
    let rejected = client
        .post(format!("{endpoint}/execute"))
        .header("x-api-key", &key)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    client
        .patch(format!("{endpoint}/toggle"))
        .header("x-api-key", &key)
        .json(&json!({"enabled":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(format!("{base}/api/conversations/{conversation}/warm"))
        .header("x-api-key", &key)
        .json(&json!({"permission_mode":"ask_permissions"}))
        .send()
        .await
        .unwrap();
    let mut response = client
        .post(format!("{endpoint}/execute"))
        .header("x-api-key", &key)
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let mut buffer = String::new();
    let mut approved = false;
    while let Some(chunk) = response.chunk().await.unwrap() {
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        if !approved {
            for line in buffer
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
            {
                if let Ok(event) = serde_json::from_str::<Value>(line) {
                    if event["type"] == "tool_permission" {
                        let result = client.post(format!("{base}/api/conversations/{conversation}/permission")).header("x-api-key", &key).json(&json!({"request_id":event["request_id"],"tool_use_id":event["tool_use_id"],"behavior":"allow"})).send().await.unwrap();
                        assert!(result.status().is_success());
                        approved = true;
                        break;
                    }
                }
            }
        }
    }
    assert!(approved && buffer.contains("skill execution completed"));
    assert!(dir.path().join("approved.txt").exists());
    let cancel_id = sessions
        .create(dir.path(), "fixture-model", "fixture")
        .unwrap();
    client
        .post(format!("{base}/api/conversations/{cancel_id}/warm"))
        .header("x-api-key", &key)
        .json(&json!({"permission_mode":"bypass_permissions"}))
        .send()
        .await
        .unwrap();
    let response = client.post(format!("{endpoint}/execute")).header("x-api-key", &key).json(&json!({"input":"cancel this","conversation_id":cancel_id,"model":"fixture-model","provider_id":"fixture","workspace_path":dir.path()})).send().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !dir.path().join("started.txt").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    drop(response);
    // Skills share the durable chat collector. Closing an observer is not Stop.
    let stopped: Value = client
        .post(format!("{base}/api/conversations/{cancel_id}/stop-generation"))
        .header("x-api-key", &key)
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(stopped["stopped"], true);
    assert_eq!(stopped["settled"], true);
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    assert!(
        !dir.path().join("late.txt").exists(),
        "Explicit Stop left the child process running"
    );
    let rows = db.open_session(&cancel_id).unwrap().read(|r|r.messages()).unwrap();
    assert!(
        rows.iter()
            .any(|row| row.role == "assistant" && row.content.contains("partial skill evidence")),
        "Disconnect lost the partial assistant trajectory"
    );
    server.abort();
    model.abort();
}


#[tokio::test]
async fn skills_management_contract_persists_changes_and_reports_failures() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let bridge = BridgeServer::new(dir.path().into(), paths.open_database().unwrap());
    let key = bridge.get_api_key().to_string();
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let server = tokio::spawn(async move {
        bridge.start(port).await.unwrap();
    });
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if client.get(format!("{base}/health")).send().await.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let list_url = format!("{base}/api/skills");
    let payload = json!({"name":"management-fixture","description":"Fixture", "content":"---\nname: management-fixture\ndescription: Fixture\nenabled: false\n---\nInstructions"});
    let created = client
        .post(&list_url)
        .header("x-api-key", &key)
        .json(&payload)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(created["id"].as_str().unwrap().starts_with("skill_"));
    assert_eq!(created["enabled"], false);
    assert_eq!(created["isExample"], false);
    assert_eq!(created["source"], "user");
    assert!(created["sourceDir"].is_string());
    let endpoint = format!("{list_url}/{}", created["id"].as_str().unwrap());
    let list = client
        .get(&list_url)
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(list["skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == created["id"]));
    let duplicate = client
        .post(&list_url)
        .header("x-api-key", &key)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(duplicate.json::<Value>().await.unwrap()["error"].is_string());
    client.patch(&endpoint).header("x-api-key", &key).json(&json!({"name":"updated-fixture","description":"Updated", "content":"Updated instructions"})).send().await.unwrap().error_for_status().unwrap();
    client
        .patch(format!("{endpoint}/toggle"))
        .header("x-api-key", &key)
        .json(&json!({"enabled":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let detail = client
        .get(&endpoint)
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(detail["name"], "updated-fixture");
    assert_eq!(detail["description"], "Updated");
    assert_eq!(detail["enabled"], true);
    assert!(detail["content"]
        .as_str()
        .unwrap()
        .contains("Updated instructions"));
    client
        .delete(&endpoint)
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        client
            .get(&endpoint)
            .header("x-api-key", &key)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    for suffix in ["", "/toggle"] {
        let failure = client
            .patch(format!("{endpoint}{suffix}"))
            .header("x-api-key", &key)
            .json(&json!({"enabled":false}))
            .send()
            .await
            .unwrap();
        assert_eq!(failure.status(), reqwest::StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        client
            .delete(&endpoint)
            .header("x-api-key", &key)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    server.abort();
}

fn run_with_superpowers_fixture(test: &str) -> bool {
    use std::{fs, process::Command};
    const CASE: &str = "DCL_SUPERPOWERS_TEST_ARCHIVE";
    // Isolate the fake npm in this test's child. Other tests can run without
    // inheriting its executable search path or touching the registry.
    if std::env::var_os(CASE).is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let package = tmp.path().join("package/skills/testing/review");
        fs::create_dir_all(&package).unwrap();
        fs::write(
            package.join("SKILL.md"),
            "---\nname: review-user\ndescription: offline fixture\n---\nOriginal",
        )
        .unwrap();
        let archive = tmp.path().join("fixture.tgz");
        assert!(Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(tmp.path())
            .arg("package")
            .status()
            .unwrap()
            .success());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let npm = tmp.path().join("npm");
            fs::write(&npm, "#!/bin/sh\nset -eu\ntest \"$1\" = pack\ntest \"$2\" = @complexthings/superpowers-agent\ntest \"$3\" = --pack-destination\ncp \"$DCL_SUPERPOWERS_TEST_ARCHIVE\" \"$4/complexthings-superpowers-agent-test.tgz\"\n").unwrap();
            fs::set_permissions(npm, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        fs::write(tmp.path().join("npm.cmd"), "@copy /y \"%DCL_SUPERPOWERS_TEST_ARCHIVE%\" \"%~4\\complexthings-superpowers-agent-test.tgz\" >nul\r\n").unwrap();
        let path = std::env::join_paths(
            std::iter::once(tmp.path().to_owned())
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        assert!(Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CASE, archive)
            .env("PATH", path)
            .status()
            .unwrap()
            .success());
        return true;
    }
    false
}

#[tokio::test]
async fn superpowers_install_preserves_personal_bytes() {
    use std::{
        fs,
        time::{Duration, SystemTime},
    };
    if run_with_superpowers_fixture("superpowers_install_preserves_personal_bytes") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let name = "superpowers-testing-review-user";
    let personal = root.path().join("personal");
    let manager = SkillsManager::with_path(personal.clone());
    let target = personal.join(name).join("SKILL.md");
    manager
        .create_skill(name, "Independent", "My workflow")
        .unwrap();
    let independent = fs::read(&target).unwrap();
    let conflict = manager.install_superpowers_skills().await.unwrap();
    assert_eq!(
        (
            conflict.installed_count,
            conflict.already_installed_count,
            conflict.failed_count
        ),
        (0, 0, 1)
    );
    assert_eq!(conflict.errors.len(), 1);
    assert!(conflict.errors[0].contains("conflict") && conflict.errors[0].contains(name));
    assert_eq!(fs::read(&target).unwrap(), independent);

    let fresh = root.path().join("fresh");
    let manager = SkillsManager::with_path(fresh.clone());
    let target = fresh.join(name).join("SKILL.md");
    let first = manager.install_superpowers_skills().await.unwrap();
    assert_eq!(
        (
            first.installed_count,
            first.already_installed_count,
            first.failed_count
        ),
        (1, 0, 0)
    );
    let package = fs::read(&target).unwrap();
    assert!(package.ends_with(b"Original"));
    let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(&target)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let repeat = manager.install_superpowers_skills().await.unwrap();
    assert_eq!(
        (
            repeat.installed_count,
            repeat.already_installed_count,
            repeat.failed_count
        ),
        (0, 1, 0)
    );
    assert!(repeat.errors.is_empty());
    assert_eq!(fs::metadata(&target).unwrap().modified().unwrap(), stamp);
    assert_eq!(fs::read(&target).unwrap(), package);

    let racing = root.path().join("race");
    let manager = SkillsManager::with_path(racing.clone());
    let target = racing.join(name).join("SKILL.md");
    let creator = tokio::task::spawn_blocking(move || {
        SkillsManager::with_path(racing).create_skill(name, "Independent", "My workflow")
    });
    let install = manager.install_superpowers_skills().await.unwrap();
    let created = creator.await.unwrap().is_ok();
    assert_eq!(install.already_installed_count, 0);
    assert_eq!(install.installed_count, usize::from(!created));
    assert_eq!(install.failed_count, usize::from(created));
    assert_eq!(
        fs::read(target).unwrap(),
        if created { independent } else { package }
    );
}

#[tokio::test]
async fn superpowers_survive_publication() {
    use std::fs;
    if run_with_superpowers_fixture("superpowers_survive_publication") {
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let manager = SkillsManager::with_path(data.join("skills"));
    let personal = data.join("skills/superpowers-testing-review-user/SKILL.md");
    let live = data.join("skills/bundled");
    let installed = manager.install_superpowers_skills().await.unwrap();
    assert_eq!((installed.installed_count, installed.failed_count), (1, 0));
    assert!(!live.exists());
    let original = fs::read(&personal).unwrap();
    manager.ensure_installed().unwrap();
    assert_eq!(fs::read(&personal).unwrap(), original);

    let paths = RuntimePaths::new(data.into()).unwrap();
    let bridge = BridgeServer::new(data.into(), paths.open_database().unwrap());
    let key = bridge.get_api_key().to_string();
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let server = tokio::spawn(async move {
        bridge.start(port).await.unwrap();
    });
    let base = format!("http://127.0.0.1:{port}");
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-api-key", key.parse().unwrap());
    let http = reqwest::Client::builder()
        .default_headers(headers)
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while http.get(format!("{base}/health")).send().await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    fs::remove_file(&personal).unwrap();
    let result: Value = http
        .post(format!("{base}/api/superpowers/install"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["installed_count"], 1);
    assert_eq!(result["failed_count"], 0);
    let list: Value = http
        .get(format!("{base}/api/skills"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let skills = list["skills"].as_array().unwrap();
    let skill = skills.iter().find(|v| v["name"] == "review-user").unwrap();
    assert_eq!(skill["source"], "user");
    let endpoint = format!("{base}/api/skills/{}", skill["id"].as_str().unwrap());
    http.patch(&endpoint)
        .json(&json!({"content":"Edited personal skill"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let edited = fs::read(&personal).unwrap();
    let conflict: Value = http
        .post(format!("{base}/api/superpowers/install"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conflict["installed_count"], 0);
    assert_eq!(conflict["already_installed_count"], 0);
    assert_eq!(conflict["failed_count"], 1);
    let errors = conflict["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    let error = errors[0].as_str().unwrap();
    assert!(error.contains("conflict") && error.contains("superpowers-testing-review-user"));
    assert_eq!(fs::read(&personal).unwrap(), edited);
    http.patch(format!("{endpoint}/toggle"))
        .json(&json!({"enabled":false}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let embedded = skills.iter().find(|v| v["source"] == "bundled").unwrap();
    let embedded_url = format!("{base}/api/skills/{}", embedded["id"].as_str().unwrap());
    assert_eq!(
        http.patch(embedded_url)
            .json(&json!({"content":"Invalid edit"}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    fs::write(live.join(".bundled-version"), "stale").unwrap();
    let detail: Value = http
        .get(&endpoint)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["enabled"], false);
    assert_ne!(
        fs::read_to_string(live.join(".bundled-version")).unwrap(),
        "stale"
    );
    let readback: Value = http
        .get(format!("{endpoint}/file"))
        .query(&[("path", "SKILL.md")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(readback["content"]
        .as_str()
        .unwrap()
        .contains("Edited personal skill"));
    assert_eq!(readback["content"], fs::read_to_string(&personal).unwrap());
    server.abort();
}
