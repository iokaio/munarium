// SPDX-License-Identifier: Apache-2.0

use munarium_matrix_docsource::{Cursor, DocError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const FORMAT: u8 = 1;

#[derive(Deserialize, Serialize)]
pub(crate) struct Position {
    format: u8,
    scope: String,
    pub request: RequestPosition,
    pub phase: Phase,
    partial: Option<PartialPage>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Phase {
    Enumeration {
        id: String,
        #[serde(default)]
        incomplete: bool,
    },
    Feed,
    Refresh,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RequestPosition {
    Start { limit: usize },
    Continue { cursor: String },
}

#[derive(Deserialize, Serialize)]
struct PartialPage {
    consumed: usize,
    prefix_sha256: String,
}

impl Position {
    pub fn start(scope: &str, max_items: usize) -> Self {
        Self {
            format: FORMAT,
            scope: scope.into(),
            request: RequestPosition::Start {
                limit: max_items.min(2000),
            },
            phase: Phase::Enumeration {
                id: uuid::Uuid::new_v4().simple().to_string(),
                incomplete: false,
            },
            partial: None,
        }
    }

    pub fn restore(cursor: &Cursor, scope: &str) -> Result<Self> {
        cursor.validate()?;
        let state: Self = serde_json::from_str(cursor.as_str()).map_err(|_| DocError::Invalid)?;
        if state.scope != scope {
            return Err(DocError::OutOfScope);
        }
        let valid_position = match &state.request {
            RequestPosition::Start { limit } => {
                (1..=2000).contains(limit)
                    && state.partial.is_some()
                    && matches!(state.phase, Phase::Enumeration { .. })
            }
            RequestPosition::Continue { cursor } => !cursor.is_empty(),
        };
        let valid_phase = match &state.phase {
            Phase::Enumeration { id, .. } => uuid::Uuid::parse_str(id).is_ok(),
            Phase::Refresh => state.partial.is_none(),
            Phase::Feed => true,
        };
        if !valid_position
            || !valid_phase
            || state.format != FORMAT
            || state
                .partial
                .as_ref()
                .is_some_and(|page| page.consumed == 0)
        {
            return Err(DocError::Invalid);
        }
        Ok(state)
    }

    pub fn enumeration(&self) -> Option<(&str, bool, bool)> {
        let Phase::Enumeration { id, incomplete } = &self.phase else {
            return None;
        };
        let first = matches!(self.request, RequestPosition::Start { .. }) && self.partial.is_none();
        Some((id, first, !incomplete))
    }

    pub fn mark_incomplete(&mut self) {
        if let Phase::Enumeration { incomplete, .. } = &mut self.phase {
            *incomplete = true;
        }
    }

    /// Dropbox's item limit is approximate. Replay the same vendor request
    /// when a local page split a response. Verify the consumed prefix before
    /// skipping it, since Dropbox does not promise an identical replay.
    pub fn consumed<T: Serialize>(&self, entries: &[T]) -> Result<usize> {
        let Some(partial) = &self.partial else {
            return Ok(0);
        };
        let prefix = entries
            .get(..partial.consumed)
            .ok_or(DocError::VersionChanged)?;
        if prefix_hash(prefix)? != partial.prefix_sha256 {
            return Err(DocError::VersionChanged);
        }
        Ok(partial.consumed)
    }

    pub fn advance<T: Serialize>(
        mut self,
        vendor_cursor: String,
        has_more: bool,
        entries: &[T],
        consumed: usize,
    ) -> Result<(Cursor, bool)> {
        if vendor_cursor.is_empty()
            || (has_more
                && matches!(&self.request, RequestPosition::Continue { cursor } if *cursor == vendor_cursor))
        {
            return Err(DocError::Invalid);
        }
        let more = has_more || consumed < entries.len();
        if consumed < entries.len() {
            self.partial = Some(PartialPage {
                consumed,
                prefix_sha256: prefix_hash(&entries[..consumed])?,
            });
        } else {
            self.request = RequestPosition::Continue {
                cursor: vendor_cursor,
            };
            self.partial = None;
        }
        if !more {
            self.phase = if matches!(
                self.phase,
                Phase::Enumeration {
                    incomplete: false,
                    ..
                }
            ) {
                Phase::Feed
            } else {
                Phase::Refresh
            };
        }
        let cursor = serde_json::to_string(&self).map_err(|_| DocError::Invalid)?;
        Ok((Cursor::try_new(cursor)?, more))
    }
}

fn prefix_hash<T: Serialize>(entries: &[T]) -> Result<String> {
    let encoded = serde_json::to_vec(entries).map_err(|_| DocError::Invalid)?;
    Ok(hex::encode(Sha256::digest(encoded)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_is_bounded_on_input_and_output() {
        assert!(matches!(
            Position::restore(&Cursor::new("x".repeat(64 * 1024 + 1)), "scope"),
            Err(DocError::TooLarge)
        ));
        assert_eq!(
            Position::start("scope", 1).advance("x".repeat(64 * 1024), false, &[1], 1),
            Err(DocError::TooLarge)
        );
    }

    #[test]
    fn partial_page_replay_checks_prefix_and_scope() {
        let (first, more) = Position::start("scope", 1)
            .advance("vendor".into(), false, &["first", "second"], 1)
            .unwrap();
        assert!(more);
        assert!(!first.as_str().contains("first") && !first.as_str().contains("second"));
        assert!(matches!(
            Position::restore(&first, "other"),
            Err(DocError::OutOfScope)
        ));
        let position = Position::restore(&first, "scope").unwrap();
        assert_eq!(position.consumed(&["first", "second"]), Ok(1));
        assert_eq!(
            position.consumed(&["changed", "second"]),
            Err(DocError::VersionChanged)
        );
        assert_eq!(
            position.consumed::<&str>(&[]),
            Err(DocError::VersionChanged)
        );
    }

    #[test]
    fn malformed_empty_and_nonadvancing_cursors_are_refused() {
        assert!(matches!(
            Position::restore(&Cursor::new("not JSON"), "scope"),
            Err(DocError::Invalid)
        ));
        assert_eq!(
            Position::start("scope", 1).advance(String::new(), false, &[1], 1),
            Err(DocError::Invalid)
        );
        let (cursor, _) = Position::start("scope", 1)
            .advance("vendor".into(), true, &[1], 1)
            .unwrap();
        assert_eq!(
            Position::restore(&cursor, "scope")
                .unwrap()
                .advance("vendor".into(), true, &[2], 1),
            Err(DocError::Invalid)
        );
    }
}
