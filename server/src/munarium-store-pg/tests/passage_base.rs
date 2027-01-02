// SPDX-License-Identifier: Apache-2.0
//! An index version can leave its unchanged passages in a base version. A
//! query that reads only the rows of the version itself answers with too few.
//! A version with its passages only in the parts of its index has no rows at
//! all, so a query that asks for documents must also read `index_filter_sources`.

/// File, text and the start of the function that reads passages.
const READERS: &[(&str, &str, &str)] = &[
    (
        "governance.rs",
        include_str!("../src/governance.rs"),
        "pub async fn is_indexed(",
    ),
    (
        "original_reads.rs",
        include_str!("../src/original_reads.rs"),
        "pub async fn is_indexed(",
    ),
    (
        "collections.rs",
        include_str!("../src/collections.rs"),
        "pub async fn indexed_documents(",
    ),
    (
        "certified_answers.rs",
        include_str!("../src/certified_answers.rs"),
        "pub async fn passages(",
    ),
    (
        "certified_answers/passages.sql",
        include_str!("../src/certified_answers/passages.sql"),
        "JOIN collection_chunks k ON",
    ),
];

#[test]
fn the_queries_of_passages_read_the_base_version() {
    for (file, text, start) in READERS {
        let (_, rest) = text.split_once(start).expect(file);
        let function = rest.split("\n}\n").next().unwrap_or(rest);
        assert!(function.contains("passage_base("), "{file}: {start}");
        // A certified answer needs the text of its passages. A version without
        // rows gets none.
        assert!(
            function.contains("index_filter_sources") || file.starts_with("certified_answers"),
            "{file}: {start}"
        );
    }
}
