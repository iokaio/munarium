// SPDX-License-Identifier: Apache-2.0
//! The documents of one artifact: the facts a document filter compares, and
//! the rows that hold each document's passages.
//!
//! A row is a passage's position in the records, and every engine of the
//! artifact uses the same positions. A filter therefore selects rows, and no
//! engine needs a list of names from outside the artifact.
//!
//! The component is OPTIONAL. An artifact without it, or a reader that does
//! not know it, still answers from a list of documents that the caller
//! supplies. It holds no authorization: the caller checks access first.

use crate::bytes::{le_u32_at, le_u64_at, slice_at};
use crate::Error;

const FORMAT: u32 = 1;

/// What the index version recorded about one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentFacts {
    pub source_id: String,
    pub source_path: String,
    pub media_type: String,
    pub content_sha256: String,
    /// `YYYY-MM-DD` as stated at upload. `None` if no date was stated.
    pub document_date: Option<String>,
}

/// A document must satisfy every part that is present.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentRestriction {
    /// The path starts with one of these. Empty means any path.
    pub path_prefixes: Vec<String>,
    /// Empty means any media type.
    pub media_types: Vec<String>,
    /// One document, by id and content digest.
    pub source: Option<(String, String)>,
    /// Inclusive, as `YYYY-MM-DD`. A document without a date matches no bound.
    pub date_from: Option<String>,
    pub date_to: Option<String>,
}

impl DocumentRestriction {
    pub fn matches(&self, document: &DocumentFacts) -> bool {
        let date = document.document_date.as_deref();
        (self.path_prefixes.is_empty()
            || self
                .path_prefixes
                .iter()
                .any(|p| document.source_path.starts_with(p.as_str())))
            && (self.media_types.is_empty() || self.media_types.contains(&document.media_type))
            && self.source.as_ref().is_none_or(|(id, digest)| {
                *id == document.source_id && *digest == document.content_sha256
            })
            // Dates of this form sort as text in calendar order.
            && self.date_from.as_deref().is_none_or(|from| date.is_some_and(|d| d >= from))
            && self.date_to.as_deref().is_none_or(|to| date.is_some_and(|d| d <= to))
    }
}

/// A set of rows of one artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowSet {
    words: Vec<u64>,
    len: usize,
}

impl RowSet {
    /// An empty set for an artifact with `rows` passages.
    pub fn new(rows: usize) -> Self {
        Self {
            words: vec![0; rows.div_ceil(64)],
            len: 0,
        }
    }

    /// `row` must be below the size given to `new`.
    pub fn insert(&mut self, row: usize) {
        let (word, bit) = (&mut self.words[row / 64], 1u64 << (row % 64));
        self.len += usize::from(*word & bit == 0);
        *word |= bit;
    }

    pub fn contains(&self, row: usize) -> bool {
        self.words
            .get(row / 64)
            .is_some_and(|word| word & (1 << (row % 64)) != 0)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn resident_bytes(&self) -> usize {
        self.words.len() * 8
    }

    /// The rows that are in both sets.
    pub fn intersection(&self, other: &Self) -> Self {
        let words: Vec<u64> = self
            .words
            .iter()
            .zip(&other.words)
            .map(|(a, b)| a & b)
            .collect();
        let len = words.iter().map(|w| w.count_ones() as usize).sum();
        Self { words, len }
    }

    /// The rows in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().enumerate().flat_map(|(i, &word)| {
            std::iter::successors((word != 0).then_some(word), |w| {
                let rest = w & (w - 1);
                (rest != 0).then_some(rest)
            })
            .map(move |w| i * 64 + w.trailing_zeros() as usize)
        })
    }
}

/// Collects the rows of each document while passages are added in row order.
#[derive(Debug)]
pub(crate) struct DocumentTableBuilder {
    table: DocumentTable,
    position: std::collections::HashMap<String, usize>,
}

impl DocumentTableBuilder {
    pub(crate) fn new(mut documents: Vec<DocumentFacts>) -> Result<Self, Error> {
        documents.sort_by(|a, b| a.source_id.cmp(&b.source_id));
        let mut position = std::collections::HashMap::with_capacity(documents.len());
        for (i, d) in documents.iter().enumerate() {
            if position.insert(d.source_id.clone(), i).is_some() {
                return Err(Error::Invalid(format!(
                    "document {:?} is listed twice",
                    d.source_id
                )));
            }
        }
        Ok(Self {
            table: DocumentTable {
                documents: documents.into_iter().map(|d| (d, Vec::new())).collect(),
                rows: 0,
            },
            position,
        })
    }

    /// Record that the next row belongs to `source_id`.
    pub(crate) fn add(&mut self, source_id: &str) -> Result<(), Error> {
        let Some(&i) = self.position.get(source_id) else {
            return Err(Error::Invalid(format!(
                "a passage names document {source_id:?}, which the list of documents lacks"
            )));
        };
        let row = u32::try_from(self.table.rows)
            .map_err(|_| Error::Limit("an artifact holds at most 2^32 passages".into()))?;
        let ranges = &mut self.table.documents[i].1;
        match ranges.last_mut() {
            Some((start, count)) if *start + *count == row => *count += 1,
            _ => ranges.push((row, 1)),
        }
        self.table.rows += 1;
        Ok(())
    }

    /// Documents without a passage are left out.
    pub(crate) fn finish(mut self) -> DocumentTable {
        self.table.documents.retain(|(_, rows)| !rows.is_empty());
        self.table
    }
}

/// The opened component: documents in the order of their ids, each with the
/// ranges of rows (first row, number of rows) that hold its passages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentTable {
    documents: Vec<(DocumentFacts, Vec<(u32, u32)>)>,
    rows: usize,
}

impl DocumentTable {
    /// The passages of every document that satisfies `restriction`.
    pub fn select(&self, restriction: &DocumentRestriction) -> RowSet {
        let mut selected = RowSet::new(self.rows);
        for (document, ranges) in &self.documents {
            if restriction.matches(document) {
                for &(start, count) in ranges {
                    for row in start as usize..start as usize + count as usize {
                        selected.insert(row);
                    }
                }
            }
        }
        selected
    }

    /// Each document and the number of its passages.
    pub(crate) fn passages(self) -> Vec<(String, u64)> {
        let count = |ranges: Vec<(u32, u32)>| ranges.iter().map(|&(_, n)| u64::from(n)).sum();
        let documents = self.documents.into_iter();
        documents.map(|(d, r)| (d.source_id, count(r))).collect()
    }

    /// Every row of the table is the passage of the same document in the
    /// records.
    pub(crate) fn agrees_with(&self, records: &crate::records::Records) -> bool {
        self.rows == records.len()
            && self.documents.iter().all(|(document, ranges)| {
                ranges.iter().all(|&(start, count)| {
                    (start as usize..start as usize + count as usize)
                        .all(|row| records.source(row) == Some(document.source_id.as_str()))
                })
            })
    }

    pub(crate) fn resident_bytes(&self) -> u64 {
        let documents = self.documents.iter().map(|(d, ranges)| {
            let text = d.source_id.len() + d.source_path.len() + d.media_type.len();
            std::mem::size_of_val(d) + text + d.content_sha256.len() + 10 + ranges.len() * 8 + 24
        });
        documents.sum::<usize>() as u64
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&FORMAT.to_le_bytes());
        out.extend_from_slice(&(self.rows as u64).to_le_bytes());
        out.extend_from_slice(&(self.documents.len() as u64).to_le_bytes());
        for (d, ranges) in &self.documents {
            for text in [
                &d.source_id,
                &d.source_path,
                &d.media_type,
                &d.content_sha256,
                d.document_date.as_ref().unwrap_or(&String::new()),
            ] {
                out.extend_from_slice(&(text.len() as u32).to_le_bytes());
                out.extend_from_slice(text.as_bytes());
            }
            out.extend_from_slice(&(ranges.len() as u32).to_le_bytes());
            for (start, count) in ranges {
                out.extend_from_slice(&start.to_le_bytes());
                out.extend_from_slice(&count.to_le_bytes());
            }
        }
        out
    }

    /// Parse bytes from an untrusted store. Every row must belong to exactly
    /// one document, because a row that no document claims would leave every
    /// filtered answer without saying so.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let bad = |what: &str| Error::Integrity(format!("document table: {what}"));
        let number = |pos: &mut usize| -> Result<u32, Error> {
            let v = le_u32_at(bytes, *pos).ok_or_else(|| bad("truncated"))?;
            *pos += 4;
            Ok(v)
        };
        let count = |pos: &mut usize| -> Result<usize, Error> {
            let v = le_u64_at(bytes, *pos).ok_or_else(|| bad("truncated"))?;
            *pos += 8;
            usize::try_from(v).map_err(|_| bad("declared size overflows"))
        };
        let text = |pos: &mut usize| -> Result<String, Error> {
            let len = number(pos)? as usize;
            let raw = slice_at(bytes, *pos, len).ok_or_else(|| bad("truncated"))?;
            *pos += len;
            String::from_utf8(raw.to_vec()).map_err(|_| bad("text is not UTF-8"))
        };
        let mut pos = 0usize;
        let format = number(&mut pos)?;
        if format != FORMAT {
            return Err(Error::Unsupported(format!(
                "document table format {format}, this reader supports {FORMAT}"
            )));
        }
        let (rows, documents) = (count(&mut pos)?, count(&mut pos)?);
        let mut out = Self {
            documents: Vec::new(),
            rows,
        };
        let mut all = Vec::new();
        for _ in 0..documents {
            let facts = DocumentFacts {
                source_id: text(&mut pos)?,
                source_path: text(&mut pos)?,
                media_type: text(&mut pos)?,
                content_sha256: text(&mut pos)?,
                document_date: Some(text(&mut pos)?).filter(|d| !d.is_empty()),
            };
            if (out.documents.last()).is_some_and(|(d, _)| d.source_id >= facts.source_id) {
                return Err(bad("documents are not in order"));
            }
            let mut ranges = Vec::new();
            for _ in 0..number(&mut pos)? {
                let range = (number(&mut pos)?, number(&mut pos)?);
                ranges.push(range);
                all.push(range);
            }
            out.documents.push((facts, ranges));
        }
        if pos != bytes.len() {
            return Err(bad("bytes after the last document"));
        }
        all.sort_unstable();
        let mut next = 0u64;
        for (start, count) in all {
            if u64::from(start) != next || count == 0 {
                return Err(bad("the rows are not covered exactly once"));
            }
            next += u64::from(count);
        }
        if next != rows as u64 {
            return Err(bad("the rows are not covered exactly once"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(id: &str, path: &str, media: &str, date: Option<&str>) -> DocumentFacts {
        DocumentFacts {
            source_id: id.into(),
            source_path: path.into(),
            media_type: media.into(),
            content_sha256: format!("hash-{id}"),
            document_date: date.map(str::to_owned),
        }
    }

    fn table() -> DocumentTable {
        let mut b = DocumentTableBuilder::new(vec![
            facts("c", "notes/c.md", "text/markdown", None),
            facts("a", "notes/a.md", "text/markdown", Some("2024-02-29")),
            facts("b", "mail/b.txt", "text/plain", Some("2024-03-01")),
            facts("empty", "private/no-passage.txt", "text/plain", None),
        ])
        .unwrap();
        for source in ["a", "a", "b", "a", "c"] {
            b.add(source).unwrap();
        }
        assert!(matches!(b.add("unknown"), Err(Error::Invalid(_))));
        let table = b.finish();
        let bytes = table.to_bytes();
        assert!(!bytes.windows(7).any(|w| w == b"private"));
        table
    }

    #[test]
    fn a_restriction_selects_the_rows_of_matching_documents() {
        let table = DocumentTable::from_bytes(&table().to_bytes()).unwrap();
        let rows = |r: DocumentRestriction| table.select(&r).iter().collect::<Vec<_>>();
        let any = DocumentRestriction::default();
        assert_eq!(rows(any.clone()), [0, 1, 2, 3, 4]);
        let prefixes = vec!["notes/".to_string()];
        let notes = DocumentRestriction {
            path_prefixes: prefixes,
            ..any.clone()
        };
        assert_eq!(rows(notes.clone()), [0, 1, 3, 4]);
        // Both bounds are inclusive, and a document without a date never
        // matches, not even a range with an open end.
        let dated = |from: Option<&str>, to: Option<&str>| DocumentRestriction {
            date_from: from.map(str::to_owned),
            date_to: to.map(str::to_owned),
            ..notes.clone()
        };
        assert_eq!(rows(dated(Some("2024-02-29"), None)), [0, 1, 3]);
        assert_eq!(rows(dated(None, Some("2024-02-29"))), [0, 1, 3]);
        assert!(rows(dated(Some("2024-03-01"), None)).is_empty());
        let plain = DocumentRestriction {
            media_types: vec!["text/plain".into()],
            ..any.clone()
        };
        assert_eq!(rows(plain), [2]);
        let one = |digest: &str| DocumentRestriction {
            source: Some(("b".into(), digest.into())),
            ..any.clone()
        };
        assert_eq!(rows(one("hash-b")), [2]);
        assert!(rows(one("an older digest")).is_empty());
    }

    #[test]
    fn damaged_tables_are_refused() {
        let good = table();
        let bytes = good.to_bytes();
        for cut in [0, 3, 19, 30, bytes.len() - 1] {
            assert!(matches!(
                DocumentTable::from_bytes(&bytes[..cut]),
                Err(Error::Integrity(_))
            ));
        }
        for ranges in [
            vec![(2, 2)],
            vec![],
            vec![(2, 1), (9, 1)],
            vec![(u32::MAX, 2)],
        ] {
            let mut wrong = good.clone();
            wrong.documents[1].1 = ranges;
            let refused = DocumentTable::from_bytes(&wrong.to_bytes()).unwrap_err();
            assert!(refused.to_string().contains("exactly once"), "{refused}");
        }
    }

    #[test]
    fn row_sets_count_each_row_once_across_words() {
        let mut set = RowSet::new(130);
        for row in [129, 0, 63, 64, 63] {
            set.insert(row);
        }
        assert_eq!(set.iter().collect::<Vec<_>>(), [0, 63, 64, 129]);
        assert_eq!(
            (set.len(), set.contains(64), set.contains(65)),
            (4, true, false)
        );
        assert!(!set.contains(1_000));
    }
}
