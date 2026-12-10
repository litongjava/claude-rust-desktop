//! Responses models that support tool search take a loaded tool's definition
//! as a client `tool_search_output` item in the input. Sent there, right after
//! the ToolLoad result that loaded it, the definition joins the conversation
//! where it was loaded. The `tools` array, which the provider places before
//! the whole input, then stays the same across the load, and the cached
//! prefix keeps working. Measured through the Codex endpoint: loading one tool
//! by appending it to `tools` dropped the next request's cached tokens to 0,
//! while delivering it this way kept them.

use serde_json::{json, Value};

const LOADED_PREFIX: &str = "Loaded ";
const LOADED_SUFFIX: &str = ". Available from the next request.";

/// Tool search arrived with GPT-5.4; other Responses servers may reject the
/// item types, so only those models get them.
pub(super) fn supports_tool_search(model: &str) -> bool {
    super::gpt_version(model).is_some_and(|version| version >= (5, 4))
}

/// Names a successful ToolLoad result reports as newly loaded. The result
/// text starts with the line `execute_tool_load` writes; anything after it
/// (another note, hook context) is ignored.
fn loaded_names(output: &Value) -> Vec<&str> {
    let text = match output {
        Value::String(text) => text.as_str(),
        _ => return Vec::new(),
    };
    let Some(rest) = text.strip_prefix(LOADED_PREFIX) else {
        return Vec::new();
    };
    let Some((names, _)) = rest.split_once(LOADED_SUFFIX) else {
        return Vec::new();
    };
    names.split(", ").filter(|name| !name.is_empty()).collect()
}

/// Moves each tool that a ToolLoad result in `body["input"]` loaded out of
/// `body["tools"]` and into a client tool search pair placed right after that
/// result. A loaded tool whose ToolLoad result is no longer in the input (it
/// was compacted away, or a host loaded it) stays in `tools`.
pub(super) fn deliver_in_input(body: &mut Value) {
    let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    let mut available: Vec<Value> = std::mem::take(tools);
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else {
        body["tools"] = Value::Array(available);
        return;
    };
    let mut load_calls = std::collections::HashSet::new();
    let mut output = Vec::with_capacity(input.len());
    for item in input.drain(..) {
        if item["type"] == "function_call" && item["name"] == crate::tools::TOOL_LOAD_NAME {
            if let Some(id) = item["call_id"].as_str() {
                load_calls.insert(id.to_owned());
            }
        }
        let pair = (item["type"] == "function_call_output")
            .then(|| item["call_id"].as_str())
            .flatten()
            .filter(|id| load_calls.contains(*id))
            .map(|id| {
                let mut moved = Vec::new();
                for name in loaded_names(&item["output"]) {
                    if let Some(index) = available
                        .iter()
                        .position(|tool| tool["type"] == "function" && tool["name"] == name)
                    {
                        moved.push(available.remove(index));
                    }
                }
                (format!("tool_load_{id}"), moved)
            });
        output.push(item);
        if let Some((call_id, moved)) = pair.filter(|(_, moved)| !moved.is_empty()) {
            let names: Vec<_> = moved.iter().map(|tool| tool["name"].clone()).collect();
            output.push(json!({
                "type": "tool_search_call",
                "call_id": call_id,
                "execution": "client",
                "status": "completed",
                "arguments": {"names": names},
            }));
            output.push(json!({
                "type": "tool_search_output",
                "call_id": call_id,
                "execution": "client",
                "status": "completed",
                "tools": moved,
            }));
        }
    }
    *input = output;
    body["tools"] = Value::Array(available);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> Value {
        json!({"type":"function","name":name,"description":name,"parameters":{"type":"object"}})
    }

    fn load(id: &str, output: &str) -> [Value; 2] {
        [
            json!({"type":"function_call","call_id":id,"name":"ToolLoad","arguments":"{}"}),
            json!({"type":"function_call_output","call_id":id,"output":output}),
        ]
    }

    #[test]
    fn a_loaded_tool_moves_after_the_result_that_loaded_it() {
        let [call, result] = load(
            "c1",
            "Loaded GitHub, ListAgents. Available from the next request.",
        );
        let user = json!({"type":"message","role":"user","content":"hi"});
        let mut body = json!({
            "tools": [tool("Bash"), tool("Read"), tool("GitHub"), tool("ListAgents")],
            "input": [user, call, result],
        });
        deliver_in_input(&mut body);
        assert_eq!(body["tools"], json!([tool("Bash"), tool("Read")]));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 5);
        assert_eq!(input[3]["type"], "tool_search_call");
        assert_eq!(
            input[3]["arguments"],
            json!({"names":["GitHub","ListAgents"]})
        );
        assert_eq!(input[4]["type"], "tool_search_output");
        assert_eq!(input[4]["call_id"], input[3]["call_id"]);
        assert_eq!(
            input[4]["tools"],
            json!([tool("GitHub"), tool("ListAgents")])
        );
    }

    #[test]
    fn the_tools_array_is_the_same_before_and_after_a_load() {
        let user = json!({"type":"message","role":"user","content":"hi"});
        let mut before = json!({"tools":[tool("Bash"), tool("ToolLoad")],"input":[user.clone()]});
        let [call, result] = load("c1", "Loaded GitHub. Available from the next request.");
        let mut after = json!({
            "tools":[tool("Bash"), tool("ToolLoad"), tool("GitHub")],
            "input":[user, call, result],
        });
        deliver_in_input(&mut before);
        deliver_in_input(&mut after);
        assert_eq!(before["tools"], after["tools"]);
        assert_eq!(before["input"][0], after["input"][0]);
    }

    #[test]
    fn a_tool_without_its_load_result_in_the_input_stays_in_tools() {
        let [call, result] = load("c1", "Already available: Bash.");
        let mut body = json!({
            "tools":[tool("Bash"), tool("GitHub")],
            "input":[call, result],
        });
        let expected = body.clone();
        deliver_in_input(&mut body);
        assert_eq!(body, expected);
    }

    #[test]
    fn hook_context_after_the_load_line_is_ignored_and_other_outputs_are_left_alone() {
        let [call, result] = load(
            "c1",
            "Loaded GitHub. Available from the next request.\n\n<hook>Loaded Bash. Available from the next request.</hook>",
        );
        let other = json!({"type":"function_call_output","call_id":"c2","output":"Loaded Bash. Available from the next request."});
        let mut body =
            json!({"tools":[tool("Bash"), tool("GitHub")],"input":[call, result, other]});
        deliver_in_input(&mut body);
        assert_eq!(body["tools"], json!([tool("Bash")]));
        assert_eq!(body["input"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn the_gate_starts_at_gpt_5_4() {
        assert!(supports_tool_search("gpt-5.4"));
        assert!(supports_tool_search("gpt-6.2-astra"));
        assert!(supports_tool_search("openai/gpt-5.5-mini"));
        assert!(!supports_tool_search("gpt-5.3-codex"));
        assert!(!supports_tool_search("deepseek-v4.1"));
    }
}
