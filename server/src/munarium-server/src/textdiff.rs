// SPDX-License-Identifier: Apache-2.0
//! Line-oriented unified diffs for applied and draft Matrix assets.

use std::fmt::Write;

const CONTEXT: usize = 3;
const MAX_CELLS: usize = 2_000_000;

/// Return an empty string for identical input. Line tokens retain their
/// endings so a change to the final newline is visible.
pub(crate) fn unified(old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let old: Vec<_> = old.split_inclusive('\n').collect();
    let new: Vec<_> = new.split_inclusive('\n').collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut edits = Vec::new();
    edits.extend(old[..prefix].iter().map(|line| (' ', *line)));
    middle(
        &old[prefix..old.len() - suffix],
        &new[prefix..new.len() - suffix],
        &mut edits,
    );
    edits.extend(old[old.len() - suffix..].iter().map(|line| (' ', *line)));

    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for (index, _) in edits
        .iter()
        .enumerate()
        .filter(|(_, (sign, _))| *sign != ' ')
    {
        let start = index.saturating_sub(CONTEXT);
        let end = (index + CONTEXT + 1).min(edits.len());
        match hunks.last_mut() {
            Some(last) if start <= last.1 => last.1 = end,
            _ => hunks.push((start, end)),
        }
    }

    let mut output = String::new();
    let (mut old_at, mut new_at, mut pos) = (0, 0, 0);
    for (start, end) in hunks {
        old_at += edits[pos..start]
            .iter()
            .filter(|(sign, _)| *sign != '+')
            .count();
        new_at += edits[pos..start]
            .iter()
            .filter(|(sign, _)| *sign != '-')
            .count();
        let lines = &edits[start..end];
        let old_count = lines.iter().filter(|(sign, _)| *sign != '+').count();
        let new_count = lines.iter().filter(|(sign, _)| *sign != '-').count();
        let old_start = old_at + usize::from(old_count != 0);
        let new_start = new_at + usize::from(new_count != 0);
        let _ = writeln!(
            output,
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
        );
        for (sign, line) in lines {
            let _ = write!(output, "{sign}{line}");
            if !line.ends_with('\n') {
                output.push_str("\n\\ No newline at end of file\n");
            }
        }
        old_at += old_count;
        new_at += new_count;
        pos = end;
    }
    output
}

fn middle<'a>(old: &[&'a str], new: &[&'a str], edits: &mut Vec<(char, &'a str)>) {
    let width = new.len() + 1;
    let cells = (old.len() + 1).saturating_mul(width);
    // Bound per-request work. A large changed region is rendered as a
    // replacement while the shared prefix and suffix still supply context.
    if old.is_empty() || new.is_empty() || cells > MAX_CELLS {
        edits.extend(old.iter().map(|line| ('-', *line)));
        edits.extend(new.iter().map(|line| ('+', *line)));
        return;
    }
    let mut lengths = vec![0u32; cells];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            let at = i * width + j;
            lengths[at] = if old[i] == new[j] {
                1 + lengths[at + width + 1]
            } else {
                lengths[at + width].max(lengths[at + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        let at = i * width + j;
        if old[i] == new[j] {
            edits.push((' ', old[i]));
            i += 1;
            j += 1;
        } else if lengths[at + width] >= lengths[at + 1] {
            edits.push(('-', old[i]));
            i += 1;
        } else {
            edits.push(('+', new[j]));
            j += 1;
        }
    }
    edits.extend(old[i..].iter().map(|line| ('-', *line)));
    edits.extend(new[j..].iter().map(|line| ('+', *line)));
}

#[cfg(test)]
mod tests {
    use super::unified;

    #[test]
    fn empty_identical_and_final_newline() {
        assert_eq!(unified("", ""), "");
        assert_eq!(unified("same", "same"), "");
        assert_eq!(unified("", "insert\n"), "@@ -0,0 +1,1 @@\n+insert\n");
        assert_eq!(unified("delete\n", ""), "@@ -1,1 +0,0 @@\n-delete\n");
        assert_eq!(
            unified("word", "word\n"),
            "@@ -1,1 +1,1 @@\n-word\n\\ No newline at end of file\n+word\n"
        );
    }

    #[test]
    fn crlf_is_preserved_and_line_ending_changes_are_visible() {
        assert_eq!(unified("one\r\ntwo\r\n", "one\r\ntwo\r\n"), "");
        assert_eq!(
            unified("one\r\nold\r\n", "one\r\nnew\r\n"),
            "@@ -1,2 +1,2 @@\n one\r\n-old\r\n+new\r\n",
        );
        assert_eq!(
            unified("one\r\n", "one\n"),
            "@@ -1,1 +1,1 @@\n-one\r\n+one\n",
        );
    }

    #[test]
    fn large_inputs_keep_context_and_bound_the_changed_region() {
        let unchanged = "prefix\n".repeat(2_000);
        let suffix = "suffix\n".repeat(2_000);
        let old = format!("{unchanged}old\n{suffix}");
        let new = format!("{unchanged}new\n{suffix}");
        assert_eq!(
            unified(&old, &new),
            "@@ -1998,7 +1998,7 @@\n prefix\n prefix\n prefix\n-old\n+new\n suffix\n suffix\n suffix\n",
        );

        let old = format!(
            "head\n{}middle\n{}tail\n",
            "old\n".repeat(1_000),
            "old\n".repeat(1_000)
        );
        let new = format!(
            "head\n{}middle\n{}tail\n",
            "new\n".repeat(1_000),
            "new\n".repeat(1_000)
        );
        let diff = unified(&old, &new);
        // The work cap treats the common interior line as part of the replacement.
        assert!(diff.starts_with("@@ -1,2003 +1,2003 @@\n head\n-old\n"));
        assert!(diff.ends_with("+new\n tail\n"));
        assert!(diff.contains("\n-middle\n"));
        assert!(diff.contains("\n+middle\n"));
    }

    #[test]
    fn two_changes_in_seventy_lines_get_three_lines_of_context() {
        let old: String = (1..=70).map(|i| format!("line {i}\n")).collect();
        let new = old
            .replace("line 12\n", "first change\n")
            .replace("line 52\n", "second change\n");
        assert_eq!(unified(&old, &new), concat!(
            "@@ -9,7 +9,7 @@\n line 9\n line 10\n line 11\n-line 12\n+first change\n line 13\n line 14\n line 15\n",
            "@@ -49,7 +49,7 @@\n line 49\n line 50\n line 51\n-line 52\n+second change\n line 53\n line 54\n line 55\n"
        ));
    }
}
