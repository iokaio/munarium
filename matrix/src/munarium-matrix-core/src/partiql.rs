// SPDX-License-Identifier: Apache-2.0
//! Strict, flat PartiQL SELECT subset for DynamoDB.
//!
//! The compiler accepts only a single table, an explicit projection, and
//! comparisons joined by AND. Values are always bound parameters.
//! The adapter independently checks the configured table and partition key
//! before executing the compiled statement.

use crate::{CompiledStatement, Refusal, Result};
use std::collections::BTreeSet;

/// Explicit reviewed opt-in to a budgeted full-table PartiQL scan. This
/// Matrix annotation is removed before sending the statement to DynamoDB.
pub const ALLOW_SCAN_ANNOTATION: &str = "/* matrix:allow-scan */ ";

/// The exact, case-sensitive source names authorized for a statement.
pub struct Scope<'a> {
    pub table: &'a str,
    pub attributes: &'a BTreeSet<String>,
    pub denied: &'a BTreeSet<String>,
    pub parameters: &'a BTreeSet<String>,
    pub partition_key: &'a str,
    pub allow_scan: bool,
}

#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    Parameter(String),
    Comma,
    Compare(String),
}

fn invalid(message: &str) -> Refusal {
    Refusal::not_covered(message)
}

fn tokens(input: &str) -> Result<Vec<Token>> {
    let mut chars = input.chars().peekable();
    let mut out = Vec::new();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_ascii_whitespace() => {}
            ',' => out.push(Token::Comma),
            '=' => out.push(Token::Compare("=".into())),
            '<' | '>' => {
                let mut op = String::from(c);
                if chars.peek() == Some(&'=') {
                    op.push(chars.next().expect("peeked"));
                }
                out.push(Token::Compare(op));
            }
            ':' => {
                let mut name = String::new();
                while chars
                    .peek()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    name.push(chars.next().expect("peeked"));
                }
                if name.is_empty()
                    || !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                {
                    return Err(invalid("invalid PartiQL parameter"));
                }
                out.push(Token::Parameter(name));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let mut name = String::from(c);
                while chars
                    .peek()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    name.push(chars.next().expect("peeked"));
                }
                out.push(Token::Word(name));
            }
            _ => return Err(invalid("unsupported character in PartiQL statement")),
        }
    }
    Ok(out)
}

/// Compile the supported subset to positional PartiQL placeholders.
pub fn compile(statement: &str, scope: &Scope<'_>) -> Result<CompiledStatement> {
    let (declared_scan, statement) = match statement.strip_prefix(ALLOW_SCAN_ANNOTATION) {
        Some(statement) => (true, statement),
        None => (false, statement),
    };
    let tokens = tokens(statement)?;
    let mut position = 0;
    fn keyword(tokens: &[Token], position: &mut usize, expected: &str) -> Result<()> {
        match tokens.get(*position) {
            Some(Token::Word(word)) if word.eq_ignore_ascii_case(expected) => {
                *position += 1;
                Ok(())
            }
            _ => Err(invalid("unexpected PartiQL syntax")),
        }
    }
    fn word(tokens: &[Token], position: &mut usize) -> Result<String> {
        match tokens.get(*position) {
            Some(Token::Word(word)) => {
                *position += 1;
                Ok(word.clone())
            }
            _ => Err(invalid("expected a simple PartiQL identifier")),
        }
    }
    fn attribute(name: &str, scope: &Scope<'_>) -> Result<()> {
        if scope.denied.contains(name) {
            return Err(Refusal::policy_denied(format!(
                "attribute '{name}' is denied"
            )));
        }
        if !scope.attributes.contains(name) {
            return Err(invalid("PartiQL references an undeclared attribute"));
        }
        Ok(())
    }

    keyword(&tokens, &mut position, "SELECT")?;
    let mut projection = Vec::new();
    loop {
        let name = word(&tokens, &mut position)?;
        attribute(&name, scope)?;
        if projection.contains(&name) {
            return Err(invalid("PartiQL projection repeats an attribute"));
        }
        projection.push(name);
        if tokens.get(position) != Some(&Token::Comma) {
            break;
        }
        position += 1;
    }
    keyword(&tokens, &mut position, "FROM")?;
    let table = word(&tokens, &mut position)?;
    if table != scope.table {
        return Err(invalid("PartiQL table is outside the declared scope"));
    }
    let mut order = Vec::new();
    let mut filters = Vec::new();
    let mut key_bounded = false;
    if position < tokens.len() {
        keyword(&tokens, &mut position, "WHERE")?;
        loop {
            let first_parameter = match tokens.get(position) {
                Some(Token::Parameter(parameter)) => {
                    position += 1;
                    Some(parameter.clone())
                }
                _ => None,
            };
            let first_attribute = if first_parameter.is_none() {
                Some(word(&tokens, &mut position)?)
            } else {
                None
            };
            let Some(Token::Compare(operator)) = tokens.get(position) else {
                return Err(invalid("only comparison predicates are supported"));
            };
            let operator = operator.clone();
            position += 1;
            let (name, parameter, operator) = if let Some(parameter) = first_parameter {
                let name = word(&tokens, &mut position)?;
                let operator = match operator.as_str() {
                    "<" => ">",
                    "<=" => ">=",
                    ">" => "<",
                    ">=" => "<=",
                    "=" => "=",
                    _ => return Err(invalid("unsupported PartiQL comparison")),
                };
                (name, parameter, operator.to_string())
            } else {
                let Some(Token::Parameter(parameter)) = tokens.get(position) else {
                    return Err(invalid("PartiQL predicates require bound parameters"));
                };
                position += 1;
                (
                    first_attribute.expect("attribute was parsed"),
                    parameter.clone(),
                    operator,
                )
            };
            attribute(&name, scope)?;
            if !scope.parameters.contains(&parameter) {
                return Err(invalid("PartiQL parameter is not declared"));
            }
            key_bounded |= name == scope.partition_key && operator == "=";
            order.push(parameter);
            filters.push(format!("\"{name}\" {operator} ?"));
            if position == tokens.len() {
                break;
            }
            keyword(&tokens, &mut position, "AND")?;
        }
    }
    if !scope.partition_key.is_empty() && !key_bounded && !(scope.allow_scan && declared_scan) {
        return Err(invalid("PartiQL scan is not declared"));
    }
    let projection = projection
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>();
    let mut sql = format!("SELECT {} FROM \"{table}\"", projection.join(", "));
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters.join(" AND "));
    }
    if declared_scan {
        sql.insert_str(0, ALLOW_SCAN_ANNOTATION);
    }
    let plan = format!("{sql}\n{}", order.join("\n"));
    let plan_hash = crate::canon::hash_hex(plan.as_bytes());
    Ok(CompiledStatement {
        sql,
        parameter_order: order,
        plan_hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_first_comparisons_are_normalized_without_changing_direction() {
        let attributes = BTreeSet::from(["effective_at".to_string()]);
        let denied = BTreeSet::new();
        let parameters = BTreeSet::from(["as_of".to_string()]);
        let scope = Scope {
            table: "events",
            attributes: &attributes,
            denied: &denied,
            parameters: &parameters,
            partition_key: "",
            allow_scan: true,
        };
        for (operator, expected) in [
            (">=", "<="),
            (">", "<"),
            ("=", "="),
            ("<=", ">="),
            ("<", ">"),
        ] {
            let statement =
                format!("SELECT effective_at FROM events WHERE :as_of {operator} effective_at");
            let compiled = compile(&statement, &scope).unwrap();
            assert!(compiled
                .sql
                .contains(&format!("\"effective_at\" {expected} ?")));
            assert_eq!(compiled.parameter_order, ["as_of"]);
        }
    }

    #[test]
    fn accepts_a_bounded_query_and_binds_every_occurrence() {
        let attributes = ["customer".into(), "balance".into()].into_iter().collect();
        let denied = BTreeSet::new();
        let parameters = ["id".into()].into_iter().collect();
        let scope = Scope {
            table: "Accounts",
            attributes: &attributes,
            denied: &denied,
            parameters: &parameters,
            partition_key: "customer",
            allow_scan: false,
        };
        let compiled = compile(
            "SELECT customer, balance FROM Accounts WHERE customer = :id AND customer = :id",
            &scope,
        )
        .unwrap();
        assert_eq!(compiled.sql, "SELECT \"customer\", \"balance\" FROM \"Accounts\" WHERE \"customer\" = ? AND \"customer\" = ?");
        assert_eq!(compiled.parameter_order, ["id", "id"]);
        let annotated = compile(
            &format!("{ALLOW_SCAN_ANNOTATION}SELECT customer, balance FROM Accounts WHERE customer = :id AND customer = :id"),
            &scope,
        )
        .unwrap();
        assert_ne!(compiled.plan_hash, annotated.plan_hash);
        let bounded = compile(
            "SELECT customer, balance FROM Accounts WHERE customer = :id AND balance <= :id",
            &scope,
        )
        .unwrap();
        assert!(bounded.sql.contains("\"balance\" <= ?"));
    }

    #[test]
    fn refuses_undeclared_reads_scans_writes_and_injection() {
        let attributes = ["customer".into(), "balance".into(), "secret".into()]
            .into_iter()
            .collect();
        let denied = ["secret".into()].into_iter().collect();
        let parameters = ["id".into()].into_iter().collect();
        let scope = Scope {
            table: "Accounts",
            attributes: &attributes,
            denied: &denied,
            parameters: &parameters,
            partition_key: "customer",
            allow_scan: false,
        };
        for sql in [
            "SELECT * FROM Accounts WHERE customer = :id",
            "SELECT secret FROM Accounts WHERE customer = :id",
            "SELECT balance FROM Accounts WHERE secret = :id",
            "SELECT balance FROM Accounts WHERE missing = :id",
            "SELECT balance FROM Accounts",
            "SELECT balance FROM Accounts WHERE balance = :id",
            "SELECT balance FROM Accounts WHERE customer >= :id",
            "DELETE FROM Accounts WHERE customer = :id",
            "SELECT balance FROM Accounts WHERE customer = :id; DELETE FROM Accounts",
            "SELECT balance FROM Accounts WHERE customer = :id OR secret = :id",
            "SELECT balance FROM Accounts WHERE customer = :unknown",
            "SELECT balance FROM accounts WHERE customer = :id",
        ] {
            assert!(compile(sql, &scope).is_err(), "{sql}");
        }
        let scan_scope = Scope {
            allow_scan: true,
            ..scope
        };
        assert!(compile("SELECT balance FROM Accounts", &scan_scope).is_err());
        let marked = format!("{ALLOW_SCAN_ANNOTATION}SELECT balance FROM Accounts");
        assert_eq!(
            compile(&marked, &scan_scope).unwrap().sql,
            format!("{ALLOW_SCAN_ANNOTATION}SELECT \"balance\" FROM \"Accounts\"")
        );
        assert!(compile(&marked, &scope).is_err());
        assert!(compile(
            "/* matrix:allow-scan */ SELECT * FROM Accounts",
            &scan_scope
        )
        .is_err());
        for sql in [
            "/* matrix:allow-scan */ SELECT balance FROM Accounts WHERE secret = :id",
            "/* matrix:allow-scan */ SELECT balance FROM Accounts; DELETE FROM Accounts",
            "/* matrix:allow-scan */ SELECT balance FROM Accounts WHERE balance = :id OR customer = :id",
        ] {
            assert!(compile(sql, &scan_scope).is_err(), "{sql}");
        }
    }
}
