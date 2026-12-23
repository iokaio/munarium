// SPDX-License-Identifier: Apache-2.0
//! Strict compiler for the supported Cosmos NoSQL query subset.

use super::{refuse, CompileScope, CompiledStatement, Result};
use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, SelectItem,
    SetExpr, Statement, TableFactor, UnaryOperator, Value,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;

/// Compile a single-container query against the declared source properties.
pub fn compile(sql: &str, scope: &CompileScope) -> Result<CompiledStatement> {
    compile_for_source(sql, scope, None, None)
}

fn compile_for_source(
    sql: &str,
    scope: &CompileScope,
    source: Option<&str>,
    source_columns: Option<&[String]>,
) -> Result<CompiledStatement> {
    if scope.tables.len() != 1 {
        return Err(refuse(
            "Cosmos contracts must declare exactly one container",
        ));
    }
    let (sql, order) = parameters(sql, &scope.parameters)?;
    let statements = Parser::parse_sql(&GenericDialect {}, &sql)
        .map_err(|e| refuse(format!("Cosmos statement did not parse: {e}")))?;
    let [Statement::Query(query)] = statements.as_slice() else {
        return Err(refuse("Cosmos contracts require exactly one SELECT"));
    };
    if query.with.is_some()
        || query.limit.is_some()
        || !query.limit_by.is_empty()
        || query.offset.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
    {
        return Err(refuse("unsupported Cosmos query clause"));
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(refuse("Cosmos contracts require SELECT"));
    };
    if select.distinct.is_some()
        || select.top.is_some()
        || select.into.is_some()
        || select.from.len() != 1
        || !select.lateral_views.is_empty()
        || select.prewhere.is_some()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || select.having.is_some()
        || !select.named_window.is_empty()
        || select.qualify.is_some()
        || select.value_table_mode.is_some()
        || select.connect_by.is_some()
    {
        return Err(refuse("unsupported Cosmos SELECT clause"));
    }
    let from = &select.from[0];
    if !from.joins.is_empty() {
        return Err(refuse("Cosmos JOIN is not supported"));
    }
    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        version,
        with_ordinality,
        partitions,
    } = &from.relation
    else {
        return Err(refuse("Cosmos requires one container"));
    };
    if name.0.len() != 1
        || name.0[0].quote_style.is_some()
        || args.is_some()
        || !with_hints.is_empty()
        || version.is_some()
        || *with_ordinality
        || !partitions.is_empty()
    {
        return Err(refuse("unsupported Cosmos container reference"));
    }
    let table = &name.0[0].value;
    if source.is_some_and(|expected| table != expected) {
        return Err(refuse(
            "Cosmos statement is outside the configured container",
        ));
    }
    if !scope.tables.contains(table) {
        return Err(refuse("Cosmos container was not declared"));
    }
    let binding = match alias {
        Some(alias) if alias.name.quote_style.is_none() && alias.columns.is_empty() => {
            &alias.name.value
        }
        Some(_) => return Err(refuse("unsupported Cosmos container alias")),
        None => table,
    };
    for item in &select.projection {
        match item {
            SelectItem::UnnamedExpr(e) => expression(e, binding, scope, source_columns)?,
            SelectItem::ExprWithAlias { expr, alias } if alias.quote_style.is_none() => {
                expression(expr, binding, scope, source_columns)?
            }
            _ => return Err(refuse("Cosmos projections must name declared properties")),
        }
    }
    if let Some(e) = &select.selection {
        expression(e, binding, scope, source_columns)?;
        if has_aggregate(e) {
            return Err(refuse("Cosmos WHERE cannot contain aggregates"));
        }
    }
    match &select.group_by {
        GroupByExpr::Expressions(exprs, modifiers) if modifiers.is_empty() => {
            for e in exprs {
                expression(e, binding, scope, source_columns)?;
            }
        }
        _ => return Err(refuse("unsupported Cosmos GROUP BY")),
    }
    if let Some(order_by) = &query.order_by {
        if order_by.interpolate.is_some() {
            return Err(refuse("unsupported Cosmos ORDER BY modifier"));
        }
        for item in &order_by.exprs {
            if item.nulls_first.is_some() || item.with_fill.is_some() {
                return Err(refuse("unsupported Cosmos ORDER BY modifier"));
            }
            expression(&item.expr, binding, scope, source_columns)?;
        }
    }
    let grouped =
        matches!(&select.group_by, GroupByExpr::Expressions(exprs, _) if !exprs.is_empty());
    let aggregate = select.projection.iter().any(|item| match item {
        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
            has_aggregate(expr)
        }
        _ => false,
    }) || query
        .order_by
        .as_ref()
        .is_some_and(|order| order.exprs.iter().any(|item| has_aggregate(&item.expr)));
    if (grouped || aggregate)
        && !scope.columns.iter().any(|key| {
            select
                .selection
                .as_ref()
                .is_some_and(|expr| pins_key(expr, binding, key))
        })
    {
        return Err(refuse("cross-partition aggregation is not supported"));
    }
    let canonical = statements[0].to_string();
    // Only the compiler introduces positional placeholders; the lexer below
    // rejects caller-supplied '$' and '@' outside string literals.
    let text = cosmos_parameters(&sql, &order);
    Ok(CompiledStatement {
        sql: text,
        parameter_order: order,
        plan_hash: crate::canon::hash_hex(canonical.as_bytes()),
    })
}

/// Recheck a compiled statement against the adapter's configured container
/// and projection before sending it to the Cosmos gateway. Values are not
/// passed here, and the `@` placeholders are only names. Returns whether the
/// query groups or aggregates rows, which requires gateway completeness handling.
pub fn validate_bound(
    sql: &str,
    container: &str,
    columns: &[String],
    parameter_names: &[String],
) -> Result<bool> {
    validate_bound_inner(sql, container, columns, parameter_names, None, false)
}

/// Revalidate a bound query and require every declared partition-key component
/// to be pinned by a conjunctive equality when the query aggregates. Ordered
/// queries also require a pinned key or an already scoped partition request.
pub fn validate_bound_partition(
    sql: &str,
    container: &str,
    columns: &[String],
    parameter_names: &[String],
    partition_columns: &[String],
    single_partition: bool,
) -> Result<bool> {
    validate_bound_inner(
        sql,
        container,
        columns,
        parameter_names,
        Some(partition_columns),
        single_partition,
    )
}

fn validate_bound_inner(
    sql: &str,
    container: &str,
    columns: &[String],
    parameter_names: &[String],
    partition_columns: Option<&[String]>,
    single_partition: bool,
) -> Result<bool> {
    let mut input = String::new();
    let mut chars = sql.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            input.push(c);
            if quoted && chars.peek() == Some(&'\'') {
                input.push(chars.next().unwrap());
            } else {
                quoted = !quoted;
            }
        } else if !quoted && c == '@' {
            input.push(':');
        } else if !quoted && c == ':' {
            return Err(refuse("unexpected Cosmos parameter syntax"));
        } else {
            input.push(c);
        }
    }
    let scope = CompileScope::new_case_sensitive(&[container.to_owned()], columns, parameter_names);
    let checked = compile_for_source(&input, &scope, Some(container), Some(columns))?;
    if checked.sql != sql {
        return Err(refuse("Cosmos bound statement did not round trip"));
    }
    let (rewritten, _) = parameters(&input, parameter_names)?;
    let statements = Parser::parse_sql(&GenericDialect {}, &rewritten)
        .map_err(|e| refuse(format!("Cosmos statement did not parse: {e}")))?;
    let [Statement::Query(query)] = statements.as_slice() else {
        return Err(refuse("Cosmos contracts require exactly one SELECT"));
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(refuse("Cosmos contracts require SELECT"));
    };
    let grouped =
        matches!(&select.group_by, GroupByExpr::Expressions(exprs, _) if !exprs.is_empty());
    let aggregate = select.projection.iter().any(|item| match item {
        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
            has_aggregate(expr)
        }
        _ => false,
    }) || query
        .order_by
        .as_ref()
        .is_some_and(|order| order.exprs.iter().any(|item| has_aggregate(&item.expr)));
    if let Some(keys) = partition_columns {
        let from = &select.from[0];
        let TableFactor::Table { name, alias, .. } = &from.relation else {
            unreachable!()
        };
        let binding = alias
            .as_ref()
            .map_or(&name.0[0].value, |alias| &alias.name.value);
        let pinned = !keys.is_empty()
            && keys.iter().all(|key| {
                select
                    .selection
                    .as_ref()
                    .is_some_and(|expr| pins_key(expr, binding, key))
            });
        if (grouped || aggregate) && !pinned {
            return Err(refuse("cross-partition aggregation is not supported"));
        }
        if query.order_by.is_some() && !single_partition && !pinned {
            return Err(refuse(
                "Cosmos cross-partition ORDER BY is not supported by the gateway",
            ));
        }
    }
    Ok(grouped || aggregate)
}

fn has_aggregate(expr: &Expr) -> bool {
    match expr {
        Expr::Function(_) => true,
        Expr::BinaryOp { left, right, .. } => has_aggregate(left) || has_aggregate(right),
        Expr::Nested(expr) | Expr::UnaryOp { expr, .. } => has_aggregate(expr),
        _ => false,
    }
}

fn pins_key(expr: &Expr, binding: &str, key: &str) -> bool {
    match expr {
        Expr::Nested(expr) => pins_key(expr, binding, key),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => pins_key(left, binding, key) || pins_key(right, binding, key),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } => {
            let property = |expr: &Expr| matches!(expr, Expr::CompoundIdentifier(parts) if parts.len() == 2 && parts[0].value == binding && parts[1].value == key);
            let value = |expr: &Expr| {
                matches!(
                    expr,
                    Expr::Value(
                        Value::Placeholder(_)
                            | Value::Number(_, _)
                            | Value::SingleQuotedString(_)
                            | Value::Boolean(_)
                            | Value::Null
                    )
                )
            };
            (property(left) && value(right)) || (property(right) && value(left))
        }
        _ => false,
    }
}

fn cosmos_parameters(sql: &str, order: &[String]) -> String {
    let mut out = String::new();
    let mut chars = sql.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            out.push(c);
            if quoted && chars.peek() == Some(&'\'') {
                out.push(chars.next().unwrap());
            } else {
                quoted = !quoted;
            }
        } else if c == '$' && !quoted {
            let mut digits = String::new();
            while chars.peek().is_some_and(char::is_ascii_digit) {
                digits.push(chars.next().unwrap());
            }
            let index: usize = digits.parse().expect("compiler generated placeholder");
            out.push('@');
            out.push_str(&order[index - 1]);
        } else {
            out.push(c);
        }
    }
    out
}

fn expression(
    expr: &Expr,
    binding: &str,
    scope: &CompileScope,
    source_columns: Option<&[String]>,
) -> Result<()> {
    match expr {
        Expr::CompoundIdentifier(parts)
            if parts.len() == 2
                && parts.iter().all(|p| p.quote_style.is_none())
                && parts[0].value == binding =>
        {
            if source_columns.is_some_and(|columns| !columns.contains(&parts[1].value)) {
                return Err(refuse(
                    "Cosmos property is outside the configured projection",
                ));
            }
            let property = &parts[1].value;
            if scope.denied_columns.contains(&property.to_lowercase()) {
                return Err(crate::Refusal::policy_denied(format!(
                    "Cosmos property '{property}' is denied by policy"
                )));
            }
            if !scope.columns.contains(property) {
                return Err(refuse(format!(
                    "Cosmos property '{property}' was not declared"
                )));
            }
            Ok(())
        }
        Expr::Value(Value::Placeholder(_))
        | Expr::Value(Value::Number(_, _))
        | Expr::Value(Value::SingleQuotedString(_))
        | Expr::Value(Value::Boolean(_))
        | Expr::Value(Value::Null) => Ok(()),
        Expr::BinaryOp {
            left,
            op:
                BinaryOperator::Plus
                | BinaryOperator::Minus
                | BinaryOperator::Multiply
                | BinaryOperator::Divide
                | BinaryOperator::Modulo
                | BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::And
                | BinaryOperator::Or,
            right,
        } => {
            expression(left, binding, scope, source_columns)?;
            expression(right, binding, scope, source_columns)
        }
        Expr::Nested(e)
        | Expr::UnaryOp {
            op: UnaryOperator::Not | UnaryOperator::Plus | UnaryOperator::Minus,
            expr: e,
        } => expression(e, binding, scope, source_columns),
        Expr::Function(f)
            if f.name.0.len() == 1
                && f.name.0[0].quote_style.is_none()
                && ["sum", "count", "min", "max", "avg"]
                    .contains(&f.name.0[0].value.to_lowercase().as_str())
                && matches!(f.parameters, FunctionArguments::None)
                && f.filter.is_none()
                && f.null_treatment.is_none()
                && f.over.is_none()
                && f.within_group.is_empty() =>
        {
            let FunctionArguments::List(args) = &f.args else {
                return Err(refuse("unsupported Cosmos aggregate arguments"));
            };
            if args.duplicate_treatment.is_some()
                || !args.clauses.is_empty()
                || args.args.len() != 1
            {
                return Err(refuse("unsupported Cosmos aggregate arguments"));
            }
            match &args.args[0] {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => {
                    expression(e, binding, scope, source_columns)
                }
                _ => Err(refuse("unsupported Cosmos aggregate argument")),
            }
        }
        _ => Err(refuse("unsupported Cosmos expression")),
    }
}

fn parameters(sql: &str, declared: &[String]) -> Result<(String, Vec<String>)> {
    let mut out = String::new();
    let mut order = Vec::new();
    let mut chars = sql.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            return Err(refuse(
                "backslash escapes are not permitted in Cosmos statements",
            ));
        }
        if c == '\'' {
            out.push(c);
            if quoted && chars.peek() == Some(&'\'') {
                out.push(chars.next().unwrap());
            } else {
                quoted = !quoted;
            }
        } else if !quoted && matches!(c, '$' | '@' | '"' | '`' | '[' | ']') {
            return Err(refuse("unsupported Cosmos placeholder or identifier"));
        } else if !quoted
            && ((c == '-' && chars.peek() == Some(&'-'))
                || (c == '/' && chars.peek() == Some(&'*')))
        {
            return Err(refuse("comments are not permitted in Cosmos statements"));
        } else if !quoted && c == ':' {
            let mut name = String::new();
            while chars
                .peek()
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                name.push(chars.next().unwrap());
            }
            if name.is_empty() || !declared.contains(&name) {
                return Err(refuse("undeclared Cosmos parameter"));
            }
            let index = match order.iter().position(|n| n == &name) {
                Some(i) => i,
                None => {
                    order.push(name);
                    order.len() - 1
                }
            };
            out.push_str(&format!("${}", index + 1));
        } else {
            out.push(c);
        }
    }
    if quoted {
        return Err(refuse("unterminated Cosmos string"));
    }
    Ok((out, order))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> CompileScope {
        CompileScope::new(
            &["orders".into()],
            &["region".into(), "amount".into(), "created".into()],
            &["as_of".into()],
        )
        .deny(&["secret".into()])
    }

    #[test]
    fn accepts_a_parameterized_grouped_query() {
        let sql = "SELECT c.region, SUM(c.amount) AS total FROM orders c WHERE c.region = 'west' AND c.created <= :as_of GROUP BY c.region ORDER BY c.region";
        let compiled = compile(sql, &scope()).unwrap();
        assert!(compiled.sql.contains("@as_of"));
        assert_eq!(compiled.parameter_order, ["as_of"]);
    }

    #[test]
    fn refuses_undeclared_denied_and_unsupported_constructs() {
        for sql in [
            "SELECT * FROM orders c",
            "SELECT VALUE * FROM orders c",
            "SELECT c.secret FROM orders c",
            "SELECT c.region FROM orders c WHERE c.secret = 1",
            "SELECT c.region FROM orders c ORDER BY c.secret",
            "SELECT c.region FROM orders c WHERE c.region = 'west' GROUP BY c.secret",
            "SELECT SUM(c.secret) FROM orders c WHERE c.region = 'west'",
            "SELECT c.extra FROM orders c",
            "SELECT c.region FROM other c",
            "SELECT udf.foo(c.region) FROM orders c",
            "SELECT GETCURRENTDATETIME() FROM orders c",
            "DELETE FROM orders",
            "INSERT INTO orders (region) VALUES ('west')",
            "UPDATE orders SET region = 'west'",
            "SELECT c.region FROM orders c WHERE c.created = :unknown",
            "SELECT c.region FROM orders c WHERE c.created = $1",
            "SELECT c.region FROM orders c WHERE c.region = 'x\\' OR c.secret = 1",
            "SELECT c.region FROM orders c WHERE c.region = :as_of -- AND c.secret = 1",
            "SELECT c.region FROM orders c WHERE c.region = :as_of /* hidden */",
            "SELECT c.region FROM orders c JOIN other d ON c.region = d.region",
            "SELECT c.region FROM orders c; DELETE FROM orders",
        ] {
            assert!(compile(sql, &scope()).is_err(), "{sql}");
        }
    }

    #[test]
    fn aggregate_in_where_is_refused_before_execution() {
        let error = compile(
            "SELECT c.region FROM orders c WHERE SUM(c.amount) > 1",
            &scope(),
        )
        .unwrap_err();
        assert_eq!(error.code, "not_covered");
        assert!(error.message.contains("WHERE cannot contain aggregates"));
    }

    #[test]
    fn policy_denials_apply_to_every_aggregate_clause() {
        for sql in [
            "SELECT c.region FROM orders c WHERE c.secret = 1",
            "SELECT c.region FROM orders c ORDER BY c.secret",
            "SELECT c.region FROM orders c WHERE c.region = 'west' GROUP BY c.secret",
            "SELECT SUM(c.secret) FROM orders c WHERE c.region = 'west'",
        ] {
            assert_eq!(
                compile(sql, &scope()).unwrap_err().code,
                "policy_denied",
                "{sql}"
            );
        }
    }

    #[test]
    fn placeholders_inside_strings_stay_literal() {
        let compiled = compile(
            "SELECT c.region FROM orders c WHERE c.region = '$1:as_of' AND c.created <= :as_of",
            &scope(),
        )
        .unwrap();
        assert!(compiled.sql.contains("'$1:as_of'"));
        assert!(compiled.sql.contains("@as_of"));
    }

    #[test]
    fn refuses_contracts_with_multiple_declared_containers() {
        let mut scope = scope();
        scope.tables.insert("other".into());
        assert!(compile("SELECT c.region FROM orders c", &scope).is_err());
    }

    #[test]
    fn bound_query_must_match_the_configured_container_and_projection() {
        let columns = vec!["region".into(), "created".into()];
        let names = vec!["as_of".into()];
        let good = "SELECT c.region FROM orders c WHERE c.created <= @as_of";
        validate_bound(good, "orders", &columns, &names).unwrap();
        assert!(validate_bound(good, "Orders", &columns, &names).is_err());
        assert!(validate_bound(good, "orders", &["region".into()], &names).is_err());
        assert!(
            validate_bound("SELECT c.Region FROM orders c", "orders", &columns, &names).is_err()
        );
        assert!(validate_bound(good, "orders", &columns, &[]).is_err());
        assert!(validate_bound("DELETE FROM orders", "orders", &columns, &names).is_err());
        validate_bound(
            "SELECT c.region FROM orders c WHERE c.region = '@as_of'",
            "orders",
            &columns,
            &names,
        )
        .unwrap();
    }

    #[test]
    fn aggregation_requires_every_partition_component_in_a_conjunction() {
        let columns = ["region".into(), "amount".into(), "tenant".into()];
        let names = ["tenant".into()];
        let keys = ["tenant".into(), "region".into()];
        let check =
            |sql: &str| validate_bound_partition(sql, "orders", &columns, &names, &keys, false);
        let prefix = "SELECT SUM(c.amount) AS total FROM orders c WHERE ";
        assert!(check(&format!("{prefix}c.tenant = @tenant AND c.region = 'west'")).unwrap());
        assert!(check(&format!("{prefix}(@tenant = c.tenant) AND NULL = c.region")).unwrap());
        assert!(check(&format!("{prefix}c.tenant = @tenant")).is_err());
        assert!(check(&format!("{prefix}c.tenant = @tenant OR c.region = 'west'")).is_err());
        assert!(check(&format!(
            "{prefix}c.tenant = @tenant AND (c.region = 'west' OR c.region = 'east')"
        ))
        .is_err());
        assert!(check(&format!(
            "{prefix}c.tenant = @tenant AND c.region = c.tenant"
        ))
        .is_err());
        assert!(check("SELECT c.region FROM orders c WHERE c.region = 'west'").is_ok());
        let err = check(&format!("{prefix}c.tenant = @tenant")).unwrap_err();
        assert_eq!(err.code, "not_covered");
        assert!(err
            .message
            .contains("cross-partition aggregation is not supported"));
        let unbounded =
            compile("SELECT SUM(c.amount) AS total FROM orders c", &scope()).unwrap_err();
        assert_eq!(unbounded.code, "not_covered");
        assert!(unbounded
            .message
            .contains("cross-partition aggregation is not supported"));
        assert!(compile("SELECT SUM(c.amount) AS total FROM orders c WHERE c.region = 'west' OR c.created = :as_of", &scope()).is_err());
    }

    #[test]
    fn ordered_queries_need_one_logical_partition() {
        let columns = ["region".into(), "tenant".into()];
        let keys = ["tenant".into()];
        let sql = "SELECT c.region FROM orders c ORDER BY c.region";
        let err = validate_bound_partition(sql, "orders", &columns, &[], &keys, false).unwrap_err();
        assert_eq!(err.code, "not_covered");
        assert!(err.message.contains("cross-partition ORDER BY"));
        assert!(!validate_bound_partition(sql, "orders", &columns, &[], &keys, true).unwrap());
        let pinned = "SELECT c.region FROM orders c WHERE c.tenant = 'acme' ORDER BY c.region";
        assert!(!validate_bound_partition(pinned, "orders", &columns, &[], &keys, false).unwrap());
    }

    #[test]
    fn every_aggregate_requires_the_actual_partition_key() {
        let columns = ["region".into(), "amount".into(), "tenant".into()];
        let names = ["tenant".into()];
        let keys = ["tenant".into()];
        for function in ["SUM", "COUNT", "MIN", "MAX", "AVG"] {
            let pinned = format!(
                "SELECT {function}(c.amount) AS total FROM orders c WHERE c.tenant = @tenant"
            );
            assert!(
                validate_bound_partition(&pinned, "orders", &columns, &names, &keys, false)
                    .unwrap()
            );
            let wrong_key = format!(
                "SELECT {function}(c.amount) AS total FROM orders c WHERE c.region = 'west'"
            );
            let err =
                validate_bound_partition(&wrong_key, "orders", &columns, &names, &keys, false)
                    .unwrap_err();
            assert_eq!(err.code, "not_covered", "{function}");
            assert!(err
                .message
                .contains("cross-partition aggregation is not supported"));
        }
    }

    #[test]
    fn cosmos_source_names_are_case_sensitive_but_denials_are_conservative() {
        let scope = CompileScope::new_case_sensitive(
            &["Orders".into()],
            &["orderDate".into(), "secret".into(), "Secret".into()],
            &[],
        )
        .deny(&["secret".into()]);
        assert!(compile("SELECT c.orderDate FROM Orders c", &scope).is_ok());
        assert!(compile("SELECT c.orderdate FROM Orders c", &scope).is_err());
        assert_eq!(
            compile("SELECT c.Secret FROM Orders c", &scope)
                .unwrap_err()
                .code,
            "policy_denied"
        );
    }
}
