// SPDX-License-Identifier: Apache-2.0
use engine::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;

pub const GROUP: &str = r#"rows => {
  const totals = {east:0,west:0};
  for (const r of rows) totals[r.region] += Number(r.amount);
  return totals;
}"#;
pub const ANALYZE: &str = r#"rows => {
  const totals = {east:0,west:0};
  const ids = new Set(), amounts = [];
  for (const r of rows) {
    if (r.active !== 'Y') continue;
    totals[r.region]++;
    const n = Number(r.amount);
    amounts.push(n);
    ids.add(n);
  }
  amounts.sort((a,b) => a-b);
  const m = amounts.length/2;
  return [totals,(amounts[m-1]+amounts[m])/2,ids.size];
}"#;

pub fn extend(cases: &mut Vec<Value>) {
    let work = json!({"kind":"ProgramLimit","limit":"work"});
    let memory = json!({"kind":"ProgramLimit","limit":"memory"});
    for (name, program, want) in [
        ("prototype graph", include_str!("prototypes.js"), json!({"ok":"true"})),
        ("allowed globals", "rows => Object.getOwnPropertyNames(globalThis).sort()", json!({"ok":r#"["AggregateError","Array","ArrayBuffer","BigInt","BigInt64Array","BigUint64Array","Boolean","DataView","DisposableStack","Error","EvalError","Float16Array","Float32Array","Float64Array","Infinity","Int16Array","Int32Array","Int8Array","InternalError","Iterator","JSON","Map","Math","NaN","Number","Object","RangeError","ReferenceError","Reflect","RegExp","Set","String","SuppressedError","Symbol","SyntaxError","TypeError","URIError","Uint16Array","Uint32Array","Uint8Array","Uint8ClampedArray","WeakMap","WeakSet","decodeURI","decodeURIComponent","encodeURI","encodeURIComponent","escape","globalThis","isFinite","isNaN","parseFloat","parseInt","undefined","unescape"]"#})),
        (
            "full group",
            GROUP,
            json!({"ok":"{\"east\":24925000,\"west\":25025000}"}),
        ),
        (
            "full analysis",
            ANALYZE,
            json!({"ok":"[{\"east\":25000,\"west\":25000},500,500]"}),
        ),
        ("full group 10", GROUP, json!({"ok":"{\"east\":24925000,\"west\":25025000}"})),
        ("full group 40", GROUP, json!({"ok":"{\"east\":24925000,\"west\":25025000}"})),
        ("full group 100", GROUP, json!({"ok":"{\"east\":24925000,\"west\":25025000}"})),
        ("full group 131", GROUP, json!({"ok":"{\"east\":24925000,\"west\":25025000}"})),
        ("full group 132", GROUP, json!({"ok":"{\"east\":24925000,\"west\":25025000}"})),
        ("full group 160", GROUP, json!({"ok":"{\"east\":24925000,\"west\":25025000}"})),
        ("full analysis 10", ANALYZE, json!({"ok":"[{\"east\":25000,\"west\":25000},500,500]"})),
        ("full analysis 40", ANALYZE, json!({"ok":"[{\"east\":25000,\"west\":25000},500,500]"})),
        ("recursion 1000", "rows => {function f(n){return n ? 1+f(n-1) : 0} return f(1000)}", json!({"ok":"1000"})),
        ("full epoch", "rows => {for(;;){}}", json!({"kind":"ComputeTimeout"})),
        ("full sort", "rows => {const a=rows.map(r=>r.amount);a.sort((a,b)=>Number(a)-Number(b));return [a[0],a[a.length-1]]}",work.clone()),
        ("full convert once", "rows => {const a=rows.map(r=>Number(r.amount));a.sort((a,b)=>a-b);return [a[0],a[a.length-1]]}", json!({"ok":"[0,999]"})),
        ("full keep once", "rows => [...rows].length", json!({"ok":"100000"})),
        ("full division", "rows => {let v=1; for(let i=1;;++i)v=(v+i)/(i+1)}", work.clone()),
        ("full reads", "rows => {const a=new Uint8Array(67108864); let n=0; for(;;){n=(n*1664525+1013904223)&67108863; a[n]++}}", work.clone()),
        ("full bulk", "rows => {const a=new Uint8Array(30000001);for(;;) a.copyWithin(0,1)}", work.clone()),
        ("full strings", "rows => {for(;;){let s='abcdefg';for(let i=0;i<19;i++)s=s+i+s; s.toUpperCase()}}", work.clone()),
        ("full loop", "rows => {for(;;){}}", work.clone()),
        (
            "full copy",
            "rows => {const s='x'.repeat(1e7); for(let i=0;;i++) (s+i).slice(1).toUpperCase()}",
            work,
        ),
        (
            "full retain",
            "rows => {const a=[];for(;;)for(const r of rows)a.push(r)}",
            memory.clone(),
        ),
        (
            "full grow",
            "rows => {const a=[];for(;;)a.push(new Uint8Array(1e7))}",
            memory,
        ),
        (
            "full extra byte",
            "rows => 0",
            json!({"kind":"EvidenceNotComputable","limit":"table_bytes"}),
        ),
        (
            "extra row",
            "rows => 0",
            json!({"kind":"EvidenceNotComputable","limit":"rows"}),
        ),
        ("wide table", "rows => rows.length", json!({"ok":"1"})),
        (
            "extra column",
            "rows => 0",
            json!({"kind":"EvidenceNotComputable","reason":"invalid_columns"}),
        ),
        (
            "wrong table hash",
            "rows => 0",
            json!({"kind":"EvidenceHashMismatch"}),
        ),
        (
            "wrong program hash",
            "rows => 0",
            json!({"kind":"ComputeUnavailable","reason":"program_hash_mismatch"}),
        ),
        ("program at limit", "rows => 1", json!({"ok":"1"})),
        (
            "program above limit",
            "rows => 1",
            json!({"kind":"ProgramLimit","limit":"program_bytes"}),
        ),
        (
            "deadline",
            "rows => {for(;;){}}",
            json!({"kind":"ComputeTimeout"}),
        ),
        (
            "bulk copy",
            "rows => {const a=new Uint8Array(30000001);a.copyWithin(0,1);return a[0]}",
            json!({"ok":"0"}),
        ),
        (
            "bulk fill",
            "rows => {const a=new Uint8Array(30000000);a.fill(7);return a[0]}",
            json!({"ok":"7"}),
        ),
    ] {
        cases.push(
            json!({"name":name, "program":program, "table":"x\n1\n", "columns":["x"], "want":want}),
        );
    }
}

fn full_table(columns: &[Column], profile: &Profile) -> Vec<u8> {
    let (rows, bytes) = (profile.rows as usize, profile.table_bytes as usize);
    let mut data = Vec::with_capacity(bytes + 1);
    for c in &columns[..columns.len() - 1] {
        write!(data, "{},", c.name).unwrap();
    }
    data.extend(b"note\n");
    let header = data.len();
    // One-character cells for the very wide tables, two for the others.
    let cell: &[u8] = if columns.len() >= 100 { b"v," } else { b"v1," };
    let extra = cell.repeat(columns.len() - 4);
    for n in 0..rows {
        let region = if n % 4 < 2 { "east" } else { "west" };
        let active = if n % 2 == 0 { "N" } else { "Y" };
        write!(&mut data, "{region},{active},{:03},", n % 1000).unwrap();
        // Spread the padding evenly and leave room for the record terminator.
        data.extend_from_slice(&extra);
        let end = header + (n + 1) * (bytes - header) / rows;
        data.resize(end - 1, b'x');
        data.push(b'\n');
    }
    assert_eq!(data.len(), bytes);
    data
}

pub fn adjust(name: &str, profile: &Profile, req: &mut Input) {
    req.limits.deadline_ms = profile.deadline_ms;
    match name {
        n if n.starts_with("full ") => {
            let count = name
                .rsplit_once(' ')
                .and_then(|(_, suffix)| suffix.parse::<usize>().ok())
                .unwrap_or(4);
            req.columns = ["region", "active", "amount"]
                .into_iter()
                .map(str::to_owned)
                .chain((4..count).map(|i| format!("c{i}")))
                .chain(std::iter::once("note".into()))
                .map(|name| Column {
                    name,
                    nullable: false,
                })
                .collect();
            req.table = full_table(&req.columns, profile);
            if n == "full extra byte" {
                req.table.push(b'\n');
            }
            req.expected_rows = Some(profile.rows);
            if name == "full epoch" {
                // The interrupt must come before a fast machine has used up
                // the work and after a slow one has started the program.
                req.limits.deadline_ms = profile.deadline_ms / 20;
            }
        }
        "extra row" => req.table.extend(b"\n".repeat(profile.rows as usize)),
        "wide table" | "extra column" => {
            let n = MAX_COLUMNS + u32::from(name == "extra column");
            req.columns = (0..n)
                .map(|i| Column {
                    name: format!("c{i}"),
                    nullable: true,
                })
                .collect();
            req.table = req
                .columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(",")
                .into_bytes();
            req.table.push(b'\n');
            req.table.extend(b",".repeat(n as usize - 1));
            req.table.push(b'\n');
        }
        "program at limit" | "program above limit" => {
            let n = MAX_PROGRAM_BYTES as usize + usize::from(name == "program above limit");
            req.program.push_str(&" ".repeat(n - req.program.len()));
        }
        "deadline" => req.limits.deadline_ms = 2,
        _ => {}
    }
    req.artifact_sha256 = Sha256::digest(&req.table).into();
    req.program_sha256 = Sha256::digest(req.program.as_bytes()).into();
    if name == "wrong table hash" {
        req.artifact_sha256[0] ^= 1;
    }
    if name == "wrong program hash" {
        req.program_sha256[0] ^= 1;
    }
}
