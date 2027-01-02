// SPDX-License-Identifier: Apache-2.0
//! Read-only planning. Only the three counts are form inputs. The CLI reads
//! the local files and checks the actual set and current pins before spending.
use super::{api_segment, esc};
use axum::{extract::Query, http::Uri};
use munarium_api_types::RunbookInfoResponse;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts {
    questions: String,
    extra_calls_per_turn: String,
    max_calls: String,
}

fn number(s: &str) -> Option<u64> {
    if s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn limits(uri: &Uri) -> Option<(u64, u64, u64)> {
    let Query(counts) = Query::<Counts>::try_from_uri(uri).ok()?;
    let n = number(&counts.questions)?;
    let extra = number(&counts.extra_calls_per_turn)?;
    let max = number(&counts.max_calls)?;
    ((1..=512).contains(&n) && max > 0).then_some((n, extra, max))
}

fn commands(book: &str, extra: u64, max: u64) -> String {
    // Never offer a command with a transformed or multi-line argument.
    if book.chars().any(char::is_control) || esc(book).contains("&lt;U+") {
        return "<p>Cannot print a command for this runbook name. Use its exact reference locally.</p>".into();
    }
    let posix = format!("'{}'", book.replace('\'', r"'\''"));
    let mut powershell = String::from("'");
    for c in book.chars() {
        // PowerShell also treats typographic single quotation marks as delimiters.
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            powershell.push(c);
        }
        powershell.push(c);
    }
    powershell.push('\'');
    let mut html = String::from(
        r#"<p>Replace SET with your local question file and DIR with a new private directory. Use your own read or read-write API credential for this tenant. Set MUNARIUMCTL_TOKEN from your credential manager before running the commands. Console sign-in grants no API credential.</p>"#,
    );
    for (shell, reference) in [("POSIX shell", posix), ("PowerShell", powershell)] {
        html.push_str(&format!("<h3>{shell}</h3><p><code># MUNARIUMCTL_TOKEN = &lt;your local credential&gt;</code></p>"));
        for (label, verb) in [
            ("Start once", "run"),
            ("Resume only after a stop", "resume"),
        ] {
            let cmd = format!("mmctl eval {verb} 'SET' {reference} 'DIR' --max-calls {max} --extra-calls-per-turn {extra}");
            html.push_str(&format!(
                r#"<p>{label}<br><code class="cmd">{}</code></p>"#,
                esc(&cmd)
            ));
        }
    }
    html.push_str(r#"<p>Follow question numbers in the terminal. Resume with the same inputs and directory. A started question is never repeated. Closing this page or signing out does not stop the local command.</p>
<p>After the command stops, save the offline report to a new private file. Redirection overwrites an existing file. Keep it out of the corpus and off the Server.</p>
<p><code class="cmd">mmctl eval report 'SET' 'DIR' --html &gt; 'REPORT.html'</code></p>"#);
    html
}

pub(super) fn panel(uri: &Uri, info: &RunbookInfoResponse) -> String {
    if !info.has_completion || info.status == "removed" {
        return "<p>Cannot plan a frozen evaluation. Choose an available runbook with completion.</p>".into();
    }
    // Same call accounting as mmctl eval. Both suites exercise evaluation_calls.json.
    let logical = 4u64
        + u64::from(!info.retrieval["model_query_expansion"].is_null())
        + u64::from(
            info.models
                .as_ref()
                .is_some_and(|m| m["tasks"].get("intent").is_some()),
        );
    let mut values = [String::new(), String::new(), String::new()];
    let message = if uri.query().is_none_or(str::is_empty) {
        "Enter the three counts to calculate a bound.".to_owned()
    } else if let Some((n, extra, max)) = limits(uri) {
        values = [n.to_string(), extra.to_string(), max.to_string()];
        match (logical * 3)
            .checked_add(extra)
            .and_then(|per| per.checked_mul(n))
        {
            None => "Cannot plan. The calculated bound is too large.".into(),
            Some(bound) => {
                let next = if max < bound {
                    "<p>Cannot plan. The maximum is below the bound.</p>".into()
                } else {
                    commands(&info.runbook_ref, extra, max)
                };
                format!("<strong>Up to {bound} model calls</strong> for {n} questions × ({logical} logical calls × 3 attempts + {extra} extra calls).{next}")
            }
        }
    } else {
        "Cannot plan. Enter only whole numbers in all three fields within the stated limits.".into()
    };
    let [questions, extra, max] = values;
    let action = api_segment(&info.runbook_ref);
    format!(
        r#"<section id="evaluation"><h2>Plan a frozen evaluation</h2><div class="card">
<p>This plan does not start a run. It keeps questions, expected answers and grading rules on your computer. Only the three numbers go in the page address. To store them in Server and run them here, open <a href="/admin/evaluations/new?runbook={action}">a new evaluation</a>.</p>
<p>Allow for embedding, reranking, statement support and any other extra calls, including retries. Enforce that allowance separately. If you cannot bound it, do not run. Use zero only when no extra calls can occur.</p>
<p>mmctl calculates the binding figure from the actual file and runbook before asking any question. Counts cannot exceed 18446744073709551615.</p>
<form method="get" action="/admin/runbooks/{action}">
<label>Questions (1–512) <input type="number" name="questions" value="{questions}" min="1" max="512" required></label>
<label>Extra calls per turn (0 or more) <input type="number" name="extra_calls_per_turn" value="{extra}" min="0" max="18446744073709551615" required></label>
<label>Maximum calls for the set (1 or more) <input type="number" name="max_calls" value="{max}" min="1" max="18446744073709551615" required></label>
<button type="submit">Calculate</button></form>
<div role="status">{message}</div></div></section>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn example(reference: &str, expansion: bool, intent: bool) -> RunbookInfoResponse {
        serde_json::from_value(json!({
            "runbook_ref":reference, "name":reference.split('@').next(), "version":1,
            "status":"active", "collections":[], "versions":[reference], "created_at":"today",
            "has_completion":true,
            "models":{"tasks": if intent {json!({"intent":{}})} else {json!({})}},
            "retrieval":{"model_query_expansion":expansion.then(|| json!({}))}
        }))
        .unwrap()
    }

    fn page(info: &RunbookInfoResponse, query: &str) -> String {
        let uri = format!("/admin/runbooks/book@1?{query}").parse().unwrap();
        panel(&uri, info)
    }

    #[test]
    fn same_bounds_as_mmctl() {
        let vectors: Vec<Value> = serde_json::from_str(include_str!(
            "../../../../munarium-cli/tests/evaluation_calls.json"
        ))
        .unwrap();
        for v in vectors {
            let info = example("book@1", v["expansion"] == true, v["intent"] == true);
            let args = format!(
                "questions={}&extra_calls_per_turn={}",
                v["questions"], v["extra"]
            );
            let bound = v["bound"].as_u64().unwrap();
            let valid = page(&info, &format!("{args}&max_calls={bound}"));
            assert!(valid.contains(&format!("Up to {bound} model calls")));
            assert!(valid.contains("mmctl eval run"));
            let low = page(&info, &format!("{args}&max_calls={}", bound - 1));
            assert!(low.contains(&format!("Up to {bound} model calls")));
            assert!(low.contains("below the bound"));
            assert!(!low.contains("mmctl eval run"));
        }
    }

    #[test]
    fn invalid_or_unsupported_inputs_never_offer_commands() {
        let mut info = example("book@1", false, false);
        for query in [
            "questions=0&extra_calls_per_turn=0&max_calls=100",
            "questions=513&extra_calls_per_turn=0&max_calls=9999",
            "questions=3&extra_calls_per_turn=-1&max_calls=100",
            "questions=3&extra_calls_per_turn=1.5&max_calls=100",
            "questions=3&extra_calls_per_turn=0&max_calls=1e2",
            "questions=3&extra_calls_per_turn=0&max_calls=%2B100",
            "questions=3&extra_calls_per_turn=0&max_calls=18446744073709551616",
            "questions=3&extra_calls_per_turn=18446744073709551615&max_calls=10",
            "questions=512&extra_calls_per_turn=9223372036854775808&max_calls=10",
            "questions=1&questions=2&extra_calls_per_turn=0&max_calls=100",
            "questions=1&extra_calls_per_turn=0&max_calls=100&key=local-only",
            "questions=1&max_calls=100",
        ] {
            let body = page(&info, query);
            assert!(body.contains("Cannot plan"), "{query}");
            assert!(!body.contains("mmctl eval run") && !body.contains("local-only"));
        }
        let valid = "questions=1&extra_calls_per_turn=0&max_calls=12";
        info.has_completion = false;
        assert!(!page(&info, valid).contains("mmctl eval run"));
        info.has_completion = true;
        info.status = "removed".into();
        assert!(!page(&info, valid).contains("mmctl eval run"));
    }

    #[test]
    fn shell_commands_keep_the_version_as_one_argument() {
        let info = example("a b's $(x) <tag>@1", false, false);
        let body = page(&info, "questions=1&extra_calls_per_turn=0&max_calls=12");
        for quoted in [r"'a b'\''s $(x) <tag>@1'", "'a b''s $(x) <tag>@1'"] {
            for command in ["run", "resume"] {
                assert!(body.contains(&esc(&format!("mmctl eval {command} 'SET' {quoted} 'DIR'"))));
            }
        }
        assert!(!body.contains("<tag>"));
    }
}
