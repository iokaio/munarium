// SPDX-License-Identifier: Apache-2.0
//! Where each production query on a table with a tenant column gets its
//! tenant condition from. `tenant_inventory.txt` names every query that has
//! none of its own, with the reason. All others must show one for each such
//! table: equal to a bound value, directly or through a join, or through
//! `tenant_query`. An INSERT must name the tenant column.
//!
//! This reads the SQL in string literals and follows aliases, common table
//! expressions and subqueries. It cannot see SQL outside a literal, whether
//! the bound value is the caller's tenant, or a condition pushed onto a
//! literal elsewhere. Only a comparison in WHERE or ON counts, and none beside
//! an OR. It takes the ON of an outer join as a condition for both sides.
//!
//! Print the whole inventory with
//! `cargo test -p munarium-server tenant_inventory -- --nocapture`.

use super::rust_sources::{is_cfg_test, production_files};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::{fs, path::Path};
use syn::visit::Visit;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Source {
    Helper,
    Text,
    Missing,
}

#[derive(Debug, PartialEq, Eq)]
struct Use {
    table: String,
    write: bool,
    source: Source,
}

/// Tenant conditions as sets of equal columns. Set 0 holds bound values.
struct Statement<'a> {
    tables: &'a BTreeSet<String>,
    tokens: Vec<String>,
    /// The closing parenthesis for each opening one.
    close: HashMap<usize, usize>,
    equal: Vec<usize>,
    scopes: Vec<Scope>,
    uses: Vec<(String, bool, usize)>,
}

#[derive(Default)]
struct Scope {
    outer: Option<usize>,
    /// Alias or table name, and its tenant column if it has one.
    names: HashMap<String, Option<usize>>,
    /// Common table expressions, and the tenant column each one returns.
    with: HashMap<String, Option<usize>>,
    /// Tenant columns that an unqualified `tenant_id` can mean.
    listed: Vec<usize>,
}

const BOUND: usize = 0;
const QUERY: [&str; 6] = ["select", "with", "insert", "update", "delete", "values"];
const CLAUSE: [&str; 13] = [
    "select",
    "from",
    "where",
    "join",
    "on",
    "group",
    "order",
    "having",
    "set",
    "returning",
    "case",
    "then",
    "else",
];
/// Words that can follow a table name and are no alias.
const NO_ALIAS: [&str; 26] = [
    "where",
    "join",
    "left",
    "right",
    "inner",
    "full",
    "cross",
    "natural",
    "on",
    "using",
    "group",
    "order",
    "limit",
    "offset",
    "having",
    "union",
    "intersect",
    "except",
    "set",
    "values",
    "returning",
    "for",
    "default",
    "window",
    "fetch",
    "select",
];

/// They put the condition behind the literal.
const HELPERS: [&str; 2] = ["tenant_query", "blob_query"];

fn tokens(sql: &str) -> Vec<String> {
    let lines: Vec<_> = sql
        .lines()
        .map(|line| line.split("--").next().unwrap())
        .collect();
    let text: Vec<char> = lines.join("\n").to_lowercase().chars().collect();
    let mut out = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let start = at;
        let word = |c: char| c.is_alphanumeric() || c == '_';
        match text[at] {
            c if c.is_whitespace() => {
                at += 1;
                continue;
            }
            '\'' => {
                at += 1;
                while at < text.len() && text[at] != '\'' {
                    at += 1;
                }
                at += 1;
            }
            '{' => {
                while at < text.len() && text[at] != '}' {
                    at += 1;
                }
                at += 1;
            }
            c if word(c) || c == '$' => {
                at += 1;
                while at < text.len()
                    && (word(text[at])
                        || text[at] == '.'
                        || (text[at] == '*' && text[at - 1] == '.'))
                {
                    at += 1;
                }
            }
            ':' if text.get(at + 1) == Some(&':') => at += 2,
            _ => at += 1,
        }
        out.push(text[start..at.min(text.len())].iter().collect());
    }
    out
}

impl<'a> Statement<'a> {
    fn read(sql: &str, tables: &'a BTreeSet<String>) -> Vec<Use> {
        let mut statement = Statement {
            tables,
            tokens: tokens(sql),
            close: HashMap::new(),
            equal: vec![BOUND],
            scopes: Vec::new(),
            uses: Vec::new(),
        };
        let end = statement.tokens.len();
        let mut open = Vec::new();
        for at in 0..end {
            match statement.tokens[at].as_str() {
                "(" => open.push(at),
                ")" => {
                    if let Some(start) = open.pop() {
                        statement.close.insert(start, at);
                    }
                }
                _ => {}
            }
        }
        statement.close.extend(open.into_iter().map(|at| (at, end)));
        statement.query(0, end, None);
        let bound = statement.find(BOUND);
        let uses = std::mem::take(&mut statement.uses);
        uses.into_iter()
            .map(|(table, write, column)| Use {
                table,
                write,
                source: if statement.find(column) == bound {
                    Source::Text
                } else {
                    Source::Missing
                },
            })
            .collect()
    }

    fn token(&self, at: usize) -> &str {
        self.tokens.get(at).map_or("", String::as_str)
    }

    /// The next place on the same level.
    fn next(&self, at: usize) -> usize {
        self.close.get(&at).map_or(at, |end| *end) + 1
    }

    fn column(&mut self) -> usize {
        self.equal.push(self.equal.len());
        self.equal.len() - 1
    }

    fn find(&self, mut column: usize) -> usize {
        while self.equal[column] != column {
            column = self.equal[column];
        }
        column
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        self.equal[a] = b;
    }

    /// Every SELECT of a UNION apart. Returns the tenant columns of the result.
    fn query(&mut self, start: usize, end: usize, outer: Option<usize>) -> Vec<usize> {
        let mut parts = Vec::new();
        let (mut from, mut at) = (start, start);
        while at < end {
            if matches!(self.token(at), "union" | "intersect" | "except" | ";") {
                parts.push((from, at));
                from = at + 1 + usize::from(self.token(at + 1) == "all");
            }
            at = self.next(at);
        }
        parts.push((from, end));
        parts
            .into_iter()
            .filter_map(|(from, to)| self.part(from, to, outer))
            .collect()
    }

    fn part(&mut self, start: usize, end: usize, outer: Option<usize>) -> Option<usize> {
        let scope = self.scopes.len();
        self.scopes.push(Scope {
            outer,
            ..Scope::default()
        });
        let mut at = start;
        if self.token(at) == "with" {
            loop {
                at += 1;
                if self.token(at) == "recursive" {
                    at += 1;
                }
                let name = self.token(at).to_string();
                at += 1;
                if self.token(at) == "(" {
                    at = self.next(at);
                }
                while at < end && self.token(at) != "(" {
                    at += 1;
                }
                if at >= end {
                    break;
                }
                let column = self.nested(at, scope);
                self.scopes[scope].with.insert(name, column);
                at = self.next(at);
                if self.token(at) != "," {
                    break;
                }
            }
        }
        let start = at;
        let mut done = Vec::new();
        let (inserted, from) = self.relations(start, end, scope, &mut done);
        self.conditions(start, end, scope, &done, false);
        // What the result says about the tenant.
        let output = match self.token(start) {
            "select" => (start + 1, from.unwrap_or(end)),
            _ => {
                let mut at = start;
                while at < end && self.token(at) != "returning" {
                    at = self.next(at);
                }
                (at, end)
            }
        };
        at = output.0;
        while at < output.1 {
            let token = self.token(at);
            if token.ends_with('*')
                && (token.len() > 1 || at == output.0 || self.token(at - 1) == ",")
            {
                let name = token.trim_end_matches('*').trim_end_matches('.');
                return if name.is_empty() {
                    inserted.or(self.scopes[scope].listed.first().copied())
                } else {
                    self.scopes[scope].names.get(name).copied().flatten()
                };
            }
            if let Some(column) = self.tenant(at, scope) {
                return Some(column);
            }
            at = self.next(at);
        }
        None
    }

    /// The query in parentheses. Equal columns of its parts count as one.
    fn nested(&mut self, open: usize, scope: usize) -> Option<usize> {
        let columns = self.query(open + 1, self.close[&open], Some(scope));
        let all = self.column();
        if columns.is_empty() {
            return None;
        }
        for column in columns {
            self.join(column, all);
        }
        Some(all)
    }

    /// Register FROM, JOIN, UPDATE, DELETE and INSERT targets.
    fn relations(
        &mut self,
        start: usize,
        end: usize,
        scope: usize,
        done: &mut Vec<usize>,
    ) -> (Option<usize>, Option<usize>) {
        let (mut inserted, mut first) = (None, None);
        let (mut listing, mut at) = (false, start);
        while at < end {
            match self.token(at) {
                "insert" => {
                    let table = self.token(at + 2).to_string();
                    at += 3;
                    let mut name = table.clone();
                    if self.token(at) == "as" {
                        name = self.token(at + 1).to_string();
                        at += 2;
                    }
                    if self.tables.contains(&table) {
                        let column = self.column();
                        self.uses.push((table, true, column));
                        self.scopes[scope].names.insert(name, Some(column));
                        inserted = Some(column);
                        if self.token(at) == "(" {
                            let close = self.close[&at];
                            if self.tokens[at..close]
                                .iter()
                                .any(|name| name == "tenant_id")
                            {
                                self.join(column, BOUND);
                            }
                            done.push(at);
                            at = close + 1;
                        }
                    }
                    continue;
                }
                "update" if at == start => at = self.relation(at + 1, scope, true, done),
                "from" if at > start && self.token(at - 1) == "distinct" => at += 1,
                "from" | "join" => {
                    let write = self.token(at - usize::from(at > 0)) == "delete";
                    first = first.or(Some(at));
                    listing = true;
                    at = self.relation(at + 1, scope, write, done);
                }
                "using" if self.token(start) == "delete" && self.token(at + 1) != "(" => {
                    listing = true;
                    at = self.relation(at + 1, scope, false, done);
                }
                "," if listing => at = self.relation(at + 1, scope, false, done),
                "where" | "set" | "group" | "order" | "returning" | "having" | "limit" => {
                    listing = false;
                    at += 1;
                }
                _ => at = self.next(at),
            }
        }
        (inserted, first)
    }

    fn relation(
        &mut self,
        mut at: usize,
        scope: usize,
        write: bool,
        done: &mut Vec<usize>,
    ) -> usize {
        while matches!(self.token(at), "only" | "lateral") {
            at += 1;
        }
        if at >= self.tokens.len() {
            return at;
        }
        let mut name = self.token(at).to_string();
        let column = if name == "(" {
            if self.token(at + 1).starts_with('{') && self.close[&at] == at + 2 {
                // A query inserted as text. Its own literal is read too.
                return self.next(at);
            }
            if !QUERY.contains(&self.token(at + 1)) {
                // A join in parentheses. Its other tables follow as usual.
                return self.relation(at + 1, scope, write, done);
            }
            name.clear();
            done.push(at);
            let column = self.nested(at, scope);
            at = self.next(at);
            column
        } else if self.token(at + 1) == "(" {
            // A function.
            at = self.next(at + 1);
            None
        } else {
            at += 1;
            if let Some(column) = self.with(&name, scope) {
                column
            } else if self.tables.contains(&name) || name.starts_with('{') {
                let column = self.column();
                self.uses.push((name.clone(), write, column));
                Some(column)
            } else {
                None
            }
        };
        if self.token(at) == "as" {
            at += 1;
        }
        let alias = self.token(at);
        if alias.starts_with(|c: char| c.is_alphabetic() || c == '_') && !NO_ALIAS.contains(&alias)
        {
            name = alias.to_string();
            at += 1;
        }
        self.scopes[scope].names.insert(name, column);
        if self.token(at) == "using" && self.token(at + 1) == "(" {
            let names = &self.tokens[at + 2..self.close[&(at + 1)]];
            if names.iter().any(|name| name == "tenant_id") {
                if let Some(column) = column {
                    for other in self.scopes[scope].listed.clone() {
                        self.join(other, column);
                    }
                }
            }
            done.push(at + 1);
            at = self.next(at + 1);
        }
        self.scopes[scope].listed.extend(column);
        at
    }

    fn with(&self, name: &str, scope: usize) -> Option<Option<usize>> {
        let mut next = Some(scope);
        while let Some(scope) = next {
            if let Some(column) = self.scopes[scope].with.get(name) {
                return Some(*column);
            }
            next = self.scopes[scope].outer;
        }
        None
    }

    /// The tenant column that this token names.
    fn tenant(&self, at: usize, scope: usize) -> Option<usize> {
        let qualifier = self.token(at).strip_suffix("tenant_id")?;
        let mut next = Some(scope);
        while let Some(scope) = next {
            let scope = &self.scopes[scope];
            if qualifier.is_empty() {
                let mut listed = scope.listed.iter().map(|column| self.find(*column));
                if let Some(first) = listed.next() {
                    // PostgreSQL refuses an ambiguous name.
                    return listed.all(|column| column == first).then_some(first);
                }
            } else if let Some(column) = scope.names.get(qualifier.strip_suffix('.')?) {
                return *column;
            }
            next = scope.outer;
        }
        None
    }

    /// Find equal tenant columns in WHERE and ON, or from the start if this
    /// is a part of such a clause. A clause with an OR on its level is no
    /// condition.
    fn conditions(&mut self, start: usize, end: usize, scope: usize, done: &[usize], part: bool) {
        let mut clauses = vec![Vec::new()];
        let mut at = start;
        while at < end {
            if CLAUSE.contains(&self.token(at)) {
                clauses.push(Vec::new());
            }
            clauses.last_mut().unwrap().push(at);
            at = self.next(at);
        }
        for (place, clause) in clauses.into_iter().enumerate() {
            let first = clause.first().map_or("", |at| self.token(*at));
            let joins = matches!(first, "from" | "join");
            let counts = (matches!(first, "where" | "on") || (part && place == 0))
                && !clause.iter().any(|at| self.token(*at) == "or");
            for at in clause {
                match self.token(at) {
                    "(" if done.contains(&at) => {}
                    "(" if QUERY.contains(&self.token(at + 1)) => {
                        let column = self.nested(at, scope);
                        let compared = at
                            .checked_sub(1)
                            .filter(|before| matches!(self.token(*before), "=" | "in"))
                            .filter(|before| self.token(before - 1) != "not");
                        if let (true, Some(before), Some(column)) = (counts, compared, column) {
                            for left in self.values(before - 1, scope, true) {
                                if let Some(left) = left.filter(|left| *left != BOUND) {
                                    self.join(left, column);
                                }
                            }
                        }
                    }
                    "(" if (counts || joins) && self.token(at - 1) != "not" => {
                        self.conditions(at + 1, self.close[&at], scope, done, counts)
                    }
                    "(" => self.nested_queries(at, scope, done),
                    "=" | "in" if counts && at > start && self.token(at - 1) != "not" => {
                        let left = self.values(at - 1, scope, true);
                        let right = self.values(at + 1, scope, false);
                        for (left, right) in left.into_iter().zip(right) {
                            if let (Some(left), Some(right)) = (left, right) {
                                self.join(left, right);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Below an OR or NOT no comparison counts for this scope, but a
    /// subquery still has conditions of its own.
    fn nested_queries(&mut self, open: usize, scope: usize, done: &[usize]) {
        let mut at = open + 1;
        while at < self.close[&open] {
            if self.token(at) == "(" && !done.contains(&at) {
                if QUERY.contains(&self.token(at + 1)) {
                    self.nested(at, scope);
                } else {
                    self.nested_queries(at, scope, done);
                }
            }
            at = self.next(at);
        }
    }

    /// One side of a comparison: a tenant column, a bound value, or a row.
    fn values(&self, mut at: usize, scope: usize, left: bool) -> Vec<Option<usize>> {
        let single = |at: usize| match self.token(at) {
            token if token.starts_with(['$', '{', '\'']) || token == "any" => Some(BOUND),
            _ => self.tenant(at, scope),
        };
        if left && self.token(at) == ")" {
            let Some((open, _)) = self.close.iter().find(|(_, close)| **close == at) else {
                return Vec::new();
            };
            at = *open;
        } else if left && at >= 2 && self.token(at - 1) == "::" {
            at -= 2;
        }
        if self.token(at) != "(" {
            return vec![single(at)];
        }
        if QUERY.contains(&self.token(at + 1)) {
            return Vec::new();
        }
        let mut row = Vec::new();
        let (mut item, close) = (at + 1, self.close[&at]);
        let mut place = item;
        while place <= close {
            if place == close || self.token(place) == "," {
                row.push((place == item + 1).then(|| single(item)).flatten());
                item = place + 1;
            }
            place = self.next(place);
        }
        row
    }
}

/// Prose can have the same words. The SQL of this project is in upper case.
fn is_sql(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphabetic())
        .any(|word| matches!(word, "FROM" | "INTO" | "UPDATE" | "JOIN"))
}

/// The SQL literals of a source file, each with the function it is in.
struct Literals<'a> {
    tables: &'a BTreeSet<String>,
    place: Vec<String>,
    uses: BTreeMap<(String, String, bool, Source), usize>,
}

impl Literals<'_> {
    fn add(&mut self, sql: &str, helper: bool) {
        if !is_sql(sql) {
            return;
        }
        let place = self.place.last().cloned().unwrap_or_default();
        // Judge what the helper sends. Its condition may not reach each table.
        let sent = if helper {
            format!("{sql} WHERE tenant_id = $1")
        } else {
            sql.to_string()
        };
        for found in Statement::read(&sent, self.tables) {
            let source = match found.source {
                Source::Text if helper => Source::Helper,
                source => source,
            };
            if !found.table.starts_with('{') || source == Source::Missing {
                let key = (place.clone(), found.table, found.write, source);
                *self.uses.entry(key).or_default() += 1;
            }
        }
    }

    fn within(
        &mut self,
        name: &syn::Ident,
        attrs: &[syn::Attribute],
        visit: impl FnOnce(&mut Self),
    ) {
        if !is_cfg_test(attrs) {
            self.place.push(name.to_string());
            visit(self);
            self.place.pop();
        }
    }
}

impl<'ast> Visit<'ast> for Literals<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_cfg_test(&item.attrs) {
            syn::visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if !is_cfg_test(&item.attrs) {
            syn::visit::visit_item_impl(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.within(&item.sig.ident, &item.attrs, |this| {
            syn::visit::visit_item_fn(this, item)
        });
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.within(&item.sig.ident, &item.attrs, |this| {
            syn::visit::visit_impl_item_fn(this, item)
        });
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.within(&item.ident, &item.attrs, |this| {
            syn::visit::visit_item_const(this, item)
        });
    }

    fn visit_attribute(&mut self, _: &'ast syn::Attribute) {}

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let (syn::Expr::Path(path), Some(syn::Expr::Lit(first))) =
            (&*call.func, call.args.first())
        {
            let name = path.path.segments.last().map(|name| name.ident.to_string());
            if name.is_some_and(|name| HELPERS.contains(&name.as_str())) {
                if let syn::Lit::Str(sql) = &first.lit {
                    self.add(&sql.value(), true);
                }
                return;
            }
        }
        syn::visit::visit_expr_call(self, call);
    }

    fn visit_lit_str(&mut self, literal: &'ast syn::LitStr) {
        self.add(&literal.value(), false);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        fn literals(mut at: syn::buffer::Cursor<'_>, out: &mut Vec<String>) {
            while let Some((_, next)) = at.token_tree() {
                if let Some((literal, _)) = at.literal() {
                    if let Ok(text) = syn::parse_str::<syn::LitStr>(&literal.to_string()) {
                        out.push(text.value());
                    }
                } else if let Some((inner, ..)) = at.any_group() {
                    literals(inner, out);
                }
                at = next;
            }
        }
        let mut found = Vec::new();
        let tokens = syn::buffer::TokenBuffer::new2(call.tokens.clone());
        literals(tokens.begin(), &mut found);
        if call.path.is_ident("concat") {
            found = vec![found.concat()];
        }
        for sql in found {
            self.add(&sql, false);
        }
    }
}

fn read_source<'a>(source: &str, tables: &'a BTreeSet<String>) -> Literals<'a> {
    let mut found = Literals {
        tables,
        place: Vec::new(),
        uses: BTreeMap::new(),
    };
    found.visit_file(&syn::parse_file(source).unwrap());
    found
}

/// The tables whose migrations give them a `tenant_id` column.
fn tenant_tables<'a>(migrations: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    let mut tables = BTreeSet::new();
    for sql in migrations {
        let tokens = tokens(sql);
        for at in 0..tokens.len() {
            let (create, alter) = (tokens[at] == "create", tokens[at] == "alter");
            if !(create || alter) || tokens.get(at + 1).is_none_or(|next| next != "table") {
                continue;
            }
            let mut name = at + 2;
            while matches!(tokens[name].as_str(), "if" | "not" | "exists" | "only") {
                name += 1;
            }
            let mut depth = 0;
            for (place, token) in tokens[name..].iter().enumerate() {
                match token.as_str() {
                    ";" if depth == 0 => break,
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    "tenant_id" => {
                        // The column itself, not a key or a check on it.
                        let before = tokens[name + place - 1].as_str();
                        if (create && depth == 1 && matches!(before, "(" | ","))
                            || (alter && matches!(before, "column" | "exists"))
                        {
                            tables.insert(tokens[name].clone());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    tables
}

/// Compare the queries without a condition of their own with the reasons:
/// `file function table count: reason`.
fn compare(missing: &BTreeMap<String, usize>, reasons: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut given = BTreeMap::new();
    let mut previous = "";
    for line in reasons.lines().filter(|line| !line.starts_with('#')) {
        let (place, reason) = line.split_once(": ").unwrap_or((line, ""));
        let (key, count) = place.rsplit_once(' ').unwrap();
        if reason.trim().len() < 15 {
            problems.push(format!(
                "{key}: say why the query needs no tenant condition"
            ));
        }
        if key <= previous {
            problems.push(format!("{key}: not in order"));
        }
        previous = key;
        given.insert(key, count.parse::<usize>().unwrap());
    }
    for (key, count) in missing {
        match given.remove(key.as_str()) {
            None => problems.push(format!(
                "{key}: {count} without a condition on tenant_id. Add one, or a reason"
            )),
            Some(known) if known != *count => {
                problems.push(format!("{key}: {known} -> {count} without a condition"))
            }
            _ => {}
        }
    }
    problems.extend(given.keys().map(|key| format!("{key}: remove the row")));
    problems
}

#[test]
fn production_queries_keep_tenants_apart() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut migrations: Vec<_> = fs::read_dir(crates.join("munarium-store-pg/migrations"))
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    migrations.sort();
    let tables = tenant_tables(migrations.iter().map(String::as_str));
    assert!(tables.len() > 100, "{}", tables.len());

    let mut missing = BTreeMap::new();
    let mut total = 0;
    for name in [
        "munarium-retrieval-pg",
        "munarium-server",
        "munarium-store-pg",
    ] {
        let dir = crates.join(name).join("src");
        let files: BTreeSet<_> = ["main.rs", "lib.rs"]
            .map(|root| dir.join(root))
            .iter()
            .filter(|root| root.is_file())
            .flat_map(|root| production_files(root))
            .collect();
        for file in files {
            let path = file.strip_prefix(crates).unwrap();
            let path = path.to_str().unwrap().replace('\\', "/");
            let found = read_source(&fs::read_to_string(&file).unwrap(), &tables);
            for ((place, table, write, source), count) in found.uses {
                let access = if write { "write" } else { "read" };
                println!("{path} {place} {table} {access} {source:?} {count}");
                total += count;
                if source == Source::Missing {
                    *missing
                        .entry(format!("{path} {place} {table}"))
                        .or_default() += count;
                }
            }
        }
    }
    assert!(total > 800, "{total}");
    let problems = compare(&missing, include_str!("tenant_inventory.txt"));
    assert!(
        problems.is_empty(),
        "Queries without a tenant condition differ from tenant_inventory.txt:\n{}",
        problems.join("\n")
    );
}

#[test]
fn finds_the_condition_of_each_table() {
    let tables = ["a", "b"].map(String::from).into();
    let missing = |sql: &str| {
        let uses = Statement::read(sql, &tables);
        assert!(!uses.is_empty(), "{sql}");
        uses.iter().filter(|u| u.source == Source::Missing).count()
    };
    for sql in [
        "SELECT x FROM a WHERE tenant_id = $1",
        "SELECT x FROM a WHERE tenant_id = ANY($1) AND (x = 1 OR y = 2)",
        "SELECT x FROM a, b WHERE a.tenant_id = $1 AND b.tenant_id = a.tenant_id",
        "SELECT x FROM a JOIN b USING (tenant_id, id) WHERE tenant_id = $1",
        "SELECT x FROM a q JOIN b ON (b.tenant_id, b.id) = (q.tenant_id, q.id) WHERE q.tenant_id=$2",
        "SELECT x FROM a WHERE (tenant_id, id) IN (SELECT tenant_id, id FROM b WHERE tenant_id = $1)",
        "WITH c AS (SELECT * FROM a WHERE tenant_id = $1) SELECT x FROM c JOIN b ON b.tenant_id = c.tenant_id",
        "SELECT x FROM a WHERE tenant_id = $1 AND EXISTS (SELECT FROM b WHERE b.tenant_id = a.tenant_id)",
        "SELECT x FROM (a JOIN b ON b.tenant_id = a.tenant_id) WHERE a.tenant_id = $1",
        "SELECT x FROM a JOIN ({sql}) AS q ON q.id = a.id WHERE a.tenant_id = $1",
        "UPDATE a SET x = $2 WHERE tenant_id = $1",
        "DELETE FROM a USING b WHERE a.tenant_id = $1 AND b.tenant_id = $1",
        "INSERT INTO a (tenant_id, x) SELECT tenant_id, x FROM b WHERE tenant_id = $1",
    ] {
        assert_eq!(missing(sql), 0, "{sql}");
    }
    for (sql, count) in [
        ("SELECT x FROM a", 1),
        // Naming the column is no condition.
        ("SELECT tenant_id FROM a ORDER BY tenant_id", 1),
        ("UPDATE a SET tenant_id = $1 WHERE id = $2", 1),
        ("SELECT x FROM a WHERE tenant_id = $1 OR id = $2", 1),
        ("SELECT x FROM a WHERE ($1 IS NULL OR tenant_id = $1)", 1),
        ("SELECT x FROM a WHERE NOT (tenant_id = $1)", 1),
        // Nor is a comparison that leaves every row in the result.
        ("SELECT tenant_id = $1 FROM a", 1),
        ("SELECT x FROM a ORDER BY tenant_id = $1", 1),
        ("SELECT x FROM a ORDER BY (tenant_id = $1)", 1),
        ("SELECT count(*) FILTER (WHERE tenant_id = $1) FROM a", 1),
        (
            "SELECT x FROM a WHERE CASE WHEN tenant_id = $1 THEN x ELSE y END",
            1,
        ),
        ("DELETE FROM a RETURNING tenant_id = $1", 1),
        // The other table of a join needs one too.
        (
            "SELECT x FROM a JOIN b ON b.id = a.id WHERE a.tenant_id = $1",
            1,
        ),
        (
            "SELECT x FROM (a JOIN b ON b.id = a.id) WHERE a.tenant_id = $1",
            1,
        ),
        ("SELECT x FROM a JOIN b ON b.tenant_id = a.tenant_id", 2),
        (
            "SELECT x FROM a WHERE tenant_id = $1 UNION ALL SELECT x FROM b",
            1,
        ),
        (
            "SELECT x FROM a WHERE tenant_id = $1 AND id IN (SELECT id FROM b)",
            1,
        ),
        (
            "WITH c AS (SELECT id FROM b) SELECT x FROM a, c WHERE a.tenant_id = $1",
            1,
        ),
        ("INSERT INTO a (x) VALUES ($1)", 1),
        ("DELETE FROM a WHERE id = $1", 1),
    ] {
        assert_eq!(missing(sql), count, "{sql}");
    }
}

#[test]
fn reads_production_literals_and_requires_a_reason() {
    let migrations = [
        "CREATE TABLE IF NOT EXISTS a (tenant_id TEXT NOT NULL, x INT);
         CREATE TABLE c (x INT, CHECK (x > 0)); CREATE TABLE b (x INT);",
        "ALTER TABLE b ADD COLUMN tenant_id TEXT; CREATE INDEX i ON c (x);",
    ];
    let tables = tenant_tables(migrations.into_iter());
    assert_eq!(tables, ["a", "b"].map(String::from).into());
    let source = r#"
        /// SELECT x FROM a
        fn plain() { sqlx::query("SELECT x FROM a"); sqlx::query("SELECT x FROM c"); }
        fn text() { sqlx::query(&format!("SELECT {x} FROM a WHERE tenant_id = $1")); }
        fn helper() { tenant_query("DELETE FROM b", tenant); }
        fn one_arm() { tenant_query("SELECT x FROM a UNION ALL SELECT x FROM b", tenant); }
        const JOINED: &str = concat!("SELECT x FROM a", " WHERE tenant_id = $1");
        impl S { fn method(&self) { format!("UPDATE b SET x = {x}"); } }
        #[cfg(test)] mod tests { fn t() { sqlx::query("SELECT x FROM a"); } }
    "#;
    let found = read_source(source, &tables);
    let uses: Vec<_> = found
        .uses
        .iter()
        .map(|((place, table, write, source), _)| (place.as_str(), table.as_str(), *write, *source))
        .collect();
    assert_eq!(
        uses,
        [
            ("JOINED", "a", false, Source::Text),
            ("helper", "b", true, Source::Helper),
            ("method", "b", true, Source::Missing),
            ("one_arm", "a", false, Source::Missing),
            ("one_arm", "b", false, Source::Helper),
            ("plain", "a", false, Source::Missing),
            ("text", "a", false, Source::Text),
        ]
    );

    let missing = [("f plain a", 1), ("f two b", 2), ("g new a", 1)]
        .map(|(key, count)| (key.to_string(), count))
        .into();
    let reasons =
        "f old a 1: a job over all tenants\nf plain a 1: \nf two b 1: a job over all tenants";
    assert_eq!(
        compare(&missing, reasons),
        [
            "f plain a: say why the query needs no tenant condition",
            "f two b: 1 -> 2 without a condition",
            "g new a: 1 without a condition on tenant_id. Add one, or a reason",
            "f old a: remove the row",
        ]
    );
}
