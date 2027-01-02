// SPDX-License-Identifier: Apache-2.0
//! The daily token budget around one completion: reserve the estimate before
//! the provider is called, then settle what was used.
//!
//! Spent tokens are never given back by mistake. Only a call that was refused
//! before it was sent releases its reservation. A failed call settles at the
//! estimate, because the provider may have been reached. A caller that goes
//! away, or a store that fails, leaves the reservation held, and the stale
//! sweep settles it later in the same way.

use munarium_core::budget::{BudgetEstimate, BudgetOutcome, BudgetReservation, BudgetStore};
use munarium_core::provider::{CompletionEstimate, DetailedCompletionResponse};
use munarium_core::{KernelError, Result};
use munarium_providers::{ModelTier, ProviderConfigDoc};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct DailySpend {
    store: Arc<dyn BudgetStore>,
}

impl DailySpend {
    pub fn new(store: Arc<dyn BudgetStore>) -> Self {
        Self { store }
    }

    /// The store itself, for reports, corrections and the stale sweep.
    pub fn store(&self) -> &Arc<dyn BudgetStore> {
        &self.store
    }

    /// Reserve `estimate` against the daily cap of `tier`. Keyed per tier: an
    /// explicit-model request names no tier and passes uncapped.
    pub async fn reserve(
        &self,
        tenant: &str,
        config: &ProviderConfigDoc,
        tier: Option<ModelTier>,
        estimate: CompletionEstimate,
    ) -> Result<Reserved<'_>> {
        let mut reservation = None;
        if let Some(tier) = tier {
            let limit = config.spec.budgets.daily_tokens.for_tier(tier);
            let units = BudgetEstimate {
                units: estimate.total()?,
                revision: Some(CompletionEstimate::REVISION),
            };
            let name = &config.metadata.name;
            let outcome = self
                .store
                .reserve_estimated(tenant, name, tier.as_str(), units, limit)
                .await?;
            reservation = match outcome {
                BudgetOutcome::Unlimited => None,
                BudgetOutcome::Granted(granted) => Some(granted),
                BudgetOutcome::Exhausted {
                    requested,
                    remaining,
                    limit,
                } => {
                    return Err(KernelError::RateLimited(format!(
                        "{}provider config '{name}' tier '{}' has {remaining} of {limit} daily tokens \
                         left and this call needs {requested}; the window resets at midnight UTC",
                        crate::error::DAILY_CAP_PREFIX,
                        tier.as_str(),
                    )));
                }
            };
        }
        Ok(Reserved {
            store: self.store.as_ref(),
            estimate,
            reservation,
        })
    }
}

/// The reservation of one completion. Dropping it leaves it held.
#[must_use]
pub(crate) struct Reserved<'a> {
    store: &'a dyn BudgetStore,
    estimate: CompletionEstimate,
    reservation: Option<BudgetReservation>,
}

impl Reserved<'_> {
    /// The call was refused before it was sent.
    pub async fn release(self) {
        if let Some(held) = self.reservation {
            if self.store.release(&held).await.is_err() {
                tracing::warn!("pre-dispatch tier release failed; estimate retained");
            }
        }
    }

    /// Settle complete observed counts; incomplete or unverified usage retains
    /// at least the estimate and its available subtotal. A settle failure must
    /// not fail a completion that already happened.
    pub async fn settle(self, result: &Result<DetailedCompletionResponse>) {
        let Some(held) = self.reservation else {
            return;
        };
        let accounted = match result {
            Ok(out) => match self.estimate.account(out.usage) {
                Ok(units) => Some(units),
                Err(e) => {
                    tracing::warn!(error = %e, "invalid usage total; retaining budget estimate");
                    None
                }
            },
            Err(_) => None,
        };
        let usage = result.as_ref().ok().map(|out| out.usage);
        if let Err(e) = self
            .store
            .settle_with_evidence(&held, accounted, usage)
            .await
        {
            tracing::warn!(error = %e, "budget settle failed; reservation stands at its estimate");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_core::provider::{CompletionResponse, UsageEvidence, UsageSource};

    fn config() -> ProviderConfigDoc {
        munarium_providers::parse_provider_config(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {name: fixture}\n\
             spec:\n  provider: ollama\n  endpoint: http://127.0.0.1:1\n  models: {fast: fixture}\n  budgets: {dailyTokens: {fast: 1000}}\n",
        )
        .unwrap()
    }

    async fn units(spend: &DailySpend) -> (u128, u128) {
        let rows = spend.store().ledger("t").await.unwrap();
        rows.first()
            .map_or((0, 0), |row| (row.held_units, row.settled_units))
    }

    /// What happens to the reservation in each of the four ways a call ends.
    #[tokio::test]
    async fn only_a_call_that_was_not_sent_gives_its_tokens_back() {
        let spend = DailySpend::new(Arc::new(munarium_store_mem::MemBudgetStore::new()));
        let estimate = CompletionEstimate {
            input: 60,
            output: 40,
        };
        let config = config();
        let reserve = || spend.reserve("t", &config, Some(ModelTier::Fast), estimate);

        reserve().await.unwrap().release().await;
        assert_eq!(units(&spend).await, (0, 0));

        let failed = Err(KernelError::Provider("no answer".into()));
        reserve().await.unwrap().settle(&failed).await;
        assert_eq!(units(&spend).await, (0, 100));

        let answered = Ok(DetailedCompletionResponse {
            response: CompletionResponse {
                text: String::new(),
                stop_reason: "stop".into(),
                input_tokens: 5,
                output_tokens: 2,
                request_hash: String::new(),
            },
            usage: UsageEvidence {
                source: UsageSource::ProviderReported,
                input_tokens: Some(5),
                output_tokens: Some(2),
            },
        });
        reserve().await.unwrap().settle(&answered).await;
        assert_eq!(units(&spend).await, (0, 107));

        // The caller went away.
        drop(reserve().await.unwrap());
        assert_eq!(units(&spend).await, (100, 107));

        // A request without a tier is not capped.
        let uncapped = spend.reserve("t", &config, None, estimate).await.unwrap();
        uncapped.settle(&failed).await;
        assert_eq!(units(&spend).await, (100, 107));
    }
}
