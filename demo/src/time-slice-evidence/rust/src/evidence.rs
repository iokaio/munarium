// SPDX-License-Identifier: Apache-2.0
use std::collections::{BTreeMap, HashSet};

use anyhow::{Result, ensure};
use regex::Regex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidencePointer {
    pub evidence_id: String,
    pub logical_result_hash: String,
}

pub fn evidence_pointers(markdown: &str) -> Result<BTreeMap<String, EvidencePointer>> {
    let heading = Regex::new(r"(?m)^## ([a-z]+)[ \t]*\r?$")?;
    let provenance = Regex::new(concat!(
        r"(?m)^Evidence: (ev-[a-z0-9]+)[ \t]*\r?\n",
        r"Logical result hash: (sha256:[a-f0-9]{64})[ \t]*\r?$"
    ))?;
    let mut headings = heading.captures_iter(markdown).peekable();
    let mut pointers = BTreeMap::new();
    while let Some(captures) = headings.next() {
        let start = captures.get(0).unwrap().end();
        let end = headings
            .peek()
            .map_or(markdown.len(), |next| next.get(0).unwrap().start());
        let name = &captures[1];
        let mut section = provenance.captures_iter(&markdown[start..end]);
        let citation = section.next();
        ensure!(
            citation.is_some() && section.next().is_none() && !pointers.contains_key(name),
            "Expected one citation in section {name}"
        );
        let (_, [evidence_id, logical_result_hash]) = citation.unwrap().extract();
        pointers.insert(
            name.to_owned(),
            EvidencePointer {
                evidence_id: evidence_id.to_owned(),
                logical_result_hash: logical_result_hash.to_owned(),
            },
        );
    }
    let labels = Regex::new(r"(?m)^(?:Evidence|Logical result hash):")?;
    ensure!(
        !pointers.is_empty() && labels.find_iter(markdown).count() == 2 * pointers.len(),
        "Markdown has missing or malformed sealed evidence provenance"
    );
    let ids: HashSet<_> = pointers
        .values()
        .map(|pointer| &pointer.evidence_id)
        .collect();
    ensure!(
        ids.len() == pointers.len(),
        "Markdown reuses a sealed evidence ID"
    );
    Ok(pointers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_matrix_markdown_and_rejects_incomplete_or_duplicate_pointers() {
        let hash = format!("sha256:{}", "a".repeat(64));
        let section =
            format!("## stations\r\nEvidence: ev-a1  \r\nLogical result hash: {hash}  \r\n");
        assert_eq!(
            evidence_pointers(&section).unwrap(),
            BTreeMap::from([(
                "stations".into(),
                EvidencePointer {
                    evidence_id: "ev-a1".into(),
                    logical_result_hash: hash,
                }
            )])
        );
        assert!(evidence_pointers(&format!("{section}Evidence: ev-b2\n")).is_err());
        assert!(evidence_pointers(&section.repeat(2)).is_err());
    }

    #[test]
    fn missing_section_cannot_borrow_the_next_sections_pointer() {
        let hash = "a".repeat(64);
        let text = format!(
            "## orders\nEvidence: ev-a1\n## stations\nEvidence: ev-b2\nLogical result hash: sha256:{hash}\n"
        );
        assert!(
            evidence_pointers(&text)
                .unwrap_err()
                .to_string()
                .contains("orders")
        );
    }
}
