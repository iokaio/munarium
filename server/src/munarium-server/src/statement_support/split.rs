// SPDX-License-Identifier: Apache-2.0
//! Offsets are half-open UTF-8 byte ranges, including intervening whitespace.

#[derive(Debug)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
    pub statement: bool,
}

fn dot_inside(line: &str, i: usize, start: usize) -> bool {
    let before = &line[start..i];
    let after = &line[i + 1..];
    if before.ends_with(|c: char| c.is_ascii_digit())
        && after.starts_with(|c: char| c.is_ascii_digit())
    {
        return true;
    }
    if start == 0
        && before.trim().bytes().all(|b| b.is_ascii_digit())
        && !before.trim().is_empty()
        && after.starts_with(char::is_whitespace)
    {
        return true;
    }
    let word = before
        .rsplit(|c: char| !c.is_ascii_alphabetic() && c != '.')
        .next()
        .unwrap_or("");
    matches!(
        word,
        "Dr" | "Mr" | "Mrs" | "Ms" | "Prof" | "etc" | "e.g" | "i.e" | "vs" | "U.S" | "U.K" | "Fig"
    ) || (word == "No" && after.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        || matches!(
            (word, after.as_bytes().get(..2)),
            ("e", Some(b"g.")) | ("i", Some(b"e.")) | ("U", Some(b"S." | b"K."))
        )
}

fn suffix(line: &str, mut end: usize) -> usize {
    loop {
        let rest = &line[end..];
        let tail = rest
            .trim_start_matches(['.', '!', '?', '。', '！', '？', '"', '”', '’', ')'])
            .trim_start();
        end = line.len() - tail.len();
        let Some((label, _)) = tail.strip_prefix('[').and_then(|s| s.split_once(']')) else {
            return end;
        };
        if label.contains('[') || label.is_empty() {
            return end;
        }
        end += label.len() + 2;
    }
}

pub(crate) fn split(text: &str) -> Vec<Span> {
    let mut spans: Vec<Span> = vec![];
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let Some(last) = spans.last_mut() {
                last.end += line.len();
                offset += line.len();
                continue;
            }
        }
        let heading = trimmed.trim_start_matches('#');
        let table = trimmed.starts_with('|');
        let layout = (heading.len() < trimmed.len()
            && (heading.is_empty() || heading.starts_with(char::is_whitespace)))
            || (table && trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')));
        let mut start = 0;
        let mut pos = 0;
        let mut question = false;
        while start < line.len() {
            let mut end = line.len();
            while !layout && pos < line.len() {
                let Some(c) = line[pos..].chars().next() else {
                    break;
                };
                let i = pos;
                pos += c.len_utf8();
                if c == '[' {
                    if let Some((label, _)) = line[pos..].split_once(']') {
                        if !label.contains('[') {
                            pos += label.len() + 1;
                            continue;
                        }
                    }
                }
                if table && c == '|' && !line[start..i].trim_matches(['|', ' ', '\t']).is_empty() {
                    end = pos;
                    if line[end..].trim().is_empty() {
                        end = line.len();
                    }
                    break;
                }
                if matches!(c, '.' | '!' | '?' | '。' | '！' | '？')
                    && !(c == '.' && dot_inside(line, i, start))
                {
                    question = matches!(c, '?' | '？');
                    end = suffix(line, pos);
                    if line[end..]
                        .trim_matches(['|', ' ', '\t', '\r', '\n'])
                        .is_empty()
                    {
                        end = line.len();
                    }
                    break;
                }
            }
            let part = &line[start..end];
            spans.push(Span {
                start: offset + start,
                end: offset + end,
                statement: !layout && !question && !part.trim().is_empty(),
            });
            start = end;
            pos = end;
            question = false;
        }
        offset += line.len();
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_answers_keep_their_own_span() {
        let input = "No. Next item No. 7. Total? 42. Details follow.";
        assert_eq!(
            split(input)
                .iter()
                .map(|s| input[s.start..s.end].trim())
                .collect::<Vec<_>>(),
            [
                "No.",
                "Next item No. 7.",
                "Total?",
                "42.",
                "Details follow."
            ]
        );
    }

    #[test]
    fn prose_with_a_pipe_is_one_statement() {
        let input = "The ratio is a | b.";
        let spans = split(input);
        assert_eq!(spans.len(), 1);
        assert_eq!(
            (spans[0].start, spans[0].end, spans[0].statement),
            (0, input.len(), true)
        );
    }

    #[test]
    fn spans_cover_the_original_bytes_once() {
        let text = "# Costs\r\nDr. Smith paid 3.14.Next starts! More?\n1. Café [a/b.txt].\n- Tea. [a/c]\n| A | B |\n|---|---|\n结束。继续？";
        let spans = split(text);
        let mut cursor = 0;
        let mut parts = vec![];
        for span in spans {
            assert_eq!(span.start, cursor);
            assert!(span.end > span.start);
            let part = text[span.start..span.end].trim();
            if !part.is_empty() && part != "|" && !part.starts_with("|---") {
                parts.push((part.trim_matches('|').trim(), span.statement));
            }
            cursor = span.end;
        }
        assert_eq!(cursor, text.len());
        assert_eq!(
            parts,
            [
                ("# Costs", false),
                ("Dr. Smith paid 3.14.", true),
                ("Next starts!", true),
                ("More?", false),
                ("1. Café [a/b.txt].", true),
                ("- Tea. [a/c]", true),
                ("A", true),
                ("B", true),
                ("结束。", true),
                ("继续？", false)
            ]
        );
    }

    #[test]
    fn labels_and_abbreviations_do_not_end_the_sentence() {
        let text = "See e.g. Fig. 2 [c/a.b] [c/d].It costs 1.25! [c/e] What now? [c/f]";
        let spans = split(text);
        assert_eq!(
            spans
                .iter()
                .map(|s| (text[s.start..s.end].trim(), s.statement))
                .collect::<Vec<_>>(),
            [
                ("See e.g. Fig. 2 [c/a.b] [c/d].", true),
                ("It costs 1.25! [c/e]", true),
                ("What now? [c/f]", false)
            ]
        );
    }
}
