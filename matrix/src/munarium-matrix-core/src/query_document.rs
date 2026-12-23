// SPDX-License-Identifier: Apache-2.0
//! Pure rendering for sealed query-document sections.

use crate::derivation::ComputedDerivation;
use crate::result::TypedResult;
use std::collections::BTreeMap;
use std::fmt::Write;

pub const QUERY_DOCUMENT_RENDER_VERSION: &str = "query-documents@2";

/// Check a reviewed statement against every declared source field.
pub fn history_sources_compare_to_slice(
    statement: &str,
    dialect: &str,
    fields: &BTreeMap<String, String>,
    names: &[String],
) -> bool {
    history_tokens(statement, dialect)
        .is_some_and(|tokens| history_predicate(tokens, dialect, fields, names))
}

/// Apply the same source-scoped guard to the executable statement.
pub fn compiled_history_sources_compare_to_slice(
    statement: &str,
    dialect: &str,
    fields: &BTreeMap<String, String>,
    names: &[String],
    parameter_order: &[String],
) -> bool {
    use sqlparser::tokenizer::Token;
    let Some(tokens) = history_tokens(statement, dialect) else {
        return false;
    };
    let mut index = 0;
    let mut normalized = Vec::new();
    for token in tokens {
        let name = match &token {
            Token::Placeholder(value) if value == "?" => {
                let value = parameter_order.get(index);
                index += 1;
                value
            }
            Token::Placeholder(value) if value.starts_with('$') => value[1..]
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| parameter_order.get(n)),
            _ => {
                normalized.push(token);
                continue;
            }
        };
        let Some(name) = name else {
            return false;
        };
        normalized.push(Token::Colon);
        normalized.push(Token::make_word(name, None));
    }
    history_predicate(normalized, dialect, fields, names)
}

/// Return the text of a past-slice statement if the guard's tokenizer and
/// every supported engine read it the same way.
///
/// Engines differ on comments, string escapes, identifier quoting and the
/// characters that separate or continue a token. The guard does not model each
/// engine. It accepts a small lexical language in which those differences
/// cannot arise and refuses the rest:
///
/// - no comment marker (`--`, `/*`, `*/`, `#`), backslash or control character
///   anywhere, including inside a string literal;
/// - ASCII only outside string literals, so no lookalike keyword or separator;
/// - plain single-quoted strings without a prefix or an embedded quote;
/// - one identifier quote per dialect, around a simple name;
/// - parameters as `:name`, `$n`, `?`, and `@name` for Cosmos only;
/// - no semicolon, bracket, brace or other operator character.
fn history_text<'a>(statement: &'a str, dialect: &str) -> Option<&'a str> {
    // The scan annotation is Matrix's own marker. The DynamoDB adapter removes
    // it before I/O, so it is the one comment that never reaches an engine.
    let statement = match dialect {
        "dynamodb-partiql" => statement
            .strip_prefix(crate::partiql::ALLOW_SCAN_ANNOTATION)
            .unwrap_or(statement),
        _ => statement,
    };
    if ["--", "/*", "*/"].iter().any(|m| statement.contains(m))
        || statement.chars().any(|c| {
            matches!(c, '#' | '\\') || (c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        })
    {
        return None;
    }
    let identifier_quote = match dialect {
        "postgres" | "postgresql" | "dynamodb-partiql" => Some('"'),
        "mysql" => Some('`'),
        _ => None,
    };
    let chars: Vec<char> = statement.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    let start = |c: char| c.is_ascii_alphabetic() || c == '_';
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let quote = |c: char| matches!(c, '\'' | '"' | '`');
    let mut i = 0;
    while let Some(c) = at(i) {
        let previous = i.checked_sub(1).and_then(at);
        match c {
            ' ' | '\t' | '\n' | '\r' | ',' | '(' | ')' | '=' | '<' | '>' | '+' | '-' | '*'
            | '/' | '%' => i += 1,
            '!' if at(i + 1) == Some('=') => i += 2,
            '|' if at(i + 1) == Some('|') && at(i + 2) != Some('|') => i += 2,
            ':' if at(i + 1) == Some(':') && at(i + 2) != Some(':') => i += 2,
            ':' if !previous.is_some_and(part) && at(i + 1).is_some_and(start) => i += 1,
            '@' if dialect == "cosmos"
                && !previous.is_some_and(part)
                && at(i + 1).is_some_and(start) =>
            {
                i += 1
            }
            '?' if !at(i + 1).is_some_and(part) => i += 1,
            '$' if !previous.is_some_and(part) && at(i + 1).is_some_and(|c| c.is_ascii_digit()) => {
                i += 1;
                while at(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
                if at(i).is_some_and(|c| part(c) || quote(c) || c == '$') {
                    return None;
                }
            }
            '.' if previous.is_some_and(|c| part(c) || Some(c) == identifier_quote)
                && at(i + 1).is_some_and(|c| start(c) || Some(c) == identifier_quote) =>
            {
                i += 1
            }
            c if c.is_ascii_digit() => {
                while at(i).is_some_and(|c| c.is_ascii_digit()) {
                    i += 1;
                }
                if at(i) == Some('.') {
                    if !at(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                        return None;
                    }
                    while at(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                        i += 1;
                    }
                    i += 1;
                }
                if at(i).is_some_and(|c| part(c) || quote(c) || matches!(c, '.' | '$' | '@')) {
                    return None;
                }
            }
            c if start(c) => {
                while at(i).is_some_and(part) {
                    i += 1;
                }
                // A name directly before a quote is a prefixed literal such as
                // N'...', E'...', X'...' or a character-set introducer.
                if at(i).is_some_and(quote) {
                    return None;
                }
            }
            '\'' => {
                i += 1;
                while at(i)? != '\'' {
                    i += 1;
                }
                i += 1;
                // A doubled quote is an escape in some engines and two
                // adjacent strings in others.
                if at(i).is_some_and(|c| part(c) || quote(c)) {
                    return None;
                }
            }
            c if Some(c) == identifier_quote => {
                i += 1;
                let name = i;
                while at(i)? != c {
                    if !(part(at(i)?) || matches!(at(i)?, ' ' | '-')) {
                        return None;
                    }
                    i += 1;
                }
                if i == name {
                    return None;
                }
                i += 1;
                if at(i).is_some_and(|c| part(c) || quote(c)) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(statement)
}

/// Tokenize a past-slice statement, or refuse text outside the historical
/// language. Whitespace is dropped; a comment is never whitespace here.
fn history_tokens(statement: &str, dialect: &str) -> Option<Vec<sqlparser::tokenizer::Token>> {
    use sqlparser::dialect::GenericDialect;
    use sqlparser::tokenizer::{Token, Tokenizer, Whitespace};
    let statement = history_text(statement, dialect)?;
    let tokens = Tokenizer::new(&GenericDialect {}, statement)
        .tokenize()
        .ok()?;
    // Only these token kinds are part of the historical language. A comment is
    // a refusal, never whitespace: an engine may execute what it contains.
    if tokens.iter().any(|token| {
        !matches!(
            token,
            Token::Word(_)
                | Token::Number(_, _)
                | Token::SingleQuotedString(_)
                | Token::Placeholder(_)
                | Token::Comma
                | Token::Period
                | Token::LParen
                | Token::RParen
                | Token::Eq
                | Token::Neq
                | Token::Lt
                | Token::Gt
                | Token::LtEq
                | Token::GtEq
                | Token::Plus
                | Token::Minus
                | Token::Mul
                | Token::Div
                | Token::Mod
                | Token::Colon
                | Token::DoubleColon
                | Token::AtSign
                | Token::StringConcat
                | Token::Whitespace(Whitespace::Space | Whitespace::Newline | Whitespace::Tab)
        )
    }) {
        return None;
    }
    Some(
        tokens
            .into_iter()
            .filter(|t| !matches!(t, Token::Whitespace(_)))
            .collect(),
    )
}

fn history_predicate(
    tokens: Vec<sqlparser::tokenizer::Token>,
    dialect: &str,
    fields: &BTreeMap<String, String>,
    names: &[String],
) -> bool {
    use sqlparser::tokenizer::Token;
    // A delimiter is an identifier only in dialects where its meaning is fixed.
    // In particular, MySQL and Cosmos may treat double quotes as string values.
    if tokens.iter().any(|token| match token {
        Token::Word(word) => match word.quote_style {
            None => false,
            Some('"') => !matches!(dialect, "postgres" | "postgresql" | "dynamodb-partiql"),
            Some('`') => dialect != "mysql",
            Some(_) => true,
        },
        _ => false,
    }) {
        return false;
    }
    let kw = |t: &Token, n: &str| matches!(t, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(n));
    let word = |t: &Token| match t {
        Token::Word(w) => Some(w.value.clone()),
        _ => None,
    };
    // A single flat SELECT scope is required. Do not infer the scope of nested queries.
    if tokens.iter().filter(|t| kw(t, "select")).count() != 1
        || tokens.first().is_none_or(|t| !kw(t, "select"))
        || tokens.iter().any(|t| {
            [
                "union",
                "intersect",
                "except",
                "with",
                "or",
                "between",
                "case",
                "having",
                "left",
                "right",
                "full",
                "cross",
            ]
            .iter()
            .any(|n| kw(t, n))
        })
        || tokens.iter().enumerate().any(|(i, token)| {
            kw(token, "not")
                && !(i > 0
                    && kw(&tokens[i - 1], "is")
                    && tokens.get(i + 1).is_some_and(|t| kw(t, "null")))
        })
    {
        return false;
    }
    let Some(from) = tokens.iter().position(|t| kw(t, "from")) else {
        return false;
    };
    if tokens.iter().filter(|t| kw(t, "from")).count() != 1 {
        return false;
    }
    let clause = |t: &Token| {
        [
            "where", "group", "order", "limit", "having", "offset", "fetch",
        ]
        .iter()
        .any(|n| kw(t, n))
    };
    let from_end = tokens
        .iter()
        .enumerate()
        .skip(from + 1)
        .find(|(_, t)| clause(t))
        .map_or(tokens.len(), |(i, _)| i);
    let Some(where_start) = tokens.iter().position(|t| kw(t, "where")) else {
        return false;
    };
    if tokens.iter().filter(|t| kw(t, "where")).count() != 1 {
        return false;
    }
    let where_end = tokens
        .iter()
        .enumerate()
        .skip(where_start + 1)
        .find(|(_, t)| clause(t))
        .map_or(tokens.len(), |(i, _)| i);
    type SourceReference = (String, String, Option<(usize, usize)>);
    let mut tables: Vec<SourceReference> = Vec::new();
    let mut i = from + 1;
    while i < from_end {
        let Some(mut table) = tokens.get(i).and_then(word) else {
            return false;
        };
        i += 1;
        while i + 1 < from_end && matches!(tokens[i], Token::Period) {
            let Some(part) = word(&tokens[i + 1]) else {
                return false;
            };
            table.push('.');
            table.push_str(&part);
            i += 2;
        }
        let mut alias = table.rsplit('.').next().unwrap_or("").to_string();
        if i < from_end && kw(&tokens[i], "as") {
            i += 1;
            let Some(a) = tokens.get(i).and_then(word) else {
                return false;
            };
            alias = a;
            i += 1;
        } else if i < from_end
            && !["join", "inner", "left", "right", "full", "cross", "on"]
                .iter()
                .any(|n| kw(&tokens[i], n))
            && !matches!(tokens[i], Token::Comma)
        {
            let Some(a) = word(&tokens[i]) else {
                return false;
            };
            alias = a;
            i += 1;
        }
        if tables.iter().any(|(_, a, _)| a == &alias) {
            return false;
        }
        tables.push((table, alias, None));
        if i >= from_end {
            break;
        }
        if kw(&tokens[i], "on") {
            i += 1;
            let start = i;
            let mut depth = 0i32;
            while i < from_end {
                match tokens[i] {
                    Token::LParen => depth += 1,
                    Token::RParen => {
                        depth -= 1;
                        if depth < 0 {
                            return false;
                        }
                    }
                    _ => {}
                }
                if depth == 0
                    && (matches!(tokens[i], Token::Comma)
                        || ["join", "inner", "left", "right", "full", "cross"]
                            .iter()
                            .any(|n| kw(&tokens[i], n)))
                {
                    break;
                }
                i += 1;
            }
            if depth != 0 {
                return false;
            }
            tables.last_mut().unwrap().2 = Some((start, i));
        }
        if i == from_end {
            break;
        }
        if matches!(tokens[i], Token::Comma) {
            i += 1;
        } else {
            if ["inner", "left", "right", "full", "cross"]
                .iter()
                .any(|n| kw(&tokens[i], n))
            {
                i += 1;
                if i < from_end && kw(&tokens[i], "outer") {
                    i += 1;
                }
            }
            if i >= from_end || !kw(&tokens[i], "join") {
                return false;
            }
            i += 1;
        }
    }
    if tables.is_empty() || fields.is_empty() {
        return false;
    }
    if !history_filter_allowed(&tokens[where_start + 1..where_end])
        || tables
            .iter()
            .filter_map(|(_, _, on)| *on)
            .any(|(start, end)| !history_filter_allowed(&tokens[start..end]))
    {
        return false;
    }
    let param_len = |ts: &[Token]| -> usize {
        match ts {
            [Token::Colon | Token::AtSign, Token::Word(w), ..] if names.contains(&w.value) => 2,
            [Token::Placeholder(v), ..]
                if names
                    .iter()
                    .any(|n| v == &format!(":{n}") || v == &format!("@{n}")) =>
            {
                1
            }
            [Token::Word(w), ..]
                if w.quote_style.is_none() && names.iter().any(|n| w.value == format!("@{n}")) =>
            {
                1
            }
            _ => 0,
        }
    };
    let has_bound = |ts: &[Token], alias: &str, field: &str, qualified: bool| -> bool {
        let mut depth = 0i32;
        let mut start = 0;
        for end in 0..=ts.len() {
            if end < ts.len() {
                match ts[end] {
                    Token::LParen => depth += 1,
                    Token::RParen => depth -= 1,
                    _ => {}
                }
            }
            if depth < 0 {
                return false;
            }
            if end != ts.len() && !(depth == 0 && kw(&ts[end], "and")) {
                continue;
            }
            let part = &ts[start..end];
            start = end + 1;
            let field_len = |p: &[Token]| -> usize {
                if p.len() >= 3
                    && word(&p[0]).as_deref() == Some(alias)
                    && matches!(p[1], Token::Period)
                    && word(&p[2]).as_deref() == Some(field)
                {
                    3
                } else if !qualified && p.first().and_then(word).as_deref() == Some(field) {
                    1
                } else {
                    0
                }
            };
            let fl = field_len(part);
            if fl > 0
                && part
                    .get(fl)
                    .is_some_and(|t| matches!(t, Token::Eq | Token::Lt | Token::LtEq))
                && param_len(&part[fl + 1..]) > 0
                && fl + 1 + param_len(&part[fl + 1..]) == part.len()
            {
                return true;
            }
            let pl = param_len(part);
            if pl > 0
                && part
                    .get(pl)
                    .is_some_and(|t| matches!(t, Token::Eq | Token::Gt | Token::GtEq))
                && field_len(&part[pl + 1..]) > 0
                && pl + 1 + field_len(&part[pl + 1..]) == part.len()
            {
                return true;
            }
        }
        false
    };
    for (table, alias, on) in &tables {
        let Some(effective) = fields.get(table).map(String::as_str) else {
            return false;
        };
        let qualified = tables.len() > 1;
        if !has_bound(
            &tokens[where_start + 1..where_end],
            alias,
            effective,
            qualified,
        ) && !on
            .is_some_and(|(start, end)| has_bound(&tokens[start..end], alias, effective, qualified))
        {
            return false;
        }
    }
    true
}

/// The historical filter language is deliberately smaller than Mode B SQL.
/// Parse every token so that an AND inside another construct is never a bound.
fn history_filter_allowed(tokens: &[sqlparser::tokenizer::Token]) -> bool {
    use sqlparser::keywords::Keyword;
    use sqlparser::tokenizer::Token;
    struct Filter<'a> {
        tokens: &'a [Token],
        at: usize,
        depth: usize,
    }
    impl Filter<'_> {
        fn keyword(&self, word: &str) -> bool {
            matches!(self.tokens.get(self.at), Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(word))
        }
        fn identifier(&mut self) -> bool {
            match self.tokens.get(self.at) {
                Some(Token::Word(w))
                    if w.quote_style.is_some()
                        || matches!(
                            w.keyword,
                            Keyword::NoKeyword | Keyword::ID | Keyword::VALUE | Keyword::STAGE
                        ) =>
                {
                    self.at += 1;
                    true
                }
                _ => false,
            }
        }
        fn literal(&mut self) -> bool {
            if matches!(
                self.tokens.get(self.at),
                Some(Token::Number(_, _) | Token::SingleQuotedString(_))
            ) || self.keyword("true")
                || self.keyword("false")
                || self.keyword("null")
            {
                self.at += 1;
                true
            } else {
                false
            }
        }
        fn operand(&mut self) -> bool {
            if self.literal() {
                return true;
            }
            if matches!(self.tokens.get(self.at), Some(Token::Colon | Token::AtSign)) {
                self.at += 1;
                return self.identifier();
            }
            if matches!(self.tokens.get(self.at), Some(Token::Placeholder(_))) {
                self.at += 1;
                return true;
            }
            if !self.identifier() {
                return false;
            }
            if matches!(self.tokens.get(self.at), Some(Token::Period)) {
                self.at += 1;
                if !self.identifier() {
                    return false;
                }
            }
            true
        }
        fn predicate(&mut self) -> bool {
            if matches!(self.tokens.get(self.at), Some(Token::LParen)) {
                if self.depth >= 64 {
                    return false;
                }
                self.at += 1;
                self.depth += 1;
                let parsed = self.expression();
                self.depth -= 1;
                if !parsed || !matches!(self.tokens.get(self.at), Some(Token::RParen)) {
                    return false;
                }
                self.at += 1;
                return true;
            }
            if !self.operand() {
                return false;
            }
            if self.keyword("is") {
                self.at += 1;
                if self.keyword("not") {
                    self.at += 1;
                }
                if !self.keyword("null") {
                    return false;
                }
                self.at += 1;
                return true;
            }
            if self.keyword("in") {
                self.at += 1;
                if !matches!(self.tokens.get(self.at), Some(Token::LParen)) {
                    return false;
                }
                self.at += 1;
                if !self.literal() {
                    return false;
                }
                while matches!(self.tokens.get(self.at), Some(Token::Comma)) {
                    self.at += 1;
                    if !self.literal() {
                        return false;
                    }
                }
                if !matches!(self.tokens.get(self.at), Some(Token::RParen)) {
                    return false;
                }
                self.at += 1;
                return true;
            }
            if !matches!(
                self.tokens.get(self.at),
                Some(Token::Eq | Token::Neq | Token::Lt | Token::LtEq | Token::Gt | Token::GtEq)
            ) {
                return false;
            }
            self.at += 1;
            self.operand()
        }
        fn expression(&mut self) -> bool {
            if !self.predicate() {
                return false;
            }
            while self.keyword("and") {
                self.at += 1;
                if !self.predicate() {
                    return false;
                }
            }
            true
        }
    }
    let mut filter = Filter {
        tokens,
        at: 0,
        depth: 0,
    };
    filter.expression() && filter.at == tokens.len()
}

/// One section's result and provenance. The caller must supply the evidence ID
/// and snapshot of the same execution that produced `result`.
pub struct QueryDocumentSection<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub parameters: &'a BTreeMap<String, String>,
    pub result: &'a TypedResult,
    /// True only if the sealed manifest reports complete coverage.
    pub complete: bool,
    pub derivations: &'a [ComputedDerivation],
    pub evidence_id: &'a str,
    pub snapshot: &'a str,
    pub captured_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum QueryDocumentRenderError {
    #[error("invalid output path")]
    InvalidPath,
    #[error("a query document requires at least one section")]
    NoSections,
    #[error("a section has no evidence ID")]
    MissingEvidence,
    #[error("a truncated result cannot be rendered")]
    Truncated,
    #[error("a denied column is present in the result")]
    DeniedColumn,
    #[error("invalid result: {0}")]
    InvalidResult(String),
}

/// Rendered bytes are a function of the inputs; retry callers must retain the
/// first publication's captured times and evidence references.
#[derive(Debug, PartialEq, Eq)]
pub struct QueryDocument {
    pub path: String,
    pub body: String,
}

fn segment_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '|' => out.push_str("&#124;"),
            '\\' => out.push_str("&#92;"),
            '[' => out.push_str("&#91;"),
            ']' => out.push_str("&#93;"),
            '(' => out.push_str("&#40;"),
            ')' => out.push_str("&#41;"),
            '!' => out.push_str("&#33;"),
            '*' => out.push_str("&#42;"),
            '#' => out.push_str("&#35;"),
            '`' => out.push_str("&#96;"),
            '_' => out.push_str("&#95;"),
            '\n' | '\r' => out.push_str("<br>"),
            c if c.is_control() => out.push_str("&#xfffd;"),
            c => out.push(c),
        }
    }
    out
}

pub fn render_query_document(
    prefix: &str,
    name: &str,
    slice: chrono::NaiveDate,
    sections: &[QueryDocumentSection<'_>],
) -> Result<QueryDocument, QueryDocumentRenderError> {
    if prefix.len() > 900
        || !prefix.split('/').all(segment_ok)
        || prefix.split('/').next() == Some("evidence")
        || !segment_ok(name)
    {
        return Err(QueryDocumentRenderError::InvalidPath);
    }
    if sections.is_empty() {
        return Err(QueryDocumentRenderError::NoSections);
    }
    let path = format!("{prefix}/{name}/{slice}.md");
    if path.len() > 1024 {
        return Err(QueryDocumentRenderError::InvalidPath);
    }
    let mut body = format!(
        "# {}\n\nSlice: {slice}\n\nRender version: {QUERY_DOCUMENT_RENDER_VERSION}\n",
        escape(name)
    );
    for section in sections {
        let result = section.result;
        if section.evidence_id.trim().is_empty() {
            return Err(QueryDocumentRenderError::MissingEvidence);
        }
        if result.truncated || !section.complete {
            return Err(QueryDocumentRenderError::Truncated);
        }
        result
            .validate()
            .map_err(|e| QueryDocumentRenderError::InvalidResult(e.to_string()))?;
        if result.schema.columns.iter().any(|column| {
            result.denied_columns.iter().any(|denied| {
                denied.eq_ignore_ascii_case(&column.name) || denied.eq_ignore_ascii_case(&column.id)
            })
        }) {
            return Err(QueryDocumentRenderError::DeniedColumn);
        }
        write!(
            body,
            "\n## {}\n\n{}\n\n",
            escape(section.title),
            escape(section.description)
        )
        .unwrap();
        writeln!(body, "Captured at: {}  ", section.captured_at.to_rfc3339()).unwrap();
        writeln!(body, "Snapshot: {}  ", escape(section.snapshot)).unwrap();
        writeln!(body, "Evidence: {}  ", escape(section.evidence_id)).unwrap();
        writeln!(
            body,
            "Logical result hash: {}  ",
            crate::logical_result_hash(result)
        )
        .unwrap();
        writeln!(body, "Row count: {}  ", result.rows.len()).unwrap();
        body.push_str(
            "Completeness: complete\n\n### Parameters\n\n| Name | Value |\n| --- | --- |\n",
        );
        for (name, value) in section.parameters {
            writeln!(body, "| {} | {} |", escape(name), escape(value)).unwrap();
        }
        body.push_str("\n### Results\n\n");
        for column in &result.schema.columns {
            write!(
                body,
                "| {} ({}, {}) ",
                escape(&column.name),
                column.ty.as_str(),
                escape(column.unit.as_deref().unwrap_or("no unit"))
            )
            .unwrap();
        }
        body.push_str("|\n");
        for _ in &result.schema.columns {
            body.push_str("| --- ");
        }
        body.push_str("|\n");
        let mut rows: Vec<_> = result
            .rows
            .iter()
            .map(|row| {
                let values: Vec<_> = row.cells.iter().map(|cell| cell.canonical_text()).collect();
                let bytes: Vec<_> = row
                    .cells
                    .iter()
                    .map(|cell| cell.canonical_bytes())
                    .collect();
                (bytes, values)
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, values) in rows {
            for value in values {
                match value {
                    Some(value) => write!(body, "| {} ", escape(&value)).unwrap(),
                    None => body.push_str("| *NULL* "),
                }
            }
            body.push_str("|\n");
        }
        body.push_str(
            "\n### Derivations\n\n| Name | Operation | Value | Unit |\n| --- | --- | --- | --- |\n",
        );
        for d in section.derivations {
            writeln!(
                body,
                "| {} | {} | {} | {} |",
                escape(&d.reference),
                d.op.as_str(),
                escape(d.value.as_deref().unwrap_or("undefined")),
                escape(d.unit.as_deref().unwrap_or(""))
            )
            .unwrap();
        }
    }
    Ok(QueryDocument { path, body })
}

#[cfg(test)]
mod tests {
    #[test]
    fn quoted_history_identifiers_follow_the_dialect() {
        use super::*;
        let fields = BTreeMap::from([("t".into(), "e".into())]);
        let names = vec!["p".to_string()];
        let double = "SELECT e FROM t WHERE \"e\" <= :p";
        for dialect in ["postgres", "dynamodb-partiql"] {
            assert!(history_sources_compare_to_slice(
                double, dialect, &fields, &names
            ));
            assert!(compiled_history_sources_compare_to_slice(
                double, dialect, &fields, &names, &names
            ));
        }
        for dialect in ["mysql", "cosmos", "sqlserver"] {
            assert!(!history_sources_compare_to_slice(
                double, dialect, &fields, &names
            ));
            assert!(!compiled_history_sources_compare_to_slice(
                double, dialect, &fields, &names, &names
            ));
        }
        let mysql = "SELECT e FROM t WHERE `e` <= :p";
        assert!(history_sources_compare_to_slice(
            mysql, "mysql", &fields, &names
        ));
        assert!(!history_sources_compare_to_slice(
            mysql, "postgres", &fields, &names
        ));
        assert!(compiled_history_sources_compare_to_slice(
            "SELECT \"e\" FROM \"t\" WHERE \"e\" <= ?",
            "dynamodb-partiql",
            &fields,
            &names,
            &names
        ));
    }

    #[test]
    fn historical_filters_accept_only_the_reviewed_grammar() {
        use super::*;
        let names = vec!["p".to_string()];
        let order = vec!["p".to_string(); 8];
        let fields = BTreeMap::from([
            ("t".into(), "e".into()),
            ("u".into(), "e".into()),
            ("v".into(), "e".into()),
            ("s.t".into(), "e".into()),
        ]);
        let accepted = [
            "SELECT a.e FROM t a JOIN t b ON a.id = b.id AND b.e <= :p WHERE a.e <= :p",
            "SELECT a.e FROM t a, u b, v c WHERE a.e <= :p AND b.e <= :p AND c.e <= :p",
            "SELECT a.e FROM s.t a WHERE a.e <= :p AND a.left_x IS NOT NULL AND a.id IN (1, 2)",
            "SELECT a.e FROM \"t\" a WHERE a.\"e\" <= :p",
        ];
        let rejected = [
            "SELECT e FROM t WHERE flag BETWEEN false AND e <= :p",
            "SELECT e FROM t WHERE CASE WHEN z THEN true AND e <= :p AND true ELSE true END",
            "SELECT a.e FROM t a JOIN t b ON a.id = b.id AND flag BETWEEN false AND b.e <= :p WHERE a.e <= :p",
            "SELECT a.e FROM t a JOIN t b ON CASE WHEN z THEN true AND b.e <= :p AND true ELSE true END WHERE a.e <= :p",
            "SELECT a.e FROM t a JOIN t b ON a.id = b.id WHERE a.e <= :p",
            "SELECT a.e FROM t a JOIN t b ON a.id = b.id OR b.e <= :p WHERE a.e <= :p AND b.e <= :p",
            "SELECT a.e FROM t a JOIN LATERAL u b ON a.id = b.id WHERE a.e <= :p AND b.e <= :p",
            "SELECT a.e FROM t a CROSS APPLY u b WHERE a.e <= :p AND b.e <= :p",
            "SELECT a.e FROM t a, u b, v c WHERE a.e <= :p AND b.e <= :p",
            "SELECT a.e FROM s.t a WHERE a.E <= :p",
            "SELECT c.e FROM t c JOIN x IN c.items WHERE c.e <= :p",
            "SELECT c.e FROM t c WHERE c.e <= :p AND EXISTS (SELECT x FROM u)",
            "SELECT e FROM t WHERE e <= :p AND parent.child.attr = 1",
            "SELECT e FROM t WHERE e <= :p AND x + 1 = 2",
            "SELECT e FROM t WHERE e <= :p GROUP BY e HAVING count(e) > 1",
        ];
        for sql in accepted {
            assert!(
                history_sources_compare_to_slice(sql, "postgres", &fields, &names),
                "{sql}"
            );
            assert!(
                compiled_history_sources_compare_to_slice(sql, "postgres", &fields, &names, &names),
                "{sql}"
            );
        }
        for sql in rejected {
            assert!(
                !history_sources_compare_to_slice(sql, "postgres", &fields, &names),
                "{sql}"
            );
            assert!(
                !compiled_history_sources_compare_to_slice(
                    sql, "postgres", &fields, &names, &names
                ),
                "{sql}"
            );
            for marker in ["$1", "?", "@p"] {
                let compiled = sql.replace(":p", marker);
                assert!(
                    !compiled_history_sources_compare_to_slice(
                        &compiled, "postgres", &fields, &names, &order
                    ),
                    "{compiled}"
                );
            }
        }
    }
    #[test]
    fn history_predicates_enforce_direction_for_all_placeholder_styles() {
        let names = vec!["as_of".to_string()];
        let fields = BTreeMap::from([("records".into(), "effective_at".into())]);
        for (dialect, marker) in [
            ("postgres", "$1"),
            ("mysql", "$1"),
            ("sqlserver", "$1"),
            ("dynamodb-partiql", "?"),
            ("cosmos", "@as_of"),
        ] {
            for (operator, allowed) in [
                ("<=", true),
                ("<", true),
                ("=", true),
                (">=", false),
                (">", false),
            ] {
                let raw = format!("SELECT value FROM records WHERE effective_at {operator} :as_of");
                let compiled =
                    format!("SELECT value FROM records WHERE effective_at {operator} {marker}");
                assert_eq!(
                    history_sources_compare_to_slice(&raw, dialect, &fields, &names),
                    allowed,
                    "{dialect} {raw}"
                );
                assert_eq!(
                    compiled_history_sources_compare_to_slice(
                        &compiled, dialect, &fields, &names, &names
                    ),
                    allowed,
                    "{dialect} {compiled}"
                );
            }
            for (operator, allowed) in [
                (">=", true),
                (">", true),
                ("=", true),
                ("<=", false),
                ("<", false),
            ] {
                let raw =
                    format!("SELECT value FROM records r WHERE :as_of {operator} r.effective_at");
                let compiled =
                    format!("SELECT value FROM records r WHERE {marker} {operator} r.effective_at");
                assert_eq!(
                    history_sources_compare_to_slice(&raw, dialect, &fields, &names),
                    allowed,
                    "{dialect} {raw}"
                );
                assert_eq!(
                    compiled_history_sources_compare_to_slice(
                        &compiled, dialect, &fields, &names, &names
                    ),
                    allowed,
                    "{dialect} {compiled}"
                );
            }
            for suffix in [
                " OR value = 1",
                " UNION SELECT value FROM records WHERE value = 1",
                " AND value IN (SELECT value FROM records WHERE value = 1)",
            ] {
                let raw = format!("SELECT value FROM records WHERE effective_at <= :as_of{suffix}");
                assert!(
                    !history_sources_compare_to_slice(&raw, dialect, &fields, &names),
                    "{dialect} {raw}"
                );
                let sql =
                    format!("SELECT value FROM records WHERE effective_at <= {marker}{suffix}");
                assert!(
                    !compiled_history_sources_compare_to_slice(
                        &sql, dialect, &fields, &names, &names
                    ),
                    "{dialect} {sql}"
                );
            }
        }
    }
    #[test]
    fn history_requires_a_bound_for_every_source_and_one_flat_scope() {
        let names = vec!["as_of".to_string()];
        let fields = BTreeMap::from([("t".into(), "e".into()), ("other".into(), "e".into())]);
        let good = [
            "SELECT t.v FROM t JOIN other o ON t.id = o.id WHERE t.e <= :as_of AND o.e <= :as_of",
            "SELECT t.v FROM t JOIN other o ON t.id = o.id AND o.e <= :as_of WHERE t.e <= :as_of",
            "SELECT t.v FROM t, other o WHERE t.e <= :as_of AND o.e <= :as_of",
        ];
        let bad = [
            "SELECT t.v FROM t JOIN other o ON t.id = o.id WHERE t.e <= :as_of",
            "SELECT (SELECT max(x) FROM other) FROM t WHERE e <= :as_of",
            "SELECT t.v FROM t, other o WHERE o.e <= :as_of",
            "SELECT v FROM t WHERE e <= :as_of AND x IN (SELECT x FROM other)",
            "WITH c AS (SELECT x FROM other) SELECT v FROM t WHERE e <= :as_of",
            "SELECT v FROM (SELECT x FROM other) t WHERE e <= :as_of",
            "SELECT v FROM t WHERE NOT e <= :as_of",
            "SELECT v FROM t WHERE e BETWEEN :as_of AND :as_of",
            "SELECT v FROM t WHERE CAST(e AS DATE) <= :as_of",
            "SELECT v FROM t WHERE max(e) <= :as_of",
            "SELECT v FROM t WHERE e <= '2020-01-01'",
            "SELECT v FROM t WHERE e <= :other",
            "SELECT v FROM t WHERE E <= :as_of",
            "SELECT v FROM t WHERE e <= :as_of OR x = 1",
            "SELECT t.v FROM t JOIN other o ON t.id=o.id WHERE t.e <= :as_of AND o.e >= :as_of",
            "SELECT t.v FROM t JOIN other o ON t.id=o.id WHERE t.e <= :as_of AND wrong.e <= :as_of",
            "SELECT t.v FROM t LEFT JOIN other o ON t.id=o.id AND o.e <= :as_of WHERE t.e <= :as_of",
        ];
        for sql in good {
            assert!(
                history_sources_compare_to_slice(sql, "postgres", &fields, &names),
                "{sql}"
            );
            assert!(
                compiled_history_sources_compare_to_slice(sql, "postgres", &fields, &names, &names),
                "{sql}"
            );
        }
        for sql in bad {
            assert!(
                !history_sources_compare_to_slice(sql, "postgres", &fields, &names),
                "{sql}"
            );
            assert!(
                !compiled_history_sources_compare_to_slice(
                    sql, "postgres", &fields, &names, &names
                ),
                "{sql}"
            );
        }
        assert!(!history_sources_compare_to_slice(
            good[0],
            "postgres",
            &BTreeMap::new(),
            &names
        ));
        for (dialect, marker) in [("postgres", "$1"), ("postgres", "?"), ("cosmos", "@as_of")] {
            let bounded = format!("SELECT t.v FROM t JOIN other o ON t.id = o.id WHERE t.e <= {marker} AND o.e <= {marker}");
            let unbounded =
                format!("SELECT t.v FROM t JOIN other o ON t.id = o.id WHERE t.e <= {marker}");
            let order = vec!["as_of".into(), "as_of".into()];
            assert!(
                compiled_history_sources_compare_to_slice(
                    &bounded, dialect, &fields, &names, &order
                ),
                "{bounded}"
            );
            assert!(
                !compiled_history_sources_compare_to_slice(
                    &unbounded, dialect, &fields, &names, &order
                ),
                "{unbounded}"
            );
        }
        // `@name` is a parameter in Cosmos and a variable elsewhere.
        for dialect in ["postgres", "mysql", "sqlserver", "dynamodb-partiql"] {
            let sql = "SELECT v FROM t WHERE e <= @as_of";
            assert!(
                !history_sources_compare_to_slice(sql, dialect, &fields, &names),
                "{dialect}"
            );
            assert!(
                !compiled_history_sources_compare_to_slice(sql, dialect, &fields, &names, &names),
                "{dialect}"
            );
        }
    }

    const DIALECTS: [&str; 6] = [
        "postgres",
        "postgresql",
        "mysql",
        "sqlserver",
        "cosmos",
        "dynamodb-partiql",
    ];

    /// Assert that neither guard accepts the text, as reviewed or as compiled.
    fn refused(sql: &str, dialect: &str) {
        let fields = BTreeMap::from([("t".to_string(), "e".to_string())]);
        let names = vec!["p".to_string()];
        assert!(
            !history_sources_compare_to_slice(sql, dialect, &fields, &names),
            "reviewed {dialect}: {sql:?}"
        );
        let markers: &[&str] = match dialect {
            "cosmos" => &[":p", "@p"],
            _ => &[":p", "$1", "?"],
        };
        for marker in markers {
            let compiled = sql.replace(":p", marker);
            assert!(
                !compiled_history_sources_compare_to_slice(
                    &compiled, dialect, &fields, &names, &names
                ),
                "compiled {dialect}: {compiled:?}"
            );
        }
    }

    fn accepted(sql: &str, dialect: &str) {
        let fields = BTreeMap::from([("t".to_string(), "e".to_string())]);
        let names = vec!["p".to_string()];
        assert!(
            history_sources_compare_to_slice(sql, dialect, &fields, &names),
            "reviewed {dialect}: {sql:?}"
        );
        assert!(
            compiled_history_sources_compare_to_slice(sql, dialect, &fields, &names, &names),
            "compiled {dialect}: {sql:?}"
        );
    }

    #[test]
    fn past_slices_refuse_every_comment_form() {
        for dialect in DIALECTS {
            accepted("SELECT e FROM t WHERE e <= :p", dialect);
            for sql in [
                // MySQL reads `--1` as `- -1`, so the tail is part of the filter.
                "SELECT e FROM t WHERE e <= :p --1 OR 1=1",
                // MySQL executes the body of a `/*! ... */` comment.
                "SELECT e FROM t WHERE e <= :p /*! OR 1=1 */",
                "SELECT e FROM t WHERE e <= :p /*!80000 OR 1=1 */",
                "SELECT e FROM t WHERE e <= :p /*+ hint */",
                "SELECT e FROM t WHERE e <= :p -- note",
                "SELECT e FROM t WHERE e <= :p --",
                "SELECT e FROM t WHERE e <= :p --\n",
                "SELECT e FROM t WHERE e <= :p /* note */",
                "SELECT e FROM t WHERE e <= :p /**/",
                "SELECT e FROM t /* note */ WHERE e <= :p",
                "/* note */ SELECT e FROM t WHERE e <= :p",
                "SELECT e -- note\n FROM t WHERE e <= :p",
                "SELECT e FROM t WHERE e <= :p # OR 1=1",
                "SELECT e FROM t WHERE e <= :p #\n OR 1=1",
                "SELECT e FROM t WHERE e <= :p ORDER BY e # note",
                // PostgreSQL nests block comments; most engines do not.
                "SELECT e FROM t WHERE e <= :p /* a /* b */ OR 1=1 */",
                "SELECT e FROM t WHERE e <= :p /* a /* b */ c */",
                "SELECT e FROM t WHERE e <= :p */",
                // An unterminated comment runs to the end in some engines.
                "SELECT e FROM t WHERE e <= :p /* OR 1=1",
                // The marker is refused wherever it appears, strings included.
                "SELECT e FROM t WHERE e <= :p AND v = '--'",
                "SELECT e FROM t WHERE e <= :p AND v = '/* x */'",
                "SELECT e FROM t WHERE e <= :p AND v = '#'",
                "SELECT e FROM t WHERE e <= :p AND v = 1--1",
            ] {
                refused(sql, dialect);
            }
        }
    }

    #[test]
    fn the_dynamodb_scan_annotation_is_the_only_accepted_comment() {
        let annotation = crate::partiql::ALLOW_SCAN_ANNOTATION;
        let fields = BTreeMap::from([("t".to_string(), "e".to_string())]);
        let names = vec!["p".to_string()];
        let reviewed = format!("{annotation}SELECT e FROM t WHERE e <= :p");
        let compiled = format!("{annotation}SELECT \"e\" FROM \"t\" WHERE \"e\" <= ?");
        assert!(history_sources_compare_to_slice(
            &reviewed,
            "dynamodb-partiql",
            &fields,
            &names
        ));
        assert!(compiled_history_sources_compare_to_slice(
            &compiled,
            "dynamodb-partiql",
            &fields,
            &names,
            &names
        ));
        for dialect in ["postgres", "mysql", "sqlserver", "cosmos"] {
            refused(&reviewed, dialect);
        }
        for sql in [
            format!("{annotation}{annotation}SELECT e FROM t WHERE e <= :p"),
            format!(" {annotation}SELECT e FROM t WHERE e <= :p"),
            "/* matrix:allow-scan */SELECT e FROM t WHERE e <= :p".to_string(),
            "/*matrix:allow-scan*/ SELECT e FROM t WHERE e <= :p".to_string(),
            format!("SELECT e FROM t WHERE e <= :p {annotation}"),
        ] {
            refused(&sql, "dynamodb-partiql");
        }
    }

    #[test]
    fn past_slices_refuse_text_that_engines_tokenize_differently() {
        for dialect in DIALECTS {
            for sql in [
                // MySQL, and PostgreSQL without standard_conforming_strings,
                // read a backslash as an escape; other engines do not.
                "SELECT e FROM t WHERE e <= :p AND v = 'a\\' AND w = ' OR 1=1 OR w = '",
                "SELECT e FROM t WHERE e <= :p AND v = '\\\\'",
                "SELECT e FROM t WHERE e <= :p AND v = 'a\\nb'",
                "SELECT e \\ FROM t WHERE e <= :p",
                // A doubled quote is an escape or two adjacent strings.
                "SELECT e FROM t WHERE e <= :p AND v = 'it''s'",
                "SELECT e FROM t WHERE e <= :p AND v = 'a'' OR 1=1 OR v = ''b'",
                "SELECT e FROM t WHERE e <= :p AND v = ''''",
                "SELECT e FROM t WHERE e <= :p AND v = 'a",
                // Prefixed literals: national, escape, hex, bit, raw, Unicode
                // and character-set introducers.
                "SELECT e FROM t WHERE e <= :p AND v = N'a'",
                "SELECT e FROM t WHERE e <= :p AND v = n'a'",
                "SELECT e FROM t WHERE e <= :p AND v = E'a'",
                "SELECT e FROM t WHERE e <= :p AND v = e'a'",
                "SELECT e FROM t WHERE e <= :p AND v = X'41'",
                "SELECT e FROM t WHERE e <= :p AND v = B'01'",
                "SELECT e FROM t WHERE e <= :p AND v = R'a'",
                "SELECT e FROM t WHERE e <= :p AND v = U&'a'",
                "SELECT e FROM t WHERE e <= :p AND v = _utf8mb4'a'",
                "SELECT e, N'a' FROM t WHERE e <= :p",
                "SELECT e, E'a' FROM t WHERE e <= :p",
                // SQL Server brackets quote anything, including a quote.
                "SELECT e FROM t WHERE [e] <= :p",
                "SELECT e FROM [t] WHERE e <= :p",
                "SELECT e AS [it's] FROM t WHERE 1 = 1 OR v = ' FROM t WHERE e <= :p AND v = '",
                "SELECT e AS [x] FROM t WHERE e <= :p",
                "SELECT e FROM t WHERE e <= :p AND v = {d '2030-01-01'}",
                // PostgreSQL dollar quoting, which MySQL reads as identifiers.
                "SELECT $$ FROM t WHERE e <= :p $$ FROM t WHERE e <= :p",
                "SELECT e AS $a$ FROM t WHERE e <= :p ORDER BY $a$",
                "SELECT $a$x$a$ FROM t WHERE e <= :p",
                "SELECT e FROM t WHERE e <= :p AND v = $$a$$",
                "SELECT e FROM t WHERE e <= :p$ OR 1=1 OR e <= :p$",
                "SELECT e FROM t WHERE e <= :p AND a$b = 1",
                "SELECT e FROM t WHERE e <= :p AND v = $x",
                // Variables and assignments.
                "SELECT e FROM t WHERE e <= :p AND v = @@version",
                "SELECT e, @v := 1 FROM t WHERE e <= :p",
                "SELECT e FROM t WHERE e <= :p AND a@b = 1",
                // Quoted identifiers that embed a quote, or use an escape.
                "SELECT e FROM t WHERE e <= :p AND \"a\"\"b\" = 1",
                "SELECT e FROM t WHERE e <= :p AND `a``b` = 1",
                "SELECT e FROM t WHERE e <= :p AND \"it's\" = 1 AND v = 'x'",
                "SELECT e FROM t WHERE e <= :p AND `it's` = 1 AND v = 'x'",
                "SELECT e FROM t WHERE e <= :p AND \"\" = 1",
                "SELECT e FROM t WHERE e <= :p AND U&\"e\" = 1",
                "SELECT e FROM t WHERE e <= :p AND \"e",
                // Numbers each engine splits at a different character.
                "SELECT e FROM t WHERE e <= :p AND v = 0x1F",
                "SELECT e FROM t WHERE e <= :p AND v = 1e5",
                "SELECT e FROM t WHERE e <= :p AND v = 1.",
                "SELECT e FROM t WHERE e <= :p AND v = .5",
                "SELECT e FROM t WHERE e <= :p AND v = 1.e",
                "SELECT e FROM t WHERE e <= :p AND v = 1and 1 = 1",
                // Statement separators and other operator characters.
                "SELECT e FROM t WHERE e <= :p;",
                "SELECT e FROM t WHERE e <= :p ORDER BY e;",
                "SELECT e FROM t WHERE e <= :p; SELECT e FROM t",
                "SELECT e FROM t WHERE e <= :p ORDER BY e; DROP TABLE t",
                "SELECT e FROM t; SELECT e FROM t WHERE e <= :p",
                "SELECT e FROM t WHERE e <= :p || 1 = 1",
                "SELECT e FROM t WHERE e <= :p && 1 = 1",
                "SELECT e FROM t WHERE e <= :p | 1",
                "SELECT e FROM t WHERE e <= :p ^ 1",
                "SELECT e FROM t WHERE e <=> :p",
                "SELECT e FROM t WHERE e <= ?1",
                // Control characters, including a NUL that can end a statement.
                "SELECT e FROM t WHERE e <= :p\0 OR 1=1",
                "SELECT e FROM t WHERE e <= :p AND v = 'a\0'",
                "SELECT e FROM t WHERE e <= :p\u{b}OR 1=1",
                "SELECT e FROM t WHERE e <= :p\u{c}OR 1=1",
                "SELECT e FROM t WHERE e <= :p\u{1a}",
                // Lookalike keywords and separators outside the ASCII range.
                "SELECT e FROM t WHERE e <= :p \u{ff2f}\u{ff32} 1=1",
                "SELECT e FROM t WHERE e <= :p \u{39f}R 1=1",
                "SELECT e FROM t WHERE e <= :p O\u{280}R 1=1",
                "SELECT e FROM t WHERE e <= :p\u{2028}OR 1=1",
                "SELECT e FROM t WHERE e <= :p\u{2029}OR 1=1",
                "SELECT e FROM t WHERE e <= :p\u{85}OR 1=1",
                "SELECT e FROM t WHERE e <= :p\u{a0}OR 1=1",
                "SELECT e FROM t WHERE e <= :p\u{3000}OR 1=1",
                "SELECT e FROM t WHERE e <= :p\u{200b}OR 1=1",
                "SELECT e FROM t WHERE e <= :p\u{feff}",
                "SELECT e FROM t\u{a0}u WHERE e <= :p",
                "SELECT e FROM t WHERE \u{435} <= :p",
                "SELECT e FROM t WHERE e \u{2264} :p",
                "SELECT e FROM t WHERE e <= :p AND caf\u{e9} = 1",
            ] {
                refused(sql, dialect);
            }
            // Text inside a plain string literal is content in every engine.
            for sql in [
                "SELECT e FROM t WHERE e <= :p AND v = 'caf\u{e9} \u{2028} OR 1=1'",
                "SELECT e FROM t WHERE e <= :p AND v = ''",
                "SELECT e FROM t WHERE e <= :p AND v = 'a;b [c] \"d\" `e` $$ @f'",
                "SELECT e FROM t WHERE e <= :p AND v = 1.50 AND w <> 20",
                "SELECT e\r\n\tFROM t\nWHERE e <= :p",
            ] {
                accepted(sql, dialect);
            }
        }
        // Each dialect has at most one identifier quote.
        for (sql, dialects) in [
            (
                "SELECT e FROM t WHERE \"e\" <= :p",
                &["postgres", "postgresql", "dynamodb-partiql"][..],
            ),
            ("SELECT e FROM t WHERE `e` <= :p", &["mysql"][..]),
            ("SELECT e FROM t WHERE e <= @p", &["cosmos"][..]),
        ] {
            for dialect in DIALECTS {
                if dialects.contains(&dialect) {
                    accepted(sql, dialect);
                } else {
                    refused(sql, dialect);
                }
            }
        }
    }

    #[test]
    fn historical_filters_refuse_constructs_outside_the_allowlist() {
        for dialect in DIALECTS {
            for sql in [
                "SELECT e FROM t WHERE e <= :p AND v IN (SELECT v FROM t)",
                "SELECT e FROM t WHERE e <= :p AND v IN (SELECT 1)",
                "SELECT e FROM t WHERE e <= :p AND v IN (:p)",
                "SELECT e FROM t WHERE e <= :p AND v IN ()",
                "SELECT e FROM t WHERE e <= :p AND v IS NOT DISTINCT FROM w",
                "SELECT e FROM t WHERE e <= :p AND v IS DISTINCT FROM w",
                "SELECT e FROM t WHERE e IS NOT DISTINCT FROM :p",
                "SELECT e FROM t WHERE e <= :p AND v IS NOT TRUE",
                "SELECT e FROM t WHERE e <= :p AND v IS UNKNOWN",
                "SELECT e FROM t WHERE e <= :p AND v LIKE 'a'",
                "SELECT e FROM t WHERE e <= :p AND v = ANY (w)",
                "SELECT e FROM t WHERE e <= :p XOR 1 = 1",
                "SELECT e FROM t WHERE (e <= :p)",
                "SELECT e FROM t WHERE e <= :p AND (v = 1 OR v = 2)",
            ] {
                refused(sql, dialect);
            }
            // A comparison between two columns is a filter like any other.
            for sql in [
                "SELECT e FROM t WHERE e <= :p AND v = w",
                "SELECT e FROM t WHERE e <= :p AND t.v <> t.w AND (v < w AND w >= 1)",
                "SELECT a.e FROM t a JOIN t b ON a.v = b.w AND b.e <= :p WHERE a.e <= :p",
                "SELECT e FROM t WHERE e <= :p AND v IN (1, 'a', NULL, true)",
            ] {
                accepted(sql, dialect);
            }
        }
    }

    #[test]
    fn compiler_quoted_history_field_is_recognized() {
        assert!(compiled_history_sources_compare_to_slice(
            "SELECT \"region\" FROM \"events\" WHERE \"effective_on\" <= ?",
            "postgres",
            &BTreeMap::from([("events".into(), "effective_on".into())]),
            &["as_of".into()],
            &["as_of".into()],
        ));
        assert!(!compiled_history_sources_compare_to_slice(
            "SELECT 'effective_on' FROM events WHERE region = ?",
            "postgres",
            &BTreeMap::from([("events".into(), "effective_on".into())]),
            &["as_of".into()],
            &["as_of".into()],
        ));
        let names = ["as_of".into()];
        let order = ["other".into(), "as_of".into()];
        assert!(!compiled_history_sources_compare_to_slice(
            "SELECT effective_on FROM events WHERE effective_on <= $1 AND other = $2",
            "postgres",
            &BTreeMap::from([("events".into(), "effective_on".into())]),
            &names,
            &order,
        ));
        assert!(!compiled_history_sources_compare_to_slice(
            "SELECT effective_on FROM events WHERE effective_on <= ? AND other = ?",
            "postgres",
            &BTreeMap::from([("events".into(), "effective_on".into())]),
            &names,
            &order,
        ));
    }
    use super::*;
    use crate::{AuthorizationClass, Column, ColumnType, ResultSchema, Row, RowIdRule, Value};

    fn result() -> TypedResult {
        TypedResult {
            schema: ResultSchema {
                columns: vec![
                    Column::new("id", "id", ColumnType::Int64).key(),
                    Column::new("amount", "amount", ColumnType::Int64).unit("USD"),
                ],
                row_id_rule: RowIdRule::Keys,
                order_by: vec![],
            },
            rows: vec![
                Row::new(vec![Value::Int64(2), Value::Int64(20)]),
                Row::new(vec![Value::Int64(1), Value::Int64(10)]),
            ],
            truncated: false,
            denied_columns: vec!["secret".into()],
            authorization_class: AuthorizationClass::default(),
        }
    }

    fn section<'a>(
        result: &'a TypedResult,
        params: &'a BTreeMap<String, String>,
        evidence: &'a str,
    ) -> QueryDocumentSection<'a> {
        QueryDocumentSection {
            title: "Pipeline",
            description: "Open | opportunities",
            parameters: params,
            result,
            complete: true,
            derivations: &[],
            evidence_id: evidence,
            snapshot: "position-1",
            captured_at: chrono::DateTime::parse_from_rfc3339("2026-10-31T12:00:00Z")
                .unwrap()
                .to_utc(),
        }
    }

    #[test]
    fn escapes_markdown_distinguishes_null_and_sorts_position_rows() {
        assert_eq!(
            escape("[]()!*#`_<>|\\"),
            "&#91;&#93;&#40;&#41;&#33;&#42;&#35;&#96;&#95;&lt;&gt;&#124;&#92;"
        );
        let mut data = TypedResult {
            schema: ResultSchema {
                columns: vec![Column::new("text", "text", ColumnType::String).nullable()],
                row_id_rule: RowIdRule::Position,
                order_by: vec!["text".into()],
            },
            rows: vec![
                Row::new(vec![Value::String("z".into())]),
                Row::new(vec![Value::String("[]()!*#`_<>|\\".into())]),
                Row::new(vec![Value::Null]),
                Row::new(vec![Value::String("".into())]),
            ],
            truncated: false,
            denied_columns: vec![],
            authorization_class: AuthorizationClass::default(),
        };
        let date = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        let params = BTreeMap::new();
        let render = |data: &TypedResult| {
            render_query_document("reports", "sample", date, &[section(data, &params, "ev")])
                .unwrap()
                .body
        };
        let first = render(&data);
        assert!(first.contains("| *NULL* |"));
        assert!(first.contains("|  |"));
        assert!(first.contains("&#91;&#93;&#40;&#41;&#33;&#42;&#35;&#96;&#95;&lt;&gt;&#124;&#92;"));
        data.rows.reverse();
        let second = render(&data);
        let table = |body: &str| {
            body.split("### Results\n\n")
                .nth(1)
                .unwrap()
                .split("\n### Derivations")
                .next()
                .unwrap()
                .to_string()
        };
        assert_eq!(table(&first), table(&second));
        assert!(first.contains("Render version: query-documents@2"));
    }

    #[test]
    fn renders_distinct_slices_and_two_separately_cited_sections() {
        let data = result();
        let params = BTreeMap::from([("as_of".into(), "2026-10-31".into())]);
        let sections = [
            section(&data, &params, "ev-one"),
            section(&data, &params, "ev-two"),
        ];
        let date = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        let a = render_query_document("reports/pipeline", "monthly", date, &sections).unwrap();
        assert_eq!(
            a,
            render_query_document("reports/pipeline", "monthly", date, &sections).unwrap()
        );
        assert_eq!(a.path, "reports/pipeline/monthly/2026-10-31.md");
        assert_ne!(
            a.path,
            render_query_document(
                "reports/pipeline",
                "monthly",
                date.succ_opt().unwrap(),
                &sections
            )
            .unwrap()
            .path
        );
        assert!(a.body.contains("Evidence: ev-one") && a.body.contains("Evidence: ev-two"));
        assert!(a.body.contains("amount (int64, USD)"));
        assert!(a.body.contains("Open &#124; opportunities"));
        assert!(!a.body.contains("secret"));
        let mut reversed = data.clone();
        reversed.rows.reverse();
        let other = [
            section(&reversed, &params, "ev-one"),
            section(&reversed, &params, "ev-two"),
        ];
        assert_eq!(
            a,
            render_query_document("reports/pipeline", "monthly", date, &other).unwrap()
        );
    }

    #[test]
    fn refuses_unsafe_or_incomplete_input() {
        let mut data = result();
        let params = BTreeMap::new();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        assert_eq!(
            render_query_document(
                "../reports",
                "monthly",
                date,
                &[section(&data, &params, "ev")]
            ),
            Err(QueryDocumentRenderError::InvalidPath)
        );
        assert_eq!(
            render_query_document(
                "evidence",
                "monthly",
                date,
                &[section(&data, &params, "ev")]
            ),
            Err(QueryDocumentRenderError::InvalidPath)
        );
        assert_eq!(
            render_query_document("reports", "monthly", date, &[section(&data, &params, "")]),
            Err(QueryDocumentRenderError::MissingEvidence)
        );
        data.truncated = true;
        assert_eq!(
            render_query_document("reports", "monthly", date, &[section(&data, &params, "ev")]),
            Err(QueryDocumentRenderError::Truncated)
        );
        data.truncated = false;
        let mut incomplete = section(&data, &params, "ev");
        incomplete.complete = false;
        assert_eq!(
            render_query_document("reports", "monthly", date, &[incomplete]),
            Err(QueryDocumentRenderError::Truncated)
        );
        data.denied_columns.push("AMOUNT".into());
        assert_eq!(
            render_query_document("reports", "monthly", date, &[section(&data, &params, "ev")]),
            Err(QueryDocumentRenderError::DeniedColumn)
        );
    }
}
