// SPDX-License-Identifier: Apache-2.0
//! Context fit is deliberately independent of the billing estimate.
use munarium_api_types::ModelContextDto;
use munarium_core::{KernelError, Result};

#[derive(Clone, Copy)]
pub(crate) struct Window {
    pub tokens: Option<u32>,
    pub output: u32,
}

impl Window {
    pub(crate) fn for_model(
        spec: &munarium_providers::ProviderSpec,
        model: &str,
        output: u32,
    ) -> Self {
        Self {
            tokens: spec.context_windows.get(model).copied(),
            output,
        }
    }

    const FRAMING: u64 = 32;

    pub(crate) fn prefix_room(self, fixed: &str) -> Result<Option<usize>> {
        self.check("", fixed, None)?;
        Ok(self
            .tokens
            .map(|tokens| (tokens - self.output) as usize - Self::FRAMING as usize - fixed.len()))
    }

    // Allow one token per rendered UTF-8 byte, including the system instruction
    // and any schema, plus 32 for framing. Tokenizers and provider framing vary.
    pub(crate) fn check(
        self,
        system: &str,
        prompt: &str,
        schema: Option<&serde_json::Value>,
    ) -> Result<()> {
        if let Some(limit) = self.tokens {
            let required = Self::FRAMING
                + system.len() as u64
                + prompt.len() as u64
                + schema.map_or(0, |s| s.to_string().len() as u64)
                + u64::from(self.output);
            if required > u64::from(limit) {
                return Err(KernelError::InvalidInput(format!(
                    "contextWindows limit {limit} tokens (provider administrator): estimated input plus reserved output does not fit"
                )));
            }
        }
        Ok(())
    }

    /// Render the largest prefix that fits. All callers append whole entries,
    /// so the rendered size never decreases as the prefix grows.
    pub(crate) fn fit(
        self,
        system: &str,
        schema: Option<&serde_json::Value>,
        available: usize,
        render: impl Fn(usize) -> String,
    ) -> Result<(String, ModelContextDto)> {
        let mut keep = available;
        let mut prompt = render(keep);
        if self.check(system, &prompt, schema).is_err() {
            self.check(system, &render(0), schema)?;
            let mut high = keep;
            keep = 0;
            while high - keep > 1 {
                let mid = keep + (high - keep) / 2;
                if self.check(system, &render(mid), schema).is_ok() {
                    keep = mid;
                } else {
                    high = mid;
                }
            }
            prompt = render(keep);
        }
        Ok((
            prompt,
            ModelContextDto {
                window: if self.tokens.is_some() {
                    "known"
                } else {
                    "unknown"
                }
                .into(),
                window_tokens: self.tokens,
                estimate: self.tokens.map(|_| "utf8_bytes_plus_32".into()),
                passages_sent: keep as u32,
                passages_omitted: (available - keep) as u32,
                reserved_output_tokens: self.output,
            },
        ))
    }
}

pub(crate) fn lexical_shortened(query: &str) -> bool {
    munarium_retrieval::lexical_text(query).len() != query.len()
}

/// Names only, never a second copy of the question.
pub(crate) fn shortened_stages(
    lexical: bool,
    stages: &[munarium_retrieval::inference::StageReceipt],
) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    if lexical {
        names.insert("lexical_word_bytes_2046");
    }
    for stage in stages.iter().filter(|r| r.query_shortened) {
        names.insert(stage.stage.as_str());
    }
    names.into_iter().map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_preserves_the_question_and_whole_ranked_prefix() {
        let question = "é".repeat(16_000);
        let entries = ["first", "second", "x"];
        let render = |n| format!("{}{}", question, entries[..n].concat());
        let mut window = Window {
            tokens: None,
            output: 1024,
        };
        let (whole, receipt) = window.fit("sys", None, 3, render).unwrap();
        assert_eq!(whole, render(3));
        assert_eq!(receipt.passages_sent, 3);
        assert_eq!(receipt.estimate, None);
        let minimum = 32 + 3 + 32_000 + window.output;
        window.tokens = Some(minimum + 5);
        let (first, receipt) = window.fit("sys", None, 3, render).unwrap();
        assert_eq!(first, render(1));
        assert_eq!((receipt.passages_sent, receipt.passages_omitted), (1, 2));
        assert!(receipt.estimate.is_some());
        window.tokens = Some(minimum);
        assert_eq!(window.fit("sys", None, 3, render).unwrap().0, question);
        window.tokens = Some(minimum - 1);
        assert!(window.fit("sys", None, 3, render).is_err());
    }
}
