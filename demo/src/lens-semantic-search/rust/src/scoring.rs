// SPDX-License-Identifier: Apache-2.0
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

pub const TOP_K: usize = 5;
const PHASES: [&str; 4] = ["hash", "semantic", "rerank", "rollback"];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Hit {
    chunk_id: String,
    source_id: String,
    source_path: String,
    source_content_hash: String,
    text: String,
}

pub type Ranked = BTreeMap<String, Vec<Hit>>;
pub type Evidence = BTreeMap<String, Ranked>;

pub fn rows<const FIELDS: usize>(path: &str) -> Result<Vec<[String; FIELDS]>> {
    let mut seen = BTreeSet::new();
    fs::read_to_string(path)?
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let row: [String; FIELDS] = line
                .split('\t')
                .map(str::to_owned)
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| anyhow!("Invalid fixture row in {path}"))?;
            ensure!(
                seen.insert(row[0].clone()),
                "Duplicate fixture row in {path}"
            );
            Ok(row)
        })
        .collect()
}

fn rank(hits: &[Hit], source: &str, excerpt: &str) -> usize {
    hits.iter()
        .position(|hit| {
            hit.source_path.rsplit('/').next() == Some(source) && hit.text.contains(excerpt)
        })
        .map_or(0, |index| index + 1)
}

pub fn table(results: &Evidence, key: &[[String; 3]]) -> Result<String> {
    let cases: BTreeSet<_> = key.iter().map(|row| &row[0]).collect();
    ensure!(
        results.len() == PHASES.len()
            && PHASES.iter().all(|phase| {
                results
                    .get(*phase)
                    .is_some_and(|ranks| ranks.keys().collect::<BTreeSet<_>>() == cases)
            }),
        "Evidence does not cover all evaluation cases and phases"
    );
    ensure!(
        results["hash"] == results["rollback"],
        "Rollback evidence differs from hash evidence"
    );
    let mut lines =
        vec!["Case | Expected passage | Hash | Semantic | Rerank | Rollback".to_owned()];
    let mut ranks = Vec::new();
    for [case, source, excerpt] in key {
        let values = PHASES.map(|phase| rank(&results[phase][case], source, excerpt));
        let rendered = values.map(|value| {
            if value == 0 {
                "-".to_owned()
            } else {
                value.to_string()
            }
        });
        lines.push(format!("{case} | {source} | {}", rendered.join(" | ")));
        ranks.push(values);
    }
    for k in [1, TOP_K] {
        let totals: Vec<_> = (0..PHASES.len())
            .map(|phase| {
                ranks
                    .iter()
                    .filter(|values| (1..=k).contains(&values[phase]))
                    .count()
                    .to_string()
            })
            .collect();
        lines.push(format!(
            "Top-{k} hits | /{} | {}",
            key.len(),
            totals.join(" | ")
        ));
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(source: &str, excerpt: &str) -> Hit {
        Hit {
            chunk_id: "chunk".into(),
            source_id: source.into(),
            source_path: format!("demo/{source}"),
            source_content_hash: "hash".into(),
            text: excerpt.into(),
        }
    }

    #[test]
    fn rank_requires_source_and_excerpt() {
        let hits = [
            hit("wanted.txt", "unrelated"),
            hit("other.txt", "expected excerpt"),
            hit("wanted.txt", "the expected excerpt"),
        ];
        assert_eq!(rank(&hits, "wanted.txt", "expected excerpt"), 3);
        assert_eq!(rank(&hits, "wanted.txt", "missing"), 0);
    }

    #[test]
    fn comparison_rejects_rollback_drift() -> Result<()> {
        let mut results: Evidence = PHASES
            .into_iter()
            .map(|phase| (phase.into(), Ranked::from([("01".into(), vec![])])))
            .collect();
        let found = vec![hit("wanted.txt", "expected excerpt")];
        results
            .get_mut("semantic")
            .unwrap()
            .insert("01".into(), found.clone());
        let key = [["01".into(), "wanted.txt".into(), "expected excerpt".into()]];
        let report = table(&results, &key)?;
        assert!(report.contains("01 | wanted.txt | - | 1 | - | -"));
        assert!(report.contains("Top-5 hits | /1 | 0 | 1 | 0 | 0"));
        results
            .get_mut("rollback")
            .unwrap()
            .insert("01".into(), found);
        assert!(table(&results, &key).is_err());
        Ok(())
    }
}
