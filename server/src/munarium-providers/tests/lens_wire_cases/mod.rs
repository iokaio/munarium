// SPDX-License-Identifier: Apache-2.0
// The cases that Server's copy of the Lens wire fixtures must hold.
//
// `fixtures.lock` shows that the copy is the one that was cut. It cannot show
// that a case was dropped before the cut, so Server keeps its own list in
// `required.txt`. The provider and status tests both check it.

use std::path::Path;

const REQUIRED: &str = include_str!("required.txt");

/// Require the copy in `dir` to hold exactly the listed cases, each with the
/// listed status and refusal code.
pub fn assert_exact(dir: &Path) {
    let mut held = Vec::new();
    for name in ["routes.json", "refusals.json", "consumer-replies.json"] {
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        let document: serde_json::Value = serde_json::from_str(&text).unwrap();
        for case in document["cases"].as_array().unwrap() {
            let reply = &case["response"];
            let body: serde_json::Value =
                serde_json::from_str(reply["body"].as_str().unwrap()).unwrap_or_default();
            held.push(format!(
                "{name} {} {} {}",
                case["id"].as_str().unwrap(),
                reply["status"],
                body["code"].as_str().unwrap_or("-")
            ));
        }
    }
    let required: Vec<&str> = REQUIRED
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let missing: Vec<_> = required
        .iter()
        .filter(|line| !held.iter().any(|case| case == *line))
        .collect();
    let unlisted: Vec<_> = held
        .iter()
        .filter(|case| !required.contains(&case.as_str()))
        .collect();
    assert!(
        missing.is_empty() && unlisted.is_empty() && held.len() == required.len(),
        "the Lens fixtures and tests/lens_wire_cases/required.txt differ\nmissing cases: \
         {missing:#?}\ncases the list does not name: {unlisted:#?}"
    );
}
