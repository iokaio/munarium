// SPDX-License-Identifier: Apache-2.0
//! A private, offline view of the verified journal. No data becomes markup,
//! an attribute, a link or a resource URL.
use super::{array, Result};
use serde_json::Value;

const STYLE: &str = concat!(
    "body{max-width:64rem;margin:auto;padding:1rem;font:1rem/1.5 system-ui;overflow-wrap:anywhere;color:#172f42}",
    "h1,h2,h3{line-height:1.2}",
    "article,th,td{padding:.6rem;border-bottom:1px solid #8297a7;text-align:left;vertical-align:top}",
    "table{width:100%;border-collapse:collapse}",
    ".scroll{overflow:auto}",
    "pre{white-space:pre-wrap}",
    "summary{cursor:pointer;color:#075f68}",
    "aside{background:#fff1d1;padding:.8rem}",
    ":focus-visible{outline:3px solid #0653ac;outline-offset:-3px}",
);

// Keep even the fixed copy ASCII. Older PowerShell versions decode a
// program's stdout using the console code page before redirecting it.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_ascii() => out.push(c),
            _ => out.push_str(&format!("&#{};", u32::from(c))),
        }
    }
    out
}

fn text(value: &Value) -> String {
    match value.as_str() {
        Some(s) => escape(s),
        None => escape(&value.to_string()),
    }
}

fn heading(report: &Value, rows: &[Value]) -> &'static str {
    let stop = report["stop"].as_str().unwrap_or("");
    if stop.contains("changed") {
        "Invalid frozen evaluation &#8212; version or pins changed"
    } else if !stop.is_empty()
        || rows
            .iter()
            .any(|r| matches!(r["status"].as_str(), Some("interrupted" | "unexecuted")))
    {
        "Incomplete evaluation &#8212; no frozen result"
    } else if report["valid_frozen"] != true {
        "Invalid frozen evaluation &#8212; pins not verified"
    } else {
        "Frozen evaluation"
    }
}

fn measures(out: &mut String, report: &Value) -> Result<()> {
    let metrics = report["measures"].as_object().ok_or("missing measures")?;
    out.push_str(r#"<h2>Measures</h2>
<p>Null means unmeasured. Expand a count to see which questions were excluded and why.</p>
<div class="scroll" tabindex="0" role="region" aria-label="Measures"><table>
<thead><tr><th>Measure</th><th>Numerator</th><th>Denominator</th><th>Unmeasured</th></tr></thead><tbody>"#);
    for (name, m) in metrics {
        out.push_str(&format!(
            r#"<tr><th scope="row">{}</th><td>{}</td><td>{}</td><td>"#,
            escape(name),
            text(&m["numerator"]),
            text(&m["denominator"])
        ));
        // Multiple statements in a single answer can be unmeasured.
        let omissions = m["unmeasured"].as_array().ok_or("missing exclusions")?;
        if omissions.is_empty() {
            out.push('0');
        } else {
            out.push_str(&format!(
                "<details><summary>{} entries</summary><ul>",
                omissions.len()
            ));
            for item in omissions {
                out.push_str(&format!(
                    "<li>{} &#8212; {}</li>",
                    text(&item["id"]),
                    text(&item["reason"])
                ));
            }
            out.push_str("</ul></details>");
        }
        out.push_str("</td></tr>");
    }
    let dist = &report["measures"]["latency"]["distribution"];
    let tokens = &report["measures"]["tokens"];
    out.push_str(&format!("</tbody></table></div><p>Latency p50 {} ms, p95 {} ms. Tokens include {} input and {} output.</p>",
           text(&dist["p50_ms"]), text(&dist["p95_ms"]), text(&tokens["input_tokens"]), text(&tokens["output_tokens"])));
    Ok(())
}

fn question(out: &mut String, n: usize, case: &Value, row: &Value) {
    let score = &row["score"];
    out.push_str(&format!(
        "<article><h3>{n}. {} &#183; {} &#183; {}</h3><p>{}</p><p>{}</p>",
        text(&row["id"]),
        text(&row["status"]),
        text(&score["outcome"]),
        text(&row["ask"]),
        text(&row["reason"])
    ));
    if let Some(answer) = row["turn"]["completion"]["text"].as_str() {
        out.push_str(&format!("<h4>Answer</h4><pre>{}</pre>", escape(answer)));
    }
    if case["expert"] == true {
        out.push_str("<p>Expert grading is separate.</p>");
    } else {
        out.push_str(&format!(
            "<details><summary>Expected answer and grading rules</summary><pre>{}</pre></details>",
            text(&case["expect"])
        ));
    }
    if let Some(hits) = row["turn"]["hits"].as_array().filter(|h| !h.is_empty()) {
        out.push_str("<details><summary>Evidence references</summary><ul>");
        for hit in hits {
            out.push_str(&format!(
                "<li>{} &#183; {} &#183; {}</li>",
                text(&hit["collection"]),
                text(&hit["source_path"]),
                text(&hit["chunk_id"])
            ));
        }
        out.push_str("</ul></details>");
    }
    out.push_str(&format!(
        "<details><summary>Checks</summary><pre>{}</pre></details></article>",
        text(score)
    ));
}

pub(super) fn render(report: &Value, set: &Value) -> Result<String> {
    let rows = array(&report["rows"])?;
    let cases = array(&set["cases"])?;
    if rows.len() != cases.len() || rows.iter().zip(cases).any(|(r, c)| r["id"] != c["id"]) {
        return Err("report rows do not match question set".into());
    }
    let title = heading(report, rows);
    let mut out = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"><title>{title}</title><style>{STYLE}</style></head><body><aside><strong>Private.</strong> This file contains questions, expected answers and results. Keep it out of the corpus and off the Server.</aside>
<main><h1>{title}</h1>"#
    );
    let summary = &report["summary"];
    out.push_str(&format!(
        "<p>{} &#183; {} passed, {} failed, {} not graded.</p>",
        text(&report["plan"]["settings"]["runbook"]),
        text(&summary["passed"]),
        text(&summary["failed"]),
        text(&summary["not_run"])
    ));
    if report["small_set"] == true {
        out.push_str("<p>Small set. These measures describe only these questions.</p>");
    }
    if let Some(reason) = report["stop"].as_str().filter(|s| !s.is_empty()) {
        out.push_str(&format!("<p>Stopped &#8212; {}</p>", escape(reason)));
    }
    out.push_str(&format!(
        "<details><summary>Run and pins</summary><pre>{}\n{}</pre></details>",
        text(&report["plan"]["run_id"]),
        text(&report["manifest"]["pins"])
    ));
    measures(&mut out, report)?;
    out.push_str("<h2>Questions</h2>");
    for (i, (case, row)) in cases.iter().zip(rows).enumerate() {
        question(&mut out, i + 1, case, row);
    }
    out.push_str("</main></body></html>");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn report_text_cannot_create_markup() {
        let raw = "</pre><script>\"'&";
        let report = json!({
            "valid_frozen":false,"stop":"","measures":{},
            "rows":[{"id":"q","status":"failed","ask":raw,"reason":raw,
                     "turn":{"completion":{"text":raw},"hits":[{"source_path":raw}]}}]
        });
        let page = render(&report, &json!({"cases":[{"id":"q"}]})).unwrap();
        assert_eq!(
            page.matches("&lt;/pre&gt;&lt;script&gt;&quot;&#39;&amp;")
                .count(),
            4
        );
        assert!(!page.contains("<script>"));
        for tag in ["title", "h1"] {
            assert!(page.contains(&format!("<{tag}>Invalid frozen evaluation")));
        }
    }
}
