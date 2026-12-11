//! Task-bound, permission-gated dsb commands. No server lifecycle management.
mod binding;
mod http;
mod output;
#[cfg(test)]
pub(crate) mod tests;

use super::ToolDefinition;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

pub(crate) use http::Backend;

const METHODS: &[&str] = &[
    "start",
    "close",
    "go_to_url",
    "go_back",
    "go_forward",
    "reload",
    "get_url",
    "get_title",
    "get_tabs",
    "new_tab",
    "switch_tab",
    "get_browser_state",
    "find_text",
    "get_form_state",
    "click_element_by_index",
    "click_element_by_role",
    "click_element_by_selector",
    "click_element_by_text",
    "input_text",
    "input_text_by_selector",
    "input_text_by_label",
    "wait_for_element",
    "wait_for_text",
    "wait_for_load",
    "wait_for_stable",
    "wait_for_url",
];

pub(crate) fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "Browser".into(),
        summary: Some("Drive a dsb browser task; batch ordered page operations in one call".into()),
        description: r#"Drive an already running dsb backend. Pass one method with params, or steps (one method:params object per step). Only start opens a browser task. Use an owned task_id or DSB_TASK_ID once, otherwise start allocates one. Never share a task concurrently. Failures stop the batch unless keep_going; don't replay uncertain actions. Output is compact text. In ToolScript, after starting the task, for example:
for (const url of args.urls) {
  const state = await tools.call('Browser', {steps:[{go_to_url:{url}}, {wait_for_load:{state:'domcontentloaded'}}, {get_browser_state:{}}]});
  if (state.includes('Ready for review')) return {found:true, url};
}
return {found:false};"#.into(),
        input_schema: json!({"type":"object","additionalProperties":false,"properties":{
            "method":{"type":"string","enum":METHODS},"params":{"type":"object"},
            "steps":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"object","minProperties":1,"maxProperties":1,"additionalProperties":{"type":"object"}}},
            "keep_going":{"type":"boolean"},"task_id":{"description":"Owned positive numeric ID. Use a decimal string for long IDs.","anyOf":[{"type":"string"},{"type":"integer"}]}
        }}),
    }
}

fn validate(method: &str, params: &Value) -> Result<()> {
    ensure!(
        METHODS.contains(&method),
        "Unsupported Browser method: {method}"
    );
    ensure!(params.is_object(), "Browser params must be an object");
    ensure!(
        method != "close" || params.as_object().unwrap().is_empty(),
        "close only releases this task; pass empty params"
    );
    Ok(())
}

fn command(input: &Value) -> Result<(&str, Value, bool)> {
    let obj = input.as_object().context("Expected Browser input object")?;
    ensure!(
        obj.keys().all(|k| matches!(
            k.as_str(),
            "method" | "params" | "steps" | "keep_going" | "task_id"
        )),
        "Unknown Browser field"
    );
    if let Some(steps) = obj.get("steps") {
        ensure!(
            !obj.contains_key("method") && !obj.contains_key("params"),
            "Pass method/params or steps, not both"
        );
        let steps = steps.as_array().context("Expected steps array")?;
        ensure!((1..=64).contains(&steps.len()), "Expected 1 to 64 steps");
        for step in steps {
            let entry = step
                .as_object()
                .filter(|o| o.len() == 1)
                .context("Each step must contain exactly one method")?;
            let (method, params) = entry.iter().next().unwrap();
            validate(method, params)?;
        }
        let keep = obj
            .get("keep_going")
            .map(|v| v.as_bool().context("Expected boolean keep_going"))
            .transpose()?
            .unwrap_or(false);
        Ok((
            "commands",
            json!({"commands":steps,"stopOnError":!keep}),
            steps[0].get("start").is_some(),
        ))
    } else {
        ensure!(!obj.contains_key("keep_going"), "keep_going requires steps");
        let method = input["method"]
            .as_str()
            .context("Expected method or steps")?;
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        validate(method, &params)?;
        Ok((method, params, method == "start"))
    }
}

impl Backend {
    pub(crate) async fn execute(
        &self,
        root: &Path,
        session: &str,
        input: &Value,
    ) -> Result<String> {
        let (method, params, starts) = command(input)?;
        let id = binding::bind(root, session, self, input.get("task_id"), starts)?;
        let body =
            json!({"id":id.to_string(),"method":method,"params":params,"responseMode":"compact"});
        let value = self.request(Some(body), self.timeout).await
            .with_context(|| format!("Browser task {id}: no usable response; outcome unknown, inspect state before replay"))
            .map_err(|e| anyhow::anyhow!("{e:#}"))?;
        output::render(root, id, method, &value)
    }
}
