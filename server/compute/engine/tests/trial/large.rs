// SPDX-License-Identifier: Apache-2.0
//! The large setting at each of its limits and one above. The full tables
//! hold 1,000,000 rows in 256 MiB. Everything that does not depend on a limit
//! is the same code as in the standard setting and has its cases there.
use super::limits::{ANALYZE, GROUP};
use serde_json::{json, Value};

pub fn extend(cases: &mut Vec<Value>) {
    let mut example = cases[0].clone();
    assert_eq!(example["name"], "worked example");
    example["name"] = json!("large worked example");
    cases.push(example);
    let work = json!({"kind":"ProgramLimit","limit":"work"});
    let memory = json!({"kind":"ProgramLimit","limit":"memory"});
    let grouped = json!({"ok":r#"{"east":249250000,"west":250250000}"#});
    let analyzed = json!({"ok":r#"[{"east":250000,"west":250000},500,500]"#});
    for (name, program, want) in [
        ("full group", GROUP, grouped.clone()),
        ("full group 100", GROUP, grouped),
        ("full analysis", ANALYZE, analyzed.clone()),
        ("full analysis 100", ANALYZE, analyzed),
        ("full keep once", "rows => [...rows].length", json!({"ok":"1000000"})),
        ("full convert once", "rows => {const a=rows.map(r=>Number(r.amount));a.sort((a,b)=>a-b);return [a[0],a[a.length-1]]}", json!({"ok":"[0,999]"})),
        ("full loop", "rows => {for(;;){}}", work.clone()),
        ("full sort", "rows => {const a=rows.map(r=>r.amount);a.sort((a,b)=>Number(a)-Number(b));return [a[0],a[a.length-1]]}", work.clone()),
        ("full strings", "rows => {for(;;){let s='abcdefg';for(let i=0;i<19;i++)s=s+i+s; s.toUpperCase()}}", work.clone()),
        // The slowest mix for its fuel. It needs most of the time of a run on
        // one processor, and with half of one it ends as a timeout.
        ("full reads", "rows => {const a=new Uint8Array(67108864); let n=0; for(;;){n=(n*1664525+1013904223)&67108863; a[n]++}}", work),
        ("full epoch", "rows => {for(;;){}}", json!({"kind":"ComputeTimeout"})),
        ("full retain", "rows => {const a=[];for(;;)for(const r of rows)a.push(r)}", memory.clone()),
        ("full grow", "rows => {const a=[];for(;;)a.push(new Uint8Array(1e7))}", memory.clone()),
        ("full extra byte", "rows => 0", json!({"kind":"EvidenceNotComputable","limit":"table_bytes","message":"Table exceeds 256 MiB"})),
        ("extra row", "rows => 0", json!({"kind":"EvidenceNotComputable","limit":"rows","message":"Table exceeds 1000000 rows"})),
        // More than the whole memory of the standard setting, and then more
        // than that of this one.
        ("buffer", "rows => {const a=new Uint8Array(419430400);a[419430399]=7;return a[419430399]}", json!({"ok":"7"})),
        ("buffer above", "rows => new Uint8Array(536870912).length", memory),
        ("deadline", "rows => {for(;;){}}", json!({"kind":"ComputeTimeout"})),
        ("program at limit", "rows => 1", json!({"ok":"1"})),
        ("program above limit", "rows => 1", json!({"kind":"ProgramLimit","limit":"program_bytes"})),
        ("wrong table hash", "rows => 0", json!({"kind":"EvidenceHashMismatch"})),
    ] {
        cases.push(json!({"name":format!("large {name}"), "program":program, "table":"x\n1\n", "columns":["x"], "want":want}));
    }
    // Take the programs for wide tables from the standard cases.
    for name in [
        "columns group last 300",
        "columns analysis last 300",
        "columns keep-after last 300",
        "columns sort last 300",
        "columns group last 65536",
        "columns count empty 335",
        "columns values vwx 84",
        "columns names vwx 84",
        "columns agree 9 300",
    ] {
        let mut case = cases.iter().find(|c| c["name"] == name).unwrap().clone();
        case["name"] = json!(format!("large {name}"));
        cases.push(case);
    }
}
