use super::TesterTurn;
use crate::tools::ToolDefinition;
use serde_json::{json, Value};
fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
fn array(items: Value) -> Value {
    json!({"type":"array","items":items})
}
fn envelope(kind: &str, payload: Value) -> Value {
    object(
        json!({"kind":{"type":"string","enum":[kind]},"payload":payload}),
        &["kind", "payload"],
    )
}
pub(crate) fn definitions(turn: &TesterTurn) -> Vec<ToolDefinition> {
    let string = json!({"type":"string","minLength":1});
    let verification = !matches!(turn, TesterTurn::Author);
    let (description, schema) = if verification {
        let defect = object(
            json!({"criterion":string,"test_id":string,"location":string,"reproduction":string,"expected":string,"observed":string,"evidence_ref":string}),
            &[
                "criterion",
                "test_id",
                "location",
                "reproduction",
                "expected",
                "observed",
                "evidence_ref",
            ],
        );
        let verdict = json!({"type":"string","enum":["PASS","FAIL"]});
        let receipt = object(
            json!({
                "receipt_id":string, "result":verdict,
                "count":{"type":"integer","minimum":0}, "quote":{"type":"string"}
            }),
            &["receipt_id", "result", "count"],
        );
        let not_run = object(
            json!({"test_id":string, "reason":string}),
            &["test_id", "reason"],
        );
        (
            "For each PASS give a positive count and quote one exact log line showing tests ran. Include a defect for each failure. For FAIL, list dependent checks in not_run with test_id and reason.",
            envelope(
                "test",
                object(
                    json!({"verdict":verdict, "receipts":array(receipt), "defects":array(defect), "not_run":array(not_run)}),
                    &["verdict", "receipts"],
                ),
            ),
        )
    } else {
        let row = object(
            json!({"criterion":string,"test_id":string,"target":string,"command":string,"assertion":string,"setup":string}),
            &["criterion", "test_id", "target", "command", "assertion"],
        );
        let patch = object(
            json!({"repository_id":string,"base":string,"tip":string}),
            &["repository_id", "base", "tip"],
        );
        let plan = object(json!({"checks":array(row)}), &["checks"]);
        let patch = object(
            json!({"plan_id":string,"repositories":array(patch),"snapshot_files":array(object(json!({"target":string,"path":string,"content":{"type":"string"},"base64":{"type":"boolean","description":"Set for base64-encoded binary fixtures."}}),&["target","path","content"]))}),
            &["plan_id", "repositories"],
        );
        ("Submit test_plan first. Give every criterion a command and assertion. Then submit test_patch with every private branch tip.",object(json!({"kind":{"type":"string","enum":["test_plan","test_patch"]},"payload":{"oneOf":[plan,patch]}}),&["kind","payload"]))
    };
    let mut defs = vec![ToolDefinition {
        summary: None,
        name: "CrpSubmit".into(),
        description: description.into(),
        input_schema: schema,
    }];
    if verification {
        defs.push(ToolDefinition{summary:None,name:"CrpRunTest".into(),description:"Run one approved test_id at the pinned version and return the host receipt.".into(),input_schema:object(json!({"test_id":string}),&["test_id"])});
    }
    defs
}
