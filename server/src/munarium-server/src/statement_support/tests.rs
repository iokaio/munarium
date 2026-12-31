// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_core::inference::{
    EmbedCall, EmbedReply, InferenceEndpoint, RerankReply, StagePolicy, Usage,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[test]
fn statement_support_rejects_ambiguous_and_unserved_labels() {
    let hit = |chunk: &str| TurnHitDto {
        collection: "a".into(),
        chunk_id: chunk.into(),
        source_id: "document".into(),
        source_path: "guide/page.txt".into(),
        source_content_hash: "hash".into(),
        text: "fixture".into(),
        score: 1.0,
    };
    let hits = [hit("one"), hit("two"), hit("omitted")];
    let first = r#"{"source_role":"document_hit","citation_id":"a/one","text":"[a/omitted]"}"#;
    let labels = served(first, &hits);
    let (text, docs) = citations("A [sic] [a/one][guide/page.txt]", &labels).unwrap();
    assert_eq!(text, "A [sic]");
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].chunk_id, "one");
    let second = r#"{"source_role":"document_hit","citation_id":"a/two"}"#;
    let labels = served(&format!("{first}\n{second}"), &hits);
    for label in ["[guide/page.txt]", "[a/omitted]", "[a/one] [b/other]"] {
        assert_eq!(
            citations(label, &labels).unwrap_err(),
            "passage_not_readable"
        );
    }
}

#[derive(Default)]
struct Fixed {
    calls: Mutex<Vec<(String, Vec<String>)>>,
    failure: Option<InferenceFailure>,
}

#[async_trait::async_trait]
impl InferenceEndpoint for Fixed {
    async fn embed(&self, _: EmbedCall<'_>) -> Result<EmbedReply, InferenceFailure> {
        unreachable!()
    }
    async fn rerank(&self, c: RerankCall<'_>) -> Result<RerankReply, InferenceFailure> {
        self.calls
            .lock()
            .unwrap()
            .push((c.query.into(), c.documents.to_vec()));
        if let Some(f) = self.failure {
            return Err(f);
        }
        let scores: Vec<_> = c
            .documents
            .iter()
            .map(|d| match d.as_str() {
                "same" => 0.8,
                "partial" => 0.2,
                _ => -1.0,
            })
            .collect();
        Ok(RerankReply {
            order: (0..scores.len()).rev().collect(),
            scores,
            usage: Usage {
                input_tokens: Some(4),
            },
        })
    }
}
fn stage(fixed: Arc<Fixed>) -> RerankStage {
    RerankStage {
        policy: StagePolicy::Require,
        endpoint: Ok(fixed),
        binding: "fixture".into(),
        model: "fixed-v1".into(),
        max_candidates: 2,
        max_document_bytes: 8,
        instruction: None,
    }
}
fn limits() -> StatementLimitsDto {
    StatementLimitsDto {
        weak: 0.2,
        supported: 0.8,
    }
}

#[test]
fn statement_support_limits_are_revision_specific() {
    assert!(Settings::parse("").unwrap().is_none());
    let settings = Settings::parse(r#"{"model_revision":"fixed-v1","weak":0.2,"supported":0.8}"#)
        .unwrap()
        .unwrap();
    let mut s = stage(Default::default());
    assert!(settings.matches(&s));
    s.model = "fixed-v2".into();
    assert!(!settings.matches(&s));
    s.model = "fixed-v1".into();
    s.instruction = Some("Different task".into());
    assert!(!settings.matches(&s));
    for bad in [
        r#"{"model_revision":"a","weak":1,"supported":1}"#,
        r#"{"model_revision":"a","weak":1}"#,
        r#"{"model_revision":"","weak":0,"supported":1}"#,
    ] {
        assert!(Settings::parse(bad).is_err());
    }
}

#[tokio::test]
async fn statement_support_matches_only_whole_cited_passages() {
    let fixed = Arc::new(Fixed::default());
    let s = stage(fixed.clone());
    let deadline = Instant::now() + Duration::from_secs(3);
    for (docs, expected) in [
        (vec!["other", "same"], "supported"),
        (vec!["partial"], "weak"),
        (vec!["other"], "unsupported"),
    ] {
        let best = score(&s, "Text.", &docs, deadline).await.unwrap();
        assert_eq!(classify(best, limits()), expected);
    }
    assert_eq!(
        score(&s, "Text.", &["same", "too long!"], deadline).await,
        Err("passage_too_long")
    );
    assert_eq!(fixed.calls.lock().unwrap().len(), 3);
    assert_eq!(
        fixed.calls.lock().unwrap()[0],
        (
            "Text.".to_string(),
            vec!["other".to_string(), "same".to_string()]
        )
    );
    assert_eq!(
        score(&s, "Text.", &["same"], Instant::now()).await,
        Err("timeout")
    );
}
#[tokio::test]
async fn statement_support_failures_never_become_scores() {
    use FailureKind::*;
    for (kind, code, reason) in [
        (BudgetExhausted, "daily_cap", "budget_exhausted"),
        (DeadlineExceeded, "queue_deadline", "timeout"),
        (Unavailable, "transport", "unreachable"),
        (InputTooLarge, "input_too_large", "passage_too_long"),
        (InvalidResponse, "model_mismatch", "model_revision"),
        (InvalidResponse, "nonfinite", "invalid_response"),
        (Disabled, "deployment_disabled", "not_enrolled"),
        (ProbeFailed, "probe_failed", "not_enrolled"),
        (Unconfigured, "missing", "not_enrolled"),
    ] {
        let s = stage(Arc::new(Fixed {
            failure: Some(InferenceFailure::new(kind, code)),
            ..Default::default()
        }));
        assert_eq!(
            score(
                &s,
                "Text.",
                &["same"],
                Instant::now() + Duration::from_secs(3)
            )
            .await,
            Err(reason)
        );
    }
}
