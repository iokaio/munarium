// SPDX-License-Identifier: Apache-2.0
use super::*;

#[test]
fn question_matching_v1_preserves_distinctions() {
    for (left, right) in [
        ("Café?", "Cafe\u{301}?"),
        ("  outer\u{2003}", "outer"),
        ("line  \t break", "line break"),
        ("Straße", "STRASSE"),
        ("Σς", "σσ"),
        ("When?", "when."),
        ("When?", "when"),
        ("When.", "when"),
        ("Have 12.50?", "HAVE 12.50"),
    ] {
        assert_eq!(normalize(left), normalize(right), "{left:?} {right:?}");
    }
    for (left, right) in [
        ("Café", "Cafe"),
        ("X 1", "X1"),
        ("X 01", "X 1"),
        ("X.1", "X1"),
        ("ID_3", "ID-3"),
        ("why??", "why?"),
        ("why..", "why."),
        ("why!", "why"),
        ("When? Now", "When Now"),
        ("X-Y", "XY"),
        ("X１", "X1"),
        ("red", "blue"),
    ] {
        assert_ne!(normalize(left), normalize(right), "{left:?} {right:?}");
    }
}
