//! Outcome contracts for the producer envelopes stored in the tool_calls output column.
//! A tool's payload can itself contain arbitrary JSON. Only its contract may
//! interpret that JSON as the outcome of this invocation.
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HandleKind {
    Agent,
    Task,
}

#[derive(Debug, PartialEq)]
pub(super) struct Handle {
    pub kind: HandleKind,
    // TaskGet, TaskStop and task-notification use the same job ID for both kinds.
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum TerminalState {
    Completed,
    Failed,
    Cancelled,
    Interrupted,
    OwnerLost,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct ToolOutcome {
    pub failed: bool,
    pub exit_code: Option<i64>,
    pub pending: Option<Handle>,
    pub terminal_for: Option<(Handle, TerminalState)>,
    // A legacy result can have a known pending state without its handle.
    pub pending_without_id: bool,
    pub task_detail: Option<String>,
    pub records: Vec<ToolOutcome>,
    pub todos: Option<Vec<String>>,
    pub diagnostics: Vec<String>,
}

/// The leading object is the stored result. Post-tool hooks can append prose.
fn result_fields(output: &str) -> (Value, &str) {
    let output = output.strip_prefix("Error: ").unwrap_or(output);
    let mut values = serde_json::Deserializer::from_str(output).into_iter::<Value>();
    match values.next() {
        Some(Ok(value)) => (value, &output[values.byte_offset()..]),
        _ => (Value::Null, ""),
    }
}

impl ToolOutcome {
    pub fn from_stored(name: &str, is_error: bool, raw: Option<&str>, args: &Value) -> Self {
        let Some(raw) = raw else {
            return Self {
                failed: is_error,
                pending_without_id: !is_error,
                ..Default::default()
            };
        };
        let (fields, hook) = result_fields(raw);
        let mut outcome = tool_outcome(name, is_error, &fields, args);
        if outcome.failed {
            outcome.diagnostics = ["error", "stderr", "stdout", "content", "message"]
                .iter()
                .filter_map(|key| fields[*key].as_str())
                .chain(fields["error"]["message"].as_str())
                .chain(Some(hook.trim_start_matches(['\r', '\n'])))
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
        }
        outcome
    }

    pub fn unfinished(&self) -> bool {
        self.pending.is_some()
            || self.pending_without_id
            || self.todos.as_ref().is_some_and(|v| !v.is_empty())
            || self.records.iter().any(Self::unfinished)
    }
}

pub(super) fn pending_status(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("running" | "pending" | "in_progress" | "starting")
    )
}

fn terminal(fields: &Value) -> Option<TerminalState> {
    match fields["status"].as_str()? {
        "completed" => Some(TerminalState::Completed),
        "failed" => Some(TerminalState::Failed),
        "cancelled" => Some(TerminalState::Cancelled),
        "interrupted" if fields["termination"] == "owner_lost" => Some(TerminalState::OwnerLost),
        "interrupted" => Some(TerminalState::Interrupted),
        "owner_lost" => Some(TerminalState::OwnerLost),
        _ => None,
    }
}

fn state(fields: &Value, kind: HandleKind, id: Option<&str>) -> ToolOutcome {
    let mut outcome = ToolOutcome::default();
    let handle = id.filter(|id| !id.is_empty()).map(|id| Handle {
        kind,
        id: id.to_owned(),
    });
    if pending_status(fields["status"].as_str()) {
        outcome.pending_without_id = handle.is_none();
        outcome.pending = handle;
    } else if let Some(state) = terminal(fields) {
        outcome.failed = state != TerminalState::Completed;
        outcome.terminal_for = handle.map(|h| (h, state));
    }
    outcome
}

fn task_id(fields: &Value) -> Option<&str> {
    fields["task_id"].as_str().or_else(|| fields["id"].as_str())
}

fn task_state(fields: &Value, _: &Value) -> ToolOutcome {
    state(fields, HandleKind::Task, task_id(fields))
}

fn agent(fields: &Value, _: &Value) -> ToolOutcome {
    state(fields, HandleKind::Agent, fields["agent_id"].as_str())
}

fn shell(fields: &Value, args: &Value) -> ToolOutcome {
    let mut result = task_state(fields, args);
    result.exit_code = fields["exit_code"].as_i64();
    result.failed |= result.exit_code.is_some_and(|code| code != 0)
        || !fields["signal"].is_null()
        || fields["timed_out"] == true
        || fields["is_error"] == true
        || fields["success"] == false;
    result
}

fn item_text(item: &Value) -> String {
    let details: Vec<_> = task_id(item)
        .into_iter()
        .chain(
            ["subject", "description", "content", "activeForm"]
                .iter()
                .filter_map(|key| item[*key].as_str()),
        )
        .filter(|s| !s.is_empty())
        .collect();
    if details.is_empty() {
        item.to_string()
    } else {
        details.join("\n")
    }
}

fn task_record(fields: &Value, args: &Value) -> ToolOutcome {
    let mut result = task_state(fields, args);
    if result.pending.is_some() {
        result.task_detail = Some(item_text(fields));
    }
    if fields["deleted"] == true || fields["status"] == "deleted" {
        result.terminal_for = task_id(fields).map(|id| {
            (
                Handle {
                    kind: HandleKind::Task,
                    id: id.to_owned(),
                },
                TerminalState::Cancelled,
            )
        });
    }
    result.failed |= fields["success"] == false;
    result
}

fn task_get(fields: &Value, args: &Value) -> ToolOutcome {
    let mut result = shell(fields, args);
    if result.pending.is_some() {
        result.task_detail = Some(item_text(fields));
    }
    result
}

fn task_stop(fields: &Value, args: &Value) -> ToolOutcome {
    if fields["record_cancelled"] == true && fields["task"]["status"] == "cancelled" {
        let mut result = task_record(&fields["task"], args);
        result.failed = false; // This invocation successfully cancelled the record.
        return result;
    }
    if fields["cancellation_requested"] == true {
        let mut result = ToolOutcome::default();
        result.pending = task_id(fields).map(|id| Handle {
            kind: HandleKind::Task,
            id: id.to_owned(),
        });
        result.pending_without_id = result.pending.is_none();
        // A stop acknowledgement supplies no newer task description.
        return result;
    }
    // Only the managed-job snapshot form includes process metadata.
    if fields["task_id"].is_string() {
        task_get(fields, args)
    } else {
        task_record(fields, args)
    }
}

fn task_list(fields: &Value, args: &Value) -> ToolOutcome {
    ToolOutcome {
        records: fields["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|task| task_record(task, args))
            .collect(),
        ..Default::default()
    }
}

fn todos(fields: &Value, fallback: &Value) -> ToolOutcome {
    let items = fields
        .get("todos")
        .or_else(|| fallback.get("todos"))
        .and_then(Value::as_array);
    ToolOutcome {
        todos: items.map(|items| {
            items
                .iter()
                .filter(|t| pending_status(t["status"].as_str()))
                .map(item_text)
                .collect()
        }),
        ..Default::default()
    }
}

fn team_members(fields: &Value, args: &Value) -> ToolOutcome {
    let records: Vec<_> = fields["members"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|member| agent(member, args))
        .collect();
    ToolOutcome {
        failed: records.iter().any(|r| r.failed),
        records,
        ..Default::default()
    }
}

fn github(fields: &Value, _: &Value) -> ToolOutcome {
    let exit_code = fields["exit_code"].as_i64();
    ToolOutcome {
        exit_code,
        failed: fields["is_error"] == true || exit_code.is_some_and(|v| v != 0),
        ..Default::default()
    }
}

fn success(fields: &Value, _: &Value) -> ToolOutcome {
    ToolOutcome {
        failed: fields["success"] == false,
        ..Default::default()
    }
}

fn error_flag(fields: &Value, _: &Value) -> ToolOutcome {
    ToolOutcome {
        failed: fields["is_error"] == true,
        ..Default::default()
    }
}

type Contract = fn(&Value, &Value) -> ToolOutcome;

fn contract(name: &str) -> Option<Contract> {
    use crate::permissions::patterns::canonical_tool_name;
    Some(match canonical_tool_name(name) {
        "Bash" | "PowerShell" | "Python" | "SSH" => shell,
        "CrpRunTest" => |fields, _| ToolOutcome {
            exit_code: fields["exit_code"].as_i64(),
            failed: matches!(
                fields["outcome"].as_str(),
                Some("Failed" | "Cancelled" | "TimedOut" | "InvalidEvidence")
            ),
            ..Default::default()
        },
        "GitHub" => github,
        "Agent" => agent,
        "Workflow" | "ToolScript" => task_state,
        "TaskCreate" | "TaskUpdate" => task_record,
        "TaskGet" | "AgentOutput" | "BashOutput" => task_get,
        "TaskStop" => task_stop,
        "TaskInput" | "AskUserQuestion" | "computer_use" | "computer_control" | "cua_js" | "cua_js_reset" => error_flag,
        "TaskList" => task_list,
        "TodoRead" => |fields, _| todos(fields, &Value::Null),
        "TodoWrite" => todos,
        "ToolLoad" | "TeamDelete" | "ApplyPatch" | "Edit" => success,
        "TeamSpawn" => team_members,
        _ => return None,
    })
}

fn tool_outcome(name: &str, is_error: bool, fields: &Value, args: &Value) -> ToolOutcome {
    // Failed writes cannot certify the todo snapshot in their input.
    let input = if is_error { &Value::Null } else { args };
    let mut result = contract(name)
        .map(|read| read(fields, input))
        .unwrap_or_default();
    result.failed |= is_error;
    result
}

#[cfg(test)]
mod tests;
