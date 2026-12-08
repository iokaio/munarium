// SPDX-License-Identifier: Apache-2.0

use super::{EXCLUDED, INVENTORY};
use crate::test_support::rust_sources::{is_cfg_test, production_files};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use syn::{buffer::TokenBuffer, visit::Visit};

/// Collect named settings from literals, including constants passed to a
/// reader and lookups inside macro arguments. A Rust syntax walk excludes
/// test items without skipping production items that follow them.
#[derive(Default)]
struct SettingsNames(BTreeSet<String>);

impl SettingsNames {
    fn tokens(&mut self, mut cursor: syn::buffer::Cursor<'_>) {
        while !cursor.eof() {
            if let Some((group, _, _, next)) = cursor.any_group() {
                self.tokens(group);
                cursor = next;
            } else if let Some((literal, next)) = cursor.literal() {
                if let Ok(text) = syn::parse_str::<syn::LitStr>(&literal.to_string()) {
                    self.visit_lit_str(&text);
                }
                cursor = next;
            } else {
                cursor = cursor.token_tree().unwrap().1;
            }
        }
    }
}

macro_rules! skip_test_items {
    ($($visit:ident($item:ident)),+ $(,)?) => {
        $(fn $visit(&mut self, item: &'ast syn::$item) {
            if !is_cfg_test(&item.attrs) {
                syn::visit::$visit(self, item);
            }
        })+
    };
}

impl<'ast> Visit<'ast> for SettingsNames {
    skip_test_items!(
        visit_item_mod(ItemMod),
        visit_item_fn(ItemFn),
        visit_item_const(ItemConst),
        visit_item_static(ItemStatic),
        visit_item_impl(ItemImpl),
        visit_item_trait(ItemTrait),
        visit_item_macro(ItemMacro),
        visit_impl_item_fn(ImplItemFn),
        visit_impl_item_const(ImplItemConst),
        visit_trait_item_fn(TraitItemFn),
        visit_trait_item_const(TraitItemConst),
        visit_local(Local),
        visit_expr_call(ExprCall),
        visit_expr_macro(ExprMacro),
        visit_stmt_macro(StmtMacro),
    );

    fn visit_lit_str(&mut self, text: &syn::LitStr) {
        let literal = text.value();
        if let Some(name) = literal.strip_prefix("MUNARIUM_") {
            if !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            {
                self.0.insert(name.to_owned());
            }
        }
    }

    fn visit_attribute(&mut self, _: &syn::Attribute) {
        // Attributes and documentation do not read runtime settings.
    }

    fn visit_macro(&mut self, mac: &syn::Macro) {
        if !mac.path.is_ident("env") && !mac.path.is_ident("option_env") {
            self.tokens(TokenBuffer::new2(mac.tokens.clone()).begin());
        }
    }
}

#[test]
fn startup_inventory_covers_config_reader_names() {
    let mut listed = BTreeSet::new();
    for (_, entries) in INVENTORY {
        for (name, _, _) in *entries {
            assert!(listed.insert(*name), "duplicate setting {name}");
        }
    }
    for (name, reason) in EXCLUDED {
        assert!(!reason.is_empty());
        assert!(
            listed.insert(*name),
            "displayed setting {name} also excluded"
        );
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_sources = root.parent().unwrap();
    let mut files = production_files(&root.join("src/main.rs"));
    // Follow every workspace library's module tree, including new libraries,
    // even if a library is only selected by a Server feature.
    for component in fs::read_dir(workspace_sources).unwrap() {
        let lib = component.unwrap().path().join("src/lib.rs");
        if lib.is_file() {
            files.extend(production_files(&lib));
        }
    }

    let mut missing = BTreeMap::<String, BTreeSet<_>>::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        if !text.contains("MUNARIUM_") {
            continue;
        }
        let source = syn::parse_file(&text).unwrap();
        let mut names = SettingsNames::default();
        names.visit_file(&source);
        for name in names.0 {
            if !listed.contains(name.as_str()) {
                missing
                    .entry(name)
                    .or_default()
                    .insert(file.strip_prefix(workspace_sources).unwrap().to_owned());
            }
        }
    }
    assert!(
        missing.is_empty(),
        "unaccounted configuration names: {missing:#?}"
    );
}

#[test]
fn inventory_scan_skips_test_items_and_finds_later_production_readers() {
    let source = syn::parse_file(
        r##"
        #[cfg(test)]
        mod tests {
            fn fixture() {
                let _ = r#"{"unbalanced": "}"}"#;
                std::env::var("MUNARIUM_TEST_MODULE");
            }
        }
        struct Metrics;
        impl Metrics {
            #[cfg(test)]
            fn fixture() { std::env::var("MUNARIUM_TEST_METHOD"); }
            const SETTING: &str = "MUNARIUM_METRICS";
            fn enabled() -> bool {
                matches!(std::env::var("MUNARIUM_LATE_SWITCH"), Ok(_))
            }
        }
        mod nested {
            #[cfg(test)]
            fn fixture() { std::env::var("MUNARIUM_TEST_HELPER"); }
            fn reader() { std::env::var("MUNARIUM_NESTED"); }
        }
    "##,
    )
    .unwrap();
    let mut names = SettingsNames::default();
    names.visit_file(&source);
    assert_eq!(
        names.0,
        ["LATE_SWITCH", "METRICS", "NESTED"]
            .map(String::from)
            .into()
    );
}
