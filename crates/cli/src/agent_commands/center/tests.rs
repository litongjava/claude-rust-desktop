use super::*;
use clap::Parser;
use crossterm::event::KeyEvent;
use deepseek_code_core::runtime::{RuntimePaths, SessionStore};

#[test]
fn no_action_opens_center_and_list_still_means_definitions() {
    use crate::args::{AgentCommands, Cli, Commands};
    assert!(matches!(
        Cli::try_parse_from(["dcl", "agents"]).unwrap().command,
        Some(Commands::Agents { action: None })
    ));
    assert!(matches!(
        Cli::try_parse_from(["dcl", "agents", "list"])
            .unwrap()
            .command,
        Some(Commands::Agents {
            action: Some(AgentCommands::List)
        })
    ));
}

#[test]
fn center_groups_projects_filters_liveness_and_opens_only_owned_children() {
    let temp = tempfile::tempdir().unwrap();
    let context =
        crate::services::context(&RuntimePaths::new(temp.path().join("data")).unwrap()).unwrap();
    let store = SessionStore::new(context.db.clone());
    let a = temp.path().join("first");
    let b = temp.path().join("second");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let main = store.create(&a, "model-a", "test").unwrap();
    let child = store.create(&a, "model-child", "test").unwrap();
    let other = store.create(&b, "model-b", "test").unwrap();
    crate::fixture_sql::register_child(&store.db, &main, &child);
    let message = store.append(&child, "user", "Inspect a fixture").unwrap();
    let _present = store.db.acquire_presence(&main).unwrap();
    let session = store.db.open_session(&child).unwrap();
    let lease = session.acquire_execution().unwrap();
    let mut view = View::new(context.clone(), None).unwrap();
    assert!(
        counts(&view.tasks, 0).contains("[All 3]   Needs you 0   Working 1   Ready 1   Inactive 1")
    );
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    view.event(&key(KeyCode::Tab));
    assert!(!view.event(&key(KeyCode::Enter)));
    assert!(view.resume.is_none());
    view.event(&key(KeyCode::Tab));
    let rows = visible(&view.tasks, view.filter, true);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].address.session, child);
    assert_eq!(rows[0].kind, "sub");
    let info = details(&context, rows[0]);
    assert!(info.contains(&"Inspect a fixture".into()));
    assert!(info.contains(&"Model: model-child".into()));
    view.event(&key(KeyCode::Char(' ')));
    assert!(view.transcript);
    assert!(!view.event(&key(KeyCode::Esc)));
    assert!(!view.transcript);
    assert!(view.resume.is_none());
    assert!(view.event(&key(KeyCode::Enter)));
    assert_eq!(view.resume.as_deref(), Some(child.as_str()));
    view.event(&key(KeyCode::BackTab));
    assert_eq!(view.filter, 1);
    view.event(&key(KeyCode::Char('g')));
    assert!(!view.grouped);
    session
        .repository()
        .request_approval(
            "approval",
            &message,
            "Write",
            "change fixture",
            "low",
            &chrono::Utc::now().to_rfc3339(),
        )
        .unwrap();
    let report = text(&context, None).unwrap();
    assert!(report.contains("Needs you 1"));
    assert!(report.contains("first (2)"));
    assert!(report.contains("second (1)"));
    assert!(report.contains("main"));
    let children = load(&context, Some(&main)).unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].address.session, child);
    assert!(load(&context, Some(&other)).unwrap().is_empty());
    drop(lease);
    assert!(text(&context, None).unwrap().contains("Inactive 2"));
}
