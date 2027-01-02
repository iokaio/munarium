// SPDX-License-Identifier: Apache-2.0
//! Count direct SQLx query sites, not SQL statements or executions. One
//! builder counts once, even if it produces many statements. This syntax
//! check cannot resolve aliases, expand macros, follow function pointers,
//! see SQL sent straight to an executor, or detect a replacement that
//! leaves the file total unchanged. Only modules reachable from main.rs
//! or lib.rs are in scope. This does not check tenant predicates.

use super::rust_sources::{is_cfg_test, production_files};
use std::{collections::BTreeMap, fs, path::Path};
use syn::visit::Visit;

struct Queries(usize);

impl<'ast> Visit<'ast> for Queries {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_cfg_test(&item.attrs) {
            syn::visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !is_cfg_test(&item.attrs) {
            syn::visit::visit_item_fn(self, item);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if !is_cfg_test(&item.attrs) {
            syn::visit::visit_item_impl(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !is_cfg_test(&item.attrs) {
            syn::visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let mut parts = path.segments.iter().map(|s| &s.ident);
        if let (Some(root), Some(name), tail) = (parts.next(), parts.next(), parts.next()) {
            if root == "sqlx"
                && match tail {
                    None => name == "raw_sql" || name.to_string().starts_with("query"),
                    Some(method) => {
                        name == "QueryBuilder" && (method == "new" || method == "with_arguments")
                    }
                }
            {
                self.0 += 1;
            }
        }
        syn::visit::visit_path(self, path);
    }
}

/// A statement that never gets a name fails behind a transaction pooler,
/// see `munarium_store_pg::session::named`.
#[test]
fn no_statement_is_always_without_a_name() {
    struct Nameless(usize);
    impl<'ast> Visit<'ast> for Nameless {
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            let never = |arg: &syn::Expr| matches!(arg, syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Bool(b), .. }) if !b.value);
            self.0 += usize::from(call.method == "persistent" && call.args.iter().all(never));
            syn::visit::visit_expr_method_call(self, call);
        }
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for name in [
        "munarium-server",
        "munarium-store-pg",
        "munarium-retrieval-pg",
    ] {
        for file in production_files(&source.join(name).join("src/lib.rs")) {
            let mut found = Nameless(0);
            found.visit_file(&syn::parse_file(&fs::read_to_string(&file).unwrap()).unwrap());
            assert_eq!(found.0, 0, "{}", file.display());
        }
    }
}

fn count_queries(source: &str) -> usize {
    let mut queries = Queries(0);
    queries.visit_file(&syn::parse_file(source).unwrap());
    queries.0
}

fn compare(actual: &BTreeMap<String, usize>, baseline: &str) -> Vec<String> {
    let mut counts = BTreeMap::new();
    let mut previous = "";
    for line in baseline.lines() {
        let (file, count) = line.split_once(' ').unwrap();
        let count = count.parse::<usize>().unwrap();
        assert!(
            count > 0 && file > previous,
            "invalid or unsorted row: {line}"
        );
        counts.insert(file, (count, 0));
        previous = file;
    }
    for (file, count) in actual {
        counts.entry(file).or_default().1 = *count;
    }
    counts
        .into_iter()
        .filter_map(|(file, (old, new))| {
            let action = if new == old {
                return None;
            } else if new > old {
                "move new SQL to the store"
            } else if new == 0 {
                "remove the row"
            } else {
                "lower the count"
            };
            Some(format!("{file}: {old} -> {new}, {action}"))
        })
        .collect()
}

#[test]
fn production_sql_stays_within_inventory() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut actual = BTreeMap::new();
    for root in ["main.rs", "lib.rs"].map(|name| dir.join(name)) {
        if root.is_file() {
            for file in production_files(&root) {
                let name = file
                    .strip_prefix(&dir)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/");
                let count = count_queries(&fs::read_to_string(file).unwrap());
                if count > 0 {
                    actual.insert(name, count);
                }
            }
        }
    }
    let changes = compare(&actual, include_str!("sql_inventory.txt"));
    assert!(
        changes.is_empty(),
        "Production SQL differs from sql_inventory.txt:\n{}",
        changes.join("\n")
    );
}

#[test]
fn reports_growth_and_stale_rows_per_file() {
    let mut actual = BTreeMap::new();
    for (name, source) in [
        (
            "existing.rs",
            r#"fn f() { sqlx::query("a"); sqlx::query_scalar::<_, i64>("b"); }"#,
        ),
        ("new.rs", r#"fn f() { sqlx::query_as::<_, Row>("c"); }"#),
        ("shrunk.rs", r#"fn f() { sqlx::raw_sql("d"); }"#),
    ] {
        actual.insert(name.to_owned(), count_queries(source));
    }
    let changes = compare(&actual, "existing.rs 1\nremoved.rs 1\nshrunk.rs 2");
    assert_eq!(
        changes,
        [
            "existing.rs: 1 -> 2, move new SQL to the store",
            "new.rs: 0 -> 1, move new SQL to the store",
            "removed.rs: 1 -> 0, remove the row",
            "shrunk.rs: 2 -> 1, lower the count",
        ]
    );
}

#[test]
fn counts_production_syntax_only() {
    let source = r#"
        // sqlx::query("comment")
        fn real() {
            let example = "sqlx::query_as()";
            sqlx::QueryBuilder::<Postgres>::new("select ");
            sqlx::query!("select 1");
        }
        #[cfg(test)] mod tests { fn nested() { sqlx::query("test"); } }
        #[tokio::test] async fn standalone() { sqlx::query("test"); }
        #[cfg(all(test, feature = "demo"))] impl Demo {
            fn test_only() { sqlx::query("test"); }
        }
    "#;
    assert_eq!(count_queries(source), 2);
}
