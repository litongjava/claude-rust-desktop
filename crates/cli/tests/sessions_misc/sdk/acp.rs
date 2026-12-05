//! `dcl acp` end to end: a real ACP server process whose turns run against a
//! local model server, covering prompts, approvals, cancellation, the session
//! catalog, and history replay after a restart.
use super::*;

/// A configured provider, so a turn without `-m` uses the saved default.
pub(super) fn write_provider(root: &Path, url: &str) {
    let paths = deepseek_code_core::runtime::RuntimePaths::new(root.join("data")).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let mut config = deepseek_code_core::config::AppConfig::default();
    config.providers.push(
        serde_json::from_value(json!({
            "id":"fixture-provider","name":"Fixture","provider_type":"openai",
            "api_key":"fixture-only","base_url":format!("{url}/v1"),"enabled":true,"is_default":true,
            "settings":{},"supports_web_search":false,
            "models":[{"id":"fixture","name":"Fixture model","enabled":true,"supports_vision":false,"supports_tools":true,"supports_text":true,"supports_streaming":true}]
        }))
        .unwrap(),
    );
    deepseek_code_core::data_layout::write_config_file(
        paths.data_dir.join("config/config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
}

struct Acp {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    next_id: i64,
    /// `session/update` payloads received since the last `take_updates`.
    updates: Vec<Value>,
}

impl Acp {
    fn start(root: &Path) -> Self {
        Self::start_with(root, &[])
    }

    fn start_with(root: &Path, extra: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dcl"))
            .args(["--data-dir", root.join("data").to_str().unwrap()])
            .args(extra)
            .arg("acp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            input,
            output,
            next_id: 0,
            updates: Vec::new(),
        }
    }

    async fn send(&mut self, value: Value) {
        self.input
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
        self.input.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await;
        id
    }

    /// The next message that is not a `session/update`.
    async fn message(&mut self) -> Value {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("dcl acp exited");
                let message: Value = serde_json::from_str(&line).unwrap();
                if message["method"] == "session/update" {
                    self.updates.push(message["params"]["update"].clone());
                } else {
                    return message;
                }
            }
        })
        .await
        .expect("timed out waiting for an ACP message")
    }

    async fn response(&mut self, id: i64) -> Value {
        let message = self.message().await;
        assert_eq!(message["id"], id, "unexpected message: {message}");
        assert!(message.get("error").is_none(), "{message}");
        message["result"].clone()
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        self.response(id).await
    }

    async fn permission(&mut self) -> Value {
        let message = self.message().await;
        assert_eq!(message["method"], "session/request_permission", "{message}");
        message
    }

    async fn answer(&mut self, request: &Value, option: &str) {
        let id = request["id"].clone();
        self.send(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"selected","optionId":option}}})).await;
    }

    fn take_updates(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.updates)
    }

    async fn initialize(&mut self) -> Value {
        self.call(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await
    }

    async fn close(mut self) {
        drop(self.input);
        let status = tokio::time::timeout(Duration::from_secs(30), self.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success(), "{status}");
    }
}

fn texts(updates: &[Value], kind: &str) -> Vec<String> {
    updates
        .iter()
        .filter(|update| update["sessionUpdate"] == kind)
        .map(|update| update["content"]["text"].as_str().unwrap().to_owned())
        .collect()
}

pub(super) fn project(root: &Path) -> String {
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    project.canonicalize().unwrap().to_str().unwrap().to_owned()
}

async fn prompt(acp: &mut Acp, session: &str, text: &str) -> Value {
    acp.call(
        "session/prompt",
        json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
    )
    .await
}

#[tokio::test]
async fn acp_sessions_list_load_and_continue_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());

    let mut acp = Acp::start(root.path());
    let init = acp.initialize().await;
    assert_eq!(init["agentCapabilities"]["loadSession"], true, "{init}");
    assert!(
        init["agentCapabilities"]["sessionCapabilities"]["list"].is_object(),
        "{init}"
    );
    let created = acp
        .call("session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await;
    let session = created["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(
        created["models"]["currentModelId"], "fixture-provider::fixture",
        "{created}"
    );
    assert_eq!(
        created["models"]["availableModels"],
        json!([{"modelId":"fixture-provider::fixture","name":"Fixture model (Fixture)"}])
    );

    assert_eq!(
        prompt(&mut acp, &session, "first question").await["stopReason"],
        "end_turn"
    );
    assert_eq!(
        texts(&acp.take_updates(), "agent_message_chunk").concat(),
        "reply-1"
    );
    assert_eq!(
        prompt(&mut acp, &session, "second question").await["stopReason"],
        "end_turn"
    );
    assert_eq!(
        texts(&acp.take_updates(), "agent_message_chunk").concat(),
        "reply-2"
    );
    // The second turn resumed the saved conversation.
    let second = server.fixture.requests.lock().unwrap()[1].to_string();
    assert!(
        second.contains("first question") && second.contains("reply-1"),
        "{second}"
    );

    let listed = acp.call("session/list", json!({"cwd":cwd})).await;
    assert!(listed["nextCursor"].is_null(), "{listed}");
    let entries = listed["sessions"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{listed}");
    assert_eq!(entries[0]["sessionId"], session);
    assert_eq!(entries[0]["cwd"], cwd);
    assert!(entries[0]["updatedAt"].is_string(), "{listed}");
    let elsewhere = acp
        .call("session/list", json!({"cwd":root.path().to_str().unwrap()}))
        .await;
    assert_eq!(elsewhere["sessions"], json!([]));
    acp.close().await;

    // A new server process replays the saved turns before answering the load.
    let mut acp = Acp::start(root.path());
    acp.initialize().await;
    let loaded = acp
        .call(
            "session/load",
            json!({"sessionId":session,"cwd":cwd,"mcpServers":[]}),
        )
        .await;
    assert_eq!(
        loaded["models"]["currentModelId"], "fixture-provider::fixture",
        "{loaded}"
    );
    let replay = acp.take_updates();
    assert_eq!(
        texts(&replay, "user_message_chunk"),
        ["first question", "second question"]
    );
    assert_eq!(
        texts(&replay, "agent_message_chunk"),
        ["reply-1", "reply-2"]
    );
    assert_eq!(
        replay[0]["sessionUpdate"], "user_message_chunk",
        "{replay:?}"
    );

    assert_eq!(
        prompt(&mut acp, &session, "third question").await["stopReason"],
        "end_turn"
    );
    assert_eq!(
        texts(&acp.take_updates(), "agent_message_chunk").concat(),
        "reply-3"
    );
    let third = server.fixture.requests.lock().unwrap()[2].to_string();
    assert!(
        third.contains("second question") && third.contains("reply-2"),
        "{third}"
    );

    let missing = acp
        .request(
            "session/load",
            json!({"sessionId":"00000000-0000-4000-8000-000000000000","cwd":cwd,"mcpServers":[]}),
        )
        .await;
    let error = acp.message().await;
    assert_eq!(error["id"], missing);
    assert_eq!(error["error"]["code"], -32602, "{error}");
    acp.close().await;
}

#[tokio::test]
async fn acp_rejected_tool_does_not_run_and_an_allowed_one_does() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Approval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let marker = Path::new(&cwd).join("approval.txt");

    let mut acp = Acp::start_with(root.path(), &["--permission-mode", "ask"]);
    acp.initialize().await;
    let session = acp
        .call("session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let turn = acp
        .request(
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":"write it"}]}),
        )
        .await;
    let request = acp.permission().await;
    assert_eq!(request["params"]["toolCall"]["kind"], "edit", "{request}");
    assert_eq!(
        request["params"]["toolCall"]["title"], "Write: approval.txt",
        "{request}"
    );
    acp.answer(&request, "reject_once").await;
    assert_eq!(acp.response(turn).await["stopReason"], "end_turn");
    let updates = acp.take_updates();
    let call = request["params"]["toolCall"]["toolCallId"].clone();
    assert!(
        updates
            .iter()
            .any(|u| u["sessionUpdate"] == "tool_call" && u["toolCallId"] == call),
        "{updates:?}"
    );
    assert!(
        updates
            .iter()
            .any(|u| u["sessionUpdate"] == "tool_call_update"
                && u["toolCallId"] == call
                && u["status"] == "failed"),
        "{updates:?}"
    );
    assert!(!marker.exists(), "a rejected Write ran");

    let turn = acp
        .request(
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":"write it now"}]}),
        )
        .await;
    let request = acp.permission().await;
    acp.answer(&request, "allow_once").await;
    assert_eq!(acp.response(turn).await["stopReason"], "end_turn");
    let call = request["params"]["toolCall"]["toolCallId"].clone();
    assert!(acp
        .take_updates()
        .iter()
        .any(|u| u["sessionUpdate"] == "tool_call_update"
            && u["toolCallId"] == call
            && u["status"] == "completed"));
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "ACTUAL_APPROVED_WRITE"
    );
    acp.close().await;
}

#[tokio::test]
async fn acp_cancel_during_approval_records_a_cancelled_turn() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Approval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());

    let mut acp = Acp::start_with(root.path(), &["--permission-mode", "ask"]);
    acp.initialize().await;
    let session = acp
        .call("session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let turn = acp
        .request(
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":"write it"}]}),
        )
        .await;
    let request = acp.permission().await;
    let occurrence = request["params"]["toolCall"]["toolCallId"]
        .as_str()
        .unwrap()
        .to_owned();
    acp.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}))
        .await;
    assert_eq!(acp.response(turn).await["stopReason"], "cancelled");
    assert!(
        !Path::new(&cwd).join("approval.txt").exists(),
        "a cancelled Write ran"
    );
    approval_cancellation::assert_cancelled_call(root.path(), &session, &occurrence, "Write");

    // The session keeps working after the cancelled turn.
    assert_eq!(
        prompt(&mut acp, &session, "continue").await["stopReason"],
        "end_turn"
    );
    assert_eq!(
        texts(&acp.take_updates(), "agent_message_chunk").concat(),
        "reply-2"
    );
    acp.close().await;
}
