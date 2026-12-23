// SPDX-License-Identifier: Apache-2.0
//! Conservative continuation accounting for DynamoDB PartiQL reads.
//!
//! `ExecuteStatement` reports no evaluated-item count. The caller must request
//! `Limit: 1` on every page, making each response cost at most one evaluated
//! item. This state refuses cursors that cannot be resumed and repeated tokens.

use std::collections::BTreeSet;

use munarium_matrix_adapter::Result;
use munarium_matrix_core::Refusal;

/// Pagination state for one query. Tokens are opaque and are never logged.
pub struct Pagination {
    remaining_pages: u64,
    remaining_bytes: u64,
    seen_tokens: BTreeSet<String>,
    next_token: Option<String>,
    complete: bool,
}

impl Pagination {
    /// Construct from the effective row and response-byte limits.
    pub fn new(max_rows: u64, max_bytes: u64) -> Result<Self> {
        if max_rows == 0 || max_bytes == 0 {
            return Err(Refusal::budget_exceeded(
                "DynamoDB query limits must be positive",
            ));
        }
        Ok(Self {
            remaining_pages: max_rows,
            remaining_bytes: max_bytes,
            seen_tokens: BTreeSet::new(),
            next_token: None,
            complete: false,
        })
    }

    /// Cursor to send with the next request. Every request must use `Limit: 1`.
    pub fn next_request(&self) -> Result<Option<&str>> {
        if self.complete {
            return Err(Refusal::partial_result(
                "DynamoDB query is already complete",
            ));
        }
        if self.remaining_pages == 0 {
            return Err(Refusal::budget_exceeded(
                "DynamoDB query exceeded its evaluated-item limit",
            ));
        }
        Ok(self.next_token.as_deref())
    }

    /// Account for a complete response and return whether the query is done.
    /// `has_last_key` means a nonempty `LastEvaluatedKey` was returned.
    pub fn accept_page(
        &mut self,
        items: usize,
        response_bytes: usize,
        next_token: Option<String>,
        has_last_key: bool,
    ) -> Result<bool> {
        self.next_request()?;
        if items > 1 {
            return Err(Refusal::partial_result(
                "DynamoDB exceeded the requested page limit",
            ));
        }
        let bytes = u64::try_from(response_bytes).unwrap_or(u64::MAX);
        self.remaining_bytes = self.remaining_bytes.checked_sub(bytes).ok_or_else(|| {
            Refusal::result_too_large("DynamoDB query exceeded its response-byte limit")
        })?;
        self.remaining_pages -= 1;
        if let Some(token) = next_token {
            if token.is_empty() || token.len() > 32_768 || !self.seen_tokens.insert(token.clone()) {
                return Err(Refusal::partial_result(
                    "DynamoDB returned an invalid or repeated query continuation",
                ));
            }
            self.next_token = Some(token);
        } else if has_last_key {
            return Err(Refusal::partial_result(
                "DynamoDB returned a continuation key without a resumable query token",
            ));
        } else {
            self.next_token = None;
            self.complete = true;
        }
        Ok(self.complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_empty_and_nonempty_pages_until_complete() {
        let mut pages = Pagination::new(3, 100).unwrap();
        assert_eq!(pages.next_request().unwrap(), None);
        assert!(!pages
            .accept_page(0, 10, Some("first".into()), true)
            .unwrap());
        assert_eq!(pages.next_request().unwrap(), Some("first"));
        assert!(!pages
            .accept_page(1, 10, Some("second".into()), true)
            .unwrap());
        assert_eq!(pages.next_request().unwrap(), Some("second"));
        assert!(pages.accept_page(1, 10, None, false).unwrap());
        assert!(pages.next_request().is_err());
    }

    #[test]
    fn refuses_partial_unresumable_over_budget_and_oversized_responses() {
        let mut pages = Pagination::new(3, 20).unwrap();
        assert!(pages.accept_page(1, 3, None, true).is_err());
        let mut pages = Pagination::new(3, 20).unwrap();
        assert!(pages.accept_page(2, 3, None, false).is_err());
        let mut pages = Pagination::new(3, 20).unwrap();
        assert!(pages.accept_page(1, 21, None, false).is_err());
        let mut pages = Pagination::new(2, 20).unwrap();
        pages.accept_page(1, 3, Some("next".into()), false).unwrap();
        assert!(pages.accept_page(1, 3, Some("next".into()), false).is_err());
        let mut pages = Pagination::new(1, 20).unwrap();
        pages.accept_page(1, 3, Some("next".into()), false).unwrap();
        assert_eq!(pages.next_request().unwrap_err().code, "budget_exceeded");
    }
}
