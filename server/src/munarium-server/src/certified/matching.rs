// SPDX-License-Identifier: Apache-2.0
use caseless::Caseless;
use unicode_normalization::UnicodeNormalization;

pub(super) const RULE: &str = "certified-question/1";

pub(super) fn normalize(input: &str) -> String {
    let nfc: String = input.nfc().collect();
    let mut text: String = nfc
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .default_case_fold()
        .collect();
    if text.ends_with(['?', '.']) {
        text.pop();
    }
    text
}

#[cfg(test)]
#[path = "matching_tests.rs"]
mod tests;
