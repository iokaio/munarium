// SPDX-License-Identifier: Apache-2.0
//! Review surface for numeric limits. This checks production Rust paths and
//! named fixed bounds. It cannot infer the meaning of an arbitrary expression,
//! an inline literal or a bound hidden inside a macro.
//!
//! The exact-total worker uses PLACE_WAIT, CONNECTION_WAIT, DATABASE_FIRST
//! and SILENCE for internal scheduling and cancellation. Its public limits
//! are the query timeout and the number of concurrent queries.
//! MAX_TOKEN_ALLOWANCE is the signed storage representation bound. Actual
//! token budgets belong to a provider profile, as do retry attempts and
//! deadlines. A provider's Retry-After value is an input to that policy.
//! SOURCE_WINDOW sizes one internal read buffer. It does not cap the size
//! of the retained original or the requested range.
//! Client retry delays depend on the reply and the remaining request time.

use crate::test_support::rust_sources::{is_cfg_test, production_files};
use munarium_limits::Limit;
use std::{collections::BTreeSet, fs, path::Path};
use syn::visit::Visit;

#[derive(Default)]
struct Inventory {
    consumers: BTreeSet<String>,
    literals: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for Inventory {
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
    fn visit_path(&mut self, path: &'ast syn::Path) {
        let mut parts = path.segments.iter().rev();
        if let (Some(id), Some(ty)) = (parts.next(), parts.next()) {
            if ty.ident == "Limit" {
                self.consumers.insert(id.ident.to_string());
            }
        }
        syn::visit::visit_path(self, path);
    }
    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        if !is_cfg_test(&item.attrs) {
            self.inspect_constant(&item.ident, &item.ty, &item.expr);
            syn::visit::visit_impl_item_const(self, item);
        }
    }
    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        if is_cfg_test(&item.attrs) {
            return;
        }
        self.inspect_constant(&item.ident, &item.ty, &item.expr);
        syn::visit::visit_item_const(self, item);
    }
}

impl Inventory {
    fn inspect_constant(&mut self, ident: &syn::Ident, ty: &syn::Type, mut expr: &syn::Expr) {
        let name = ident.to_string();
        if (name.starts_with("MAX_")
            || name.ends_with("_MAX")
            || name.ends_with("_LIMIT")
            || name.ends_with("_CAP"))
            && matches!(ty,syn::Type::Path(t) if ["usize","u64","u32","i64","u16","i32"].iter().any(|n| t.path.is_ident(n)))
        {
            while let syn::Expr::Binary(b) = expr {
                expr = &b.left;
            }
            if matches!(expr, syn::Expr::Lit(_)) {
                self.literals.insert(name);
            }
        }
    }
}

#[test]
fn detects_new_fixed_caps_and_unused_rows() {
    let mut sample = Inventory::default();
    sample.visit_file(&syn::parse_quote! {
        const MAX_NEW_BYTES: usize = 4 * 1024;
        impl Example { const ROW_CAP: u64 = 250; }
        fn check() { Limit::NewBytes.check(42); }
        #[cfg(test)] mod tests { fn unused() { Limit::NotEnforced.check(43); } }
    });
    assert_eq!(
        sample.literals,
        BTreeSet::from(["MAX_NEW_BYTES".into(), "ROW_CAP".into()])
    );
    assert_eq!(sample.consumers, BTreeSet::from(["NewBytes".into()]));

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut usages = BTreeSet::new();
    let mut remaining = BTreeSet::new();
    for name in [
        "server",
        "extract",
        "retrieval-pg",
        "runbooks",
        "core",
        "docintel-az",
    ] {
        let dir = root.join(format!("munarium-{name}/src"));
        let mut files = production_files(&dir.join("lib.rs"));
        if name == "server" {
            files.extend(production_files(&dir.join("main.rs")));
        }
        for file in files {
            let relative = file
                .strip_prefix(&dir)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            if relative.starts_with("settings/") {
                continue;
            }
            let mut audit = Inventory::default();
            audit.visit_file(&syn::parse_file(&fs::read_to_string(&file).unwrap()).unwrap());
            for id in audit.consumers {
                usages.insert(format!("{name}/{relative} {id}"));
            }
            for id in audit.literals {
                remaining.insert(format!("{name}/{relative} {id}"));
            }
        }
    }

    // These are pre-existing protocol, UI, identifier and implementation
    // bounds outside the Server limits contract. Any addition needs review.
    let excluded: BTreeSet<_> = include_str!("limits_exclusions.txt")
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        remaining, excluded,
        "new standalone numeric cap or stale exclusion"
    );

    let mut registered = BTreeSet::new();
    for id in Limit::ALL {
        let d = id.definition();
        assert!(registered.insert(d.name), "duplicate {}", d.name);
        let suffix = format!(" {id:?}");
        assert!(
            usages.iter().any(|v| v.ends_with(&suffix)),
            "{} has no consumer",
            d.name
        );
    }
    for line in include_str!("limits_consumers.txt").lines() {
        let mut parts = line.split_whitespace();
        let file = parts.next().unwrap();
        for id in parts {
            assert!(
                Limit::ALL.iter().any(|v| format!("{v:?}") == id),
                "missing table entry {id}"
            );
            assert!(
                usages.contains(&format!("{file} {id}")),
                "missing use of {id} in {file}"
            );
        }
    }
}

#[test]
fn frozen_limits_ranges_and_database_checks() {
    let mut observed = String::new();
    for &limit in Limit::ALL {
        let d = limit.definition();
        let max = d.maximum.map_or_else(|| "none".into(), |v| v.to_string());
        observed.push_str(&format!(
            "{} {} {} {} {}\n",
            d.name, d.unit, d.minimum, d.default, max
        ));
        assert!(limit.accepts(d.default));
        assert_eq!(
            d.class.may_adopt_default(),
            d.class == munarium_limits::Class::Acceptance
        );
        if d.minimum > 0 {
            assert!(limit.check(d.minimum - 1).is_err());
        }
        assert!(limit.check(d.minimum).is_ok());
        if let Some(max) = d.maximum {
            assert!(limit.check(max - 1).is_ok());
            assert!(limit.check(max).is_ok());
            let error = limit.check(max + 1).unwrap_err();
            for value in [d.name.to_owned(), max.to_string(), (max + 1).to_string()] {
                assert!(error.contains(&value), "{error}");
            }
        }
    }
    assert_eq!(
        observed,
        include_str!("limits_snapshot.txt").replace("\r\n", "\n")
    );
    let old = include_str!("../../munarium-store-pg/migrations/0090_extraction_cache.sql");
    let sql = include_str!("../../munarium-store-pg/migrations/0125_document_defaults.sql");
    for (column, id) in [
        ("text_bytes", Limit::CacheText),
        ("coordinates", Limit::CacheCoordinates),
    ] {
        assert!(old.contains(&format!(
            "octet_length({column}) <= {}",
            id.cache_bound(false)
        )));
        assert_eq!(id.max(), id.cache_bound(true));
        assert!(sql.contains(&format!("octet_length({column}) <= {}", id.max())));
    }
}

#[test]
fn longer_questions_and_collections_report_the_compiled_bound() {
    for (id, max) in [
        (Limit::QuestionBytes, 32_000),
        (Limit::QueryCollections, 64),
        (Limit::McpCollections, 64),
    ] {
        assert!(id.check(max).is_ok());
        let err = id.check(max + 1).unwrap_err();
        assert!(err.contains(id.definition().name));
        assert!(err.contains(&max.to_string()));
        assert!(err.contains("fixed in Server"));
    }
}
