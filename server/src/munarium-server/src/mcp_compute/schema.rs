// SPDX-License-Identifier: Apache-2.0
use serde_json::{json, Value};

/// Both revisions publish one schema for structuredContent, including errors.
/// `settings` decides the largest number of rows.
pub(crate) fn output_schema(settings: &crate::mcp::McpSettings) -> Value {
    let (rows, _) = super::contract::most(settings.compute.as_ref().is_some_and(|c| c.large));
    let digest = json!({"type":"string","pattern":"^sha256:[0-9a-f]{64}$"});
    let coverage = json!({
        "type":"object","additionalProperties":false,
        "required":["truncated","rows_excluded","denied_columns","masked"],
        "properties":{
            "truncated":{"type":"boolean"},"rows_excluded":{"type":["integer","null"]},
            "denied_columns":{"type":["array","null"],"items":{"type":"string"}},
            "masked":{"type":["boolean","null"]}
        }
    });
    let mut common = json!({"profile":{"const":super::contract::PROFILE},"evidence_id":{"type":"string"},
        "artifact_hash":digest,"coverage":coverage});
    let mut describe = common.clone();
    describe["mode"] = json!({"const":"describe"});
    describe["computable"] = json!({"type":"boolean"});
    describe["reason"] = json!({"type":"string"});
    describe["rows"] = json!({"type":["integer","null"]});
    describe["total_columns"] = json!({"type":"integer","minimum":0});
    describe["next_column_offset"] = json!({"type":"integer","minimum":1});
    describe["declarations"] = json!({"type":"string"});
    describe["limits"] = json!({"type":"object","required":["rows","table_bytes","program_bytes","output_bytes","output_depth","column_declaration_bytes"],
        "additionalProperties":{"type":"integer","minimum":1}});
    common["mode"] = json!({"const":"run"});
    common["derived"] = json!({"const":true});
    common["result"] = json!({});
    common["rows"] = json!({"type":"integer","minimum":0,"maximum":rows});
    common["coverage"]["properties"]["truncated"] = json!({"const":false});
    common["worker"] = digest.clone();
    common["program_sha256"] = digest.clone();
    common["result_sha256"] = digest;
    common["invocation_id"] = json!({"type":"string"});
    json!({"type":"object","oneOf":[
        {"type":"object","properties":describe,"additionalProperties":false,
         "required":["profile","mode","evidence_id","artifact_hash","coverage","computable","rows","limits","declarations","total_columns"],
         "if":{"properties":{"computable":{"const":false}}},"then":{"required":["reason"]}},
        {"type":"object","properties":common,"additionalProperties":false,
         "required":["profile","mode","evidence_id","artifact_hash","coverage","derived","result","rows",
                     "program_sha256","result_sha256","worker","invocation_id"]},
        {"type":"object","required":["type","status","title"],
         "properties":{"type":{"type":"string"},"title":{"type":"string"},"status":{"type":"integer"},
            "detail":{"type":"string"},"line":{"type":"integer","minimum":1},
            "column":{"type":"integer","minimum":1},"limit":{"type":"string"},"reason":{"type":"string"}},
         "not":{"required":["result"]}}
    ]})
}
