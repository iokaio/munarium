// SPDX-License-Identifier: Apache-2.0
//! A depth-first Box listing position. Ancestors are the only retained frames.

use munarium_matrix_docsource::{DocError, Result};
use serde::{Deserialize, Serialize};

const MAX_FOLDER_DEPTH: usize = 100;
const MAX_MARKER_BYTES: usize = 8 * 1024;

/// Connector checkpoint budget. Box markers are opaque strings.
pub(crate) fn marker_fits(marker: &str) -> bool {
    marker.len() <= MAX_MARKER_BYTES
        && serde_json::to_string(marker).is_ok_and(|encoded| encoded.len() <= MAX_MARKER_BYTES)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Traversal {
    next_root: usize,
    stack: Vec<FolderFrame>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FolderFrame {
    pub(crate) id: String,
    pub(crate) marker: Marker,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    restarted: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Marker {
    Page(Option<String>),
    // Box resumes at the page boundary. To enter a child immediately and
    // revisit the remaining siblings, retain the offset into that page.
    Within {
        token: Option<String>,
        offset: usize,
        limit: usize,
        signature: String,
    },
    Complete,
}

impl Marker {
    fn token(&self) -> Option<&str> {
        match self {
            Self::Page(token) | Self::Within { token, .. } => token.as_deref(),
            Self::Complete => None,
        }
    }

    pub(crate) fn next(token: Option<String>, next: Option<String>) -> Result<Self> {
        match next.filter(|next| !next.is_empty()) {
            Some(next) if token.as_ref() == Some(&next) => Err(DocError::Invalid),
            Some(next) => Ok(Self::Page(Some(next))),
            None => Ok(Self::Complete),
        }
    }
}

impl Traversal {
    pub(crate) fn start(roots: &[String]) -> Self {
        let mut traversal = Self {
            next_root: 0,
            stack: Vec::new(),
        };
        traversal.settle(roots);
        traversal
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub(crate) fn current(&self) -> Result<&FolderFrame> {
        self.validate_depth()?;
        self.stack.last().ok_or(DocError::Invalid)
    }

    pub(crate) fn validate_depth(&self) -> Result<()> {
        if self.stack.len() > MAX_FOLDER_DEPTH {
            return Err(DocError::TooLarge);
        }
        Ok(())
    }

    pub(crate) fn chain(&self) -> Vec<String> {
        self.stack.iter().map(|frame| frame.id.clone()).collect()
    }

    pub(crate) fn check_child(&self, child: &str, roots: &[String]) -> Result<()> {
        if self.stack.len() >= MAX_FOLDER_DEPTH {
            return Err(DocError::TooLarge);
        }
        if roots.iter().any(|root| root == child)
            || self.stack.iter().any(|frame| frame.id == child)
        {
            return Err(DocError::Invalid);
        }
        Ok(())
    }

    pub(crate) fn advance(
        &mut self,
        marker: Marker,
        child: Option<String>,
        roots: &[String],
    ) -> Result<()> {
        self.stack.last_mut().ok_or(DocError::Invalid)?.marker = marker;
        if let Some(id) = child {
            self.stack.push(FolderFrame {
                id,
                marker: Marker::Page(None),
                restarted: false,
            });
        }
        self.settle(roots);
        Ok(())
    }

    pub(crate) fn restart_current(&mut self, roots: &[String]) -> Result<bool> {
        self.current()?;
        Ok(self.restart_from(self.stack.len() - 1, roots))
    }

    pub(crate) fn recover_overlong_marker(&mut self, roots: &[String]) -> bool {
        // Restart or abandon the first offending frame. Its descendants
        // will be dropped, including any other overlong markers.
        let Some(index) = self.stack.iter().position(|frame| {
            frame
                .marker
                .token()
                .is_some_and(|token| !marker_fits(token))
        }) else {
            return false;
        };
        self.restart_from(index, roots);
        true
    }

    fn restart_from(&mut self, index: usize, roots: &[String]) -> bool {
        self.stack.truncate(index + 1);
        let frame = &mut self.stack[index];
        if frame.restarted {
            frame.marker = Marker::Complete;
            self.settle(roots);
            false
        } else {
            frame.restarted = true;
            frame.marker = Marker::Page(None);
            true
        }
    }

    /// Drop a suffix without rewinding the paging positions that still fit.
    /// Measure each removed frame once, including its preceding separator.
    pub(crate) fn discard_suffix_for_size(
        &mut self,
        roots: &[String],
        mut excess: usize,
    ) -> Result<()> {
        while excess > 0 {
            let frame = self.stack.pop().ok_or(DocError::TooLarge)?;
            let encoded = serde_json::to_vec(&frame).map_err(|_| DocError::Invalid)?;
            let separator = usize::from(!self.stack.is_empty());
            excess = excess.saturating_sub(encoded.len() + separator);
        }
        self.settle(roots);
        Ok(())
    }

    fn settle(&mut self, roots: &[String]) {
        while self
            .stack
            .last()
            .is_some_and(|frame| matches!(frame.marker, Marker::Complete))
        {
            self.stack.pop();
        }
        if self.stack.is_empty() {
            if let Some(id) = roots.get(self.next_root) {
                self.next_root += 1;
                self.stack.push(FolderFrame {
                    id: id.clone(),
                    marker: Marker::Page(None),
                    restarted: false,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_matrix_docsource::{Cursor, MAX_CURSOR_BYTES};

    #[test]
    fn checkpoints_at_depth_one_hundred_and_refuses_the_next_level() {
        let roots = vec!["100".into()];
        let mut traversal = Traversal::start(&roots);
        for id in 101..200 {
            let child = id.to_string();
            traversal.check_child(&child, &roots).unwrap();
            traversal
                .advance(
                    Marker::Within {
                        token: Some(format!("opaque+{}=", "a".repeat(240))),
                        offset: 1,
                        limit: 1000,
                        signature: "a".repeat(64),
                    },
                    Some(child),
                    &roots,
                )
                .unwrap();
        }
        let cursor = Cursor::try_new(serde_json::to_string(&traversal).unwrap()).unwrap();
        let mut resumed: Traversal = serde_json::from_str(cursor.as_str()).unwrap();
        assert_eq!(resumed.chain().len(), 100);
        assert_eq!(resumed.current().unwrap().id, "199");
        assert_eq!(resumed.check_child("200", &roots), Err(DocError::TooLarge));

        resumed.stack.push(FolderFrame {
            id: "200".into(),
            marker: Marker::Page(None),
            restarted: false,
        });
        assert!(matches!(resumed.current(), Err(DocError::TooLarge)));
    }

    #[test]
    fn depth_first_paging_fits_over_five_thousand_files_and_one_thousand_siblings() {
        let roots = vec!["10".into()];
        let mut traversal = Traversal::start(&roots);
        let mut files = 0;
        let mut largest = 0;
        // Exercise a page boundary in the parent and in every child. A
        // worker-side inventory is independent of these paging positions.
        for sibling in 0..1100 {
            assert_eq!(traversal.current().unwrap().id, "10");
            let marker = if sibling == 1099 {
                Marker::Complete
            } else if sibling == 999 {
                Marker::next(None, Some("opaque-page#2".into())).unwrap()
            } else {
                Marker::Within {
                    token: (sibling >= 1000).then(|| "opaque-page#2".into()),
                    offset: (sibling + 1) % 1000,
                    limit: 1000,
                    signature: "a".repeat(64),
                }
            };
            let child = (sibling + 100).to_string();
            traversal.check_child(&child, &roots).unwrap();
            traversal
                .advance(marker, Some(child.clone()), &roots)
                .unwrap();
            assert_eq!(traversal.current().unwrap().id, child);
            for file in 0..5 {
                files += 1;
                let marker = if file == 4 {
                    Marker::Complete
                } else {
                    Marker::Page(Some(format!("opaque/{sibling}/{file}?+%=!")))
                };
                traversal.advance(marker, None, &roots).unwrap();
                let encoded = serde_json::to_vec(&traversal).unwrap();
                largest = largest.max(encoded.len());
                traversal = serde_json::from_slice(&encoded).unwrap();
            }
        }
        assert!(traversal.is_empty() && files > 5000);
        assert!(largest <= MAX_CURSOR_BYTES);
    }
}
