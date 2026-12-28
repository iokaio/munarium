// SPDX-License-Identifier: Apache-2.0

use crate::settings::{Spec, CONSOLE_EXCLUSIONS, GROUPS};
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

fn inventory_names(
    groups: &[(&str, &[Spec], bool)],
    exclusions: &[(Spec, &str)],
) -> Result<BTreeSet<&'static str>, String> {
    let mut visible = BTreeSet::new();
    let mut hidden = BTreeSet::new();
    for (_, entries, is_visible) in groups {
        for spec in *entries {
            if visible.contains(spec.key) || hidden.contains(spec.key) {
                return Err(format!("duplicate setting {}", spec.name));
            }
            if *is_visible {
                visible.insert(spec.key);
            } else {
                hidden.insert(spec.key);
            }
        }
    }
    let mut excluded = BTreeSet::new();
    for (spec, reason) in exclusions {
        if reason.trim().is_empty() {
            return Err(format!("missing exclusion reason for {}", spec.name));
        }
        if !excluded.insert(spec.key) {
            return Err(format!("duplicate exclusion {}", spec.name));
        }
        if visible.contains(spec.key) {
            return Err(format!("displayed setting {} also excluded", spec.name));
        }
        if !hidden.contains(spec.key) {
            return Err(format!("missing excluded setting {}", spec.name));
        }
    }
    if hidden != excluded {
        let unexplained: Vec<_> = hidden.difference(&excluded).copied().collect();
        return Err(format!(
            "hidden settings without console exclusion: {unexplained:?}"
        ));
    }
    Ok(visible.union(&hidden).copied().collect())
}

#[test]
fn inventory_refuses_an_excluded_setting_in_a_visible_group() {
    let (spec, reason) = CONSOLE_EXCLUSIONS[0];
    assert!(
        inventory_names(&[("Visible", &[spec], true)], &[(spec, reason)]).is_err(),
        "inventory accepted a visible setting with an exclusion"
    );
}

#[test]
fn inventory_refuses_a_hidden_setting_without_an_explanation() {
    let (spec, _) = CONSOLE_EXCLUSIONS[0];
    assert!(
        inventory_names(&[("Hidden", &[spec], false)], &[]).is_err(),
        "inventory accepted a hidden setting without an exclusion"
    );
}

#[test]
fn inventory_refuses_duplicate_or_blank_exclusions() {
    let (spec, reason) = CONSOLE_EXCLUSIONS[0];
    assert!(
        inventory_names(&[("Hidden", &[spec], false)], &[(spec, "   ")]).is_err(),
        "inventory accepted a blank exclusion reason"
    );
    assert!(
        inventory_names(
            &[("Hidden", &[spec], false)],
            &[(spec, reason), (spec, reason)],
        )
        .is_err(),
        "inventory accepted a duplicate exclusion"
    );
}

#[test]
fn startup_inventory_covers_config_reader_names() {
    let listed = inventory_names(GROUPS, CONSOLE_EXCLUSIONS).unwrap();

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

#[test]
fn typed_settings_registry_owns_inventory_and_core_config_reads() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let main_src = fs::read_to_string(root.join("src/main.rs")).unwrap();
    let main_ast = syn::parse_file(&main_src).unwrap();
    let has_settings_mod = main_ast.items.iter().any(|item| {
        matches!(
            item,
            syn::Item::Mod(m) if !is_cfg_test(&m.attrs) && m.ident == "settings"
        )
    });
    assert!(
        has_settings_mod
            && (root.join("src/settings.rs").is_file()
                || root.join("src/settings/mod.rs").is_file()),
        "munarium-server must declare a Server-local `settings` registry module"
    );

    let startup_src = fs::read_to_string(root.join("src/dashboard/settings/startup.rs")).unwrap();
    let startup_ast = syn::parse_file(&startup_src).unwrap();
    let startup_owns_inventory = startup_ast.items.iter().any(|item| {
        matches!(
            item,
            syn::Item::Const(c) if !is_cfg_test(&c.attrs) && c.ident == "INVENTORY"
        )
    });
    assert!(
        !startup_owns_inventory,
        "dashboard/settings/startup.rs must read metadata from the typed settings registry instead of defining its own INVENTORY"
    );

    let config_src = fs::read_to_string(root.join("src/config.rs")).unwrap();
    let config_ast = syn::parse_file(&config_src).unwrap();
    let config_uses_raw_env_or = config_ast.items.iter().any(|item| {
        matches!(
            item,
            syn::Item::Fn(f) if !is_cfg_test(&f.attrs) && f.sig.ident == "env_or"
        )
    });
    assert!(
        !config_uses_raw_env_or,
        "config.rs must parse core settings through the typed settings registry rather than a raw env_or helper"
    );
}
