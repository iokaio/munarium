// SPDX-License-Identifier: Apache-2.0
//! Input and manifest checks shared by describe and run. No object-store reads.
use super::{problem, worker};
use crate::mcp_tools::{compute_operation, COMPUTE_ID_BYTES, COMPUTE_PROGRAM_BYTES};
use munarium_compute_wire as wire;
use munarium_core::evidence::{EvidenceKind, EvidenceManifest, MEDIA_TYPE_CSV};
use munarium_limits::Limit;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fmt::Write};

pub(super) const ROWS: i64 = Limit::CodeRows.default_value() as i64;
pub(super) const TABLE_BYTES: i64 = Limit::CodeBytes.default_value() as i64;
const LARGE_ROWS: i64 = Limit::CodeRows.max() as i64;
const LARGE_TABLE_BYTES: i64 = Limit::CodeBytes.max() as i64;
pub(super) const OUTPUT_BYTES: usize = Limit::CodeOutput.max() as usize;
pub(super) const PROFILE: &str = "codemode-v1";

/// The most rows and bytes that one table may have. `large` is the
/// operator's setting.
pub(super) fn most(large: bool) -> (i64, i64) {
    if large {
        (LARGE_ROWS, LARGE_TABLE_BYTES)
    } else {
        (ROWS, TABLE_BYTES)
    }
}

pub(super) struct Args<'a> {
    pub id: &'a str,
    pub operation: &'static str,
    pub program: Option<Program<'a>>,
    pub page: Option<(usize, &'a str)>,
}
pub(super) struct Program<'a> {
    pub hash: &'a str,
    pub source: &'a str,
}

pub(super) fn sha(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

pub(super) fn parse(args: &Value) -> Result<Args<'_>, Value> {
    let a = args
        .as_object()
        .ok_or_else(|| problem::invalid("arguments must be an object"))?;
    let mode = args["mode"].as_str().unwrap_or_default();
    let operation =
        compute_operation(mode).ok_or_else(|| problem::invalid("mode must be describe or run"))?;
    let id = args["evidence_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= COMPUTE_ID_BYTES && !id.contains('\0'))
        .ok_or_else(|| {
            problem::invalid("evidence_id must be a string of 1 to 256 UTF-8 bytes without NUL")
        })?;
    let artifact_hash = || {
        args["artifact_hash"]
            .as_str()
            .filter(|h| {
                h.strip_prefix("sha256:").is_some_and(|v| {
                    v.len() == 64
                        && v.bytes()
                            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                })
            })
            .ok_or_else(|| {
                problem::invalid(
                    "artifact_hash must be sha256: followed by 64 lowercase hex digits",
                )
            })
    };
    let mut page = None;
    let program = if mode == "describe" {
        if a.len() != 2 {
            if a.len() != 4 || !a.contains_key("column_offset") || !a.contains_key("artifact_hash")
            {
                return Err(problem::invalid("Only run accepts program. Supply only mode and evidence_id for the first page. For another page add column_offset and artifact_hash together."));
            }
            let offset = args["column_offset"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| problem::invalid("column_offset must be a nonnegative integer"))?;
            page = Some((offset, artifact_hash()?));
        }
        None
    } else {
        if a.len() != 4 || !a.contains_key("artifact_hash") || !a.contains_key("program") {
            return Err(problem::invalid(
                "For run supply exactly mode, evidence_id, artifact_hash and program. Copy artifact_hash from describe and omit column_offset.",
            ));
        }
        let hash = artifact_hash()?;
        let source = args["program"]
            .as_str()
            .ok_or_else(|| problem::invalid("program must be a string of 1 to 8192 UTF-8 bytes"))?;
        if source.is_empty() {
            return Err(problem::Kind::Invalid
                .problem("The program is empty. Supply a JavaScript arrow function."));
        }
        Limit::CodeProgram
            .check(source.len() as u64)
            .map_err(|e| problem::invalid(&e))?;
        Some(Program { hash, source })
    };
    Ok(Args {
        id,
        operation,
        program,
        page,
    })
}

/// The table decides and not the caller: one that is proven to fit the
/// standard limits has them also when the operator turned on the large setting.
fn profile(m: &EvidenceManifest, large: bool) -> &'static str {
    // Each record has at least one byte for each column: its separators and
    // the end of the line.
    let columns = m.schema.columns.len().max(1) as i64;
    let most_rows = m.identity.rows.unwrap_or(m.bytes_len / columns);
    if large && (m.bytes_len > TABLE_BYTES || most_rows > ROWS) {
        wire::LARGE
    } else {
        wire::STANDARD
    }
}

/// Returns the profile for a run over this table.
pub(super) fn eligible(m: &EvidenceManifest, large: bool) -> Result<&'static str, Value> {
    let profile = profile(m, large);
    let (rows, bytes) = most(profile == wire::LARGE);
    let refuse = |reason, limit| Err(problem::evidence(false, reason, limit, profile));
    if m.kind != EvidenceKind::Table {
        return refuse("not_table", None);
    }
    if m.media_type != MEDIA_TYPE_CSV || m.canon != "canon@1" {
        return refuse("unsupported_format", None);
    }
    if m.completeness.truncated {
        return Err(problem::evidence(true, "truncated", None, profile));
    }
    if !(0..=bytes).contains(&m.bytes_len) {
        return refuse("table_too_large", Some("table_bytes"));
    }
    match m.identity.rows {
        Some(n) if n < 0 => return refuse("invalid_row_count", Some("rows")),
        Some(n) if n > rows => return refuse("too_many_rows", Some("rows")),
        _ => {}
    }
    let mut names = HashSet::new();
    if m.schema.columns.iter().any(|c| !names.insert(&c.name)) {
        return refuse("duplicate_columns", None);
    }
    if !worker::columns_fit(m) {
        return refuse("invalid_columns", None);
    }
    Ok(profile)
}

/// Counts a run that the size of the table stopped. Describe only reports it.
pub(super) fn record_refusal(problem: &Value) {
    match problem["limit"].as_str() {
        Some("rows") => Limit::CodeRows.record(),
        Some("table_bytes") => Limit::CodeBytes.record(),
        _ => {}
    }
}

pub(super) fn coverage(m: &EvidenceManifest) -> Value {
    let redaction = m.redaction.as_ref();
    json!({"truncated":m.completeness.truncated,"rows_excluded":m.completeness.rows_excluded,
        "denied_columns":redaction.map(|r|&r.denied_columns),"masked":redaction.map(|r|r.masked)})
}

/// Each page repeats the Row template, limits, coverage and RPC envelope.
/// Reserve 8 KiB for the fixed fields (including the escaped evidence ID).
/// Charge the variable coverage separately in both representations.
pub(super) fn column_budget(
    m: &EvidenceManifest,
    max: usize,
    rpc_id: &Value,
    large: bool,
) -> Result<usize, Value> {
    let mut metadata = coverage(m);
    let overhead = |value: &Value| {
        let text = value.to_string();
        8192 + text.len() + json!(text).to_string().len() + rpc_id.to_string().len().max(1024)
    };
    let fixed = overhead(&metadata);
    let count = m.redaction.as_ref().map_or(0, |r| r.denied_columns.len());
    if count != 0 {
        // Attribute a refusal to coverage only if the declaration would fit
        // without the list. Each page must be able to hold any one column.
        metadata["denied_columns"] = json!([]);
        let capacity = max
            .checked_sub(overhead(&metadata))
            .ok_or_else(problem::too_large)?;
        let mut largest = 1;
        if eligible(m, large).is_ok() {
            let mut line = String::new();
            for c in &m.schema.columns {
                largest = largest.max(render_column(&mut line, c, capacity)?);
            }
        }
        if fixed + largest > max {
            return Err(problem::coverage_too_large(count, fixed + largest));
        }
    }
    max.checked_sub(fixed)
        .filter(|&b| b > 0)
        .ok_or_else(problem::too_large)
}

// Run has no Row template or type declarations. Reclaim 2 KiB from the
// fixed reservation and allow three bytes per byte of canonical output
// for structuredContent and the escaped text copy together.
pub(super) fn output_budget(column_budget: usize) -> usize {
    OUTPUT_BYTES.min((column_budget + 2048) / 3)
}

pub(super) fn describe(
    id: &str,
    m: &EvidenceManifest,
    page: Option<(usize, String)>,
    budget: usize,
    large: bool,
) -> Result<Value, Value> {
    let offset = match page {
        Some((offset, hash)) => {
            if m.artifact_hash != hash {
                return Err(problem::mismatch(true));
            }
            if offset >= m.schema.columns.len() {
                return Err(problem::invalid(
                    "column_offset must be less than total_columns",
                ));
            }
            offset
        }
        None => 0,
    };
    let refusal = eligible(m, large).err();
    let (rows, table_bytes) = most(profile(m, large) == wire::LARGE);
    let (text, next) = if refusal.is_some() {
        (String::new(), None)
    } else {
        declarations(m, offset, budget)?
    };
    let mut v = json!({"profile":PROFILE,"mode":"describe","evidence_id":id,
        "artifact_hash":m.artifact_hash,"computable":refusal.is_none(),
        "rows":m.identity.rows,"coverage":coverage(m),"total_columns":m.schema.columns.len(),
        "limits":{"rows":rows,"table_bytes":table_bytes,"program_bytes":COMPUTE_PROGRAM_BYTES,
                  "output_bytes":output_budget(budget),"output_depth":64,"column_declaration_bytes":budget},
        "declarations":text});
    if let Some(problem) = refusal {
        v["reason"] = problem["reason"].clone();
    }
    if let Some(index) = next {
        v["next_column_offset"] = json!(index);
    }
    Ok(v)
}

// Quote all property names, including reserved words. Keep even Unicode
// line separators, direction controls and comment delimiters out of the
// declaration syntax. UTF-16 pairs round-trip as a JSON string.
fn quoted(out: &mut String, s: &str, budget: usize) -> Result<(), Value> {
    out.push('"');
    for u in s.encode_utf16() {
        // Even before escaping, both copies must fit. Bound the temporary
        // buffer too, including for an unusually long unit or annotation.
        if out.len() >= budget / 2 {
            return Err(too_long(budget));
        }
        match u {
            0x20..=0x7e if !matches!(u, 34 | 47 | 92) => out.push(u as u8 as char),
            _ => {
                let _ = write!(out, "\\u{u:04x}");
            }
        }
    }
    out.push('"');
    Ok(())
}

fn too_long(budget: usize) -> Value {
    let mut p = problem::evidence(
        false,
        "column_name_too_long",
        Some("column_declaration_bytes"),
        wire::STANDARD,
    );
    p["detail"]=json!(format!("A column name or its annotations make one declaration exceed the page limit of {budget} encoded bytes. Shorten it or raise the MCP result limit."));
    p
}

// The declaration is ASCII, with only LF unprintable. A quote or backslash
// takes two bytes in structuredContent and four in the escaped text copy.
// LF becomes backslash-n in one copy and a doubled backslash plus n in the other.
fn encoded_bytes(line: &str) -> usize {
    line.bytes()
        .map(|b| match b {
            b'"' | b'\\' => 6,
            b'\n' => 5,
            _ => 2,
        })
        .sum()
}

fn render_column(
    line: &mut String,
    c: &munarium_core::evidence::EvidenceColumn,
    budget: usize,
) -> Result<usize, Value> {
    line.clear();
    line.push_str("  readonly ");
    quoted(line, &c.name, budget)?;
    line.push_str(if c.nullable {
        ": string | null; /* type="
    } else {
        ": string; /* type="
    });
    let _ = write!(line, "{}", json!(c.ty));
    if let Some(scale) = c.scale {
        let _ = write!(line, " scale={scale}");
    }
    for (label, value) in [
        ("unit", &c.unit),
        ("additivity", &c.additivity),
        ("element_type", &c.element_type),
    ] {
        if let Some(value) = value {
            let _ = write!(line, " {label}=");
            quoted(line, value, budget)?;
        }
    }
    line.push_str(" */\n");
    let cost = encoded_bytes(line);
    if cost > budget {
        return Err(too_long(budget));
    }
    Ok(cost)
}

pub(super) fn declarations(
    m: &EvidenceManifest,
    offset: usize,
    budget: usize,
) -> Result<(String, Option<usize>), Value> {
    let mut out = String::from("type Row = {\n");
    let mut remaining = budget;
    let mut next = None;
    let mut line = String::new();
    // Check even later columns before promising that the table is computable.
    // Run passes the column count as offset to validate without assembling a page.
    for (index, c) in m.schema.columns.iter().enumerate() {
        let cost = render_column(&mut line, c, budget)?;
        if index >= offset && next.is_none() {
            if cost > remaining {
                next = Some(index);
            } else {
                remaining -= cost;
                out.push_str(&line);
            }
        }
    }
    out.push_str(
        r#"};
/** Numbers and dates arrive as text. Convert explicitly, for example Number(row.amount).
 * Read only the cells you need. Get names once from the first row or use Object.values(r)
 * for whole rows. Processing every cell of a wide table can exhaust the work budget.
 * Manifest only. The worker verifies the bytes, header and row count at run time. */
interface Rows extends Iterable<Row> {
  readonly length: number;
  at(index: number): Row | undefined;
  filter(test: (row: Row, index: number) => boolean): Row[];
  map<T>(fn: (row: Row, index: number) => T): T[];
  reduce<T>(fn: (total: T, row: Row, index: number) => T, initial: T): T;
  forEach(fn: (row: Row, index: number) => void): void;
  some(test: (row: Row, index: number) => boolean): boolean;
  every(test: (row: Row, index: number) => boolean): boolean;
  find(test: (row: Row, index: number) => boolean): Row | undefined;
}
type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type Program = (rows: Rows) => Json;"#,
    );
    Ok((out, next))
}
#[cfg(test)]
#[path = "contract_tests.rs"]
mod tests;
