use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn scaffold_preview_and_create_stay_in_the_account_workspace() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    let (token, user) = register(&app, "tester").await;
    let workspace = root.path()
        .join("accounts")
        .join(user["id"].as_str().unwrap())
        .join("workspace");
    for preview in [true, false] {
        for (parent, template_file, allowed) in [
            (other.path(), None, false),
            (workspace.as_path(), Some(other.path().join("template.json")), false),
            (workspace.as_path(), None, true),
        ] {
            let (status, body) = call(&app, "POST", "/api/peripheral", Some(&token), Some(json!({"request": {
                "action": "project_scaffold", "template": "basic", "name": "demo", "parent": parent,
                "template_file": template_file, "preview": preview
            }}))).await;
            if allowed {
                assert_eq!(status, StatusCode::OK, "{body}");
                assert_eq!(workspace.join("demo/README.md").exists(), !preview);
            } else {
                assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
                assert_eq!(body["code"], "outside_workspace");
                assert!(!other.path().join("demo").exists());
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn local_catalog_and_ssh_files_are_checked_before_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let app = server(root.path(), true);
    let (token, _) = register(&app, "tester").await;
    let outside = root.path().join("other");
    let mut requests = vec![json!({"action":"plugin_search", "registry":outside, "query":""})];
    for field in ["known_hosts_path", "private_key_path", "local"] {
        let mut ssh = json!({"action":"ssh_operation", "id":"test", "confirmed":false,
            "config":{"host":"localhost","username":"test"},
            "operation":{"action":"upload","local":"example","remote":"/example"}});
        ssh[if field == "local" { "operation" } else { "config" }][field] = json!(outside);
        requests.push(ssh);
    }
    for request in requests {
        let (status, body) = call(&app, "POST", "/api/peripheral", Some(&token), Some(json!({"request":request}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "outside_workspace");
    }
}
