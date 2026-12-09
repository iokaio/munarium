// SPDX-License-Identifier: Apache-2.0
//! Rust source traversal shared by the production-code checks.

pub(crate) fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    fn requires_test(meta: &syn::Meta) -> bool {
        if meta.path().is_ident("test") {
            return true;
        }
        let syn::Meta::List(list) = meta else {
            return false;
        };
        let Ok(parts) = list.parse_args_with(
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
        ) else {
            return false;
        };
        (list.path.is_ident("all") && parts.iter().any(requires_test))
            || (list.path.is_ident("any") && !parts.is_empty() && parts.iter().all(requires_test))
    }

    attrs.iter().any(|a| {
        a.path()
            .segments
            .last()
            .is_some_and(|part| part.ident == "test")
            || (a.path().is_ident("cfg")
                && a.parse_args::<syn::Meta>().is_ok_and(|m| requires_test(&m)))
    })
}

/// The source files of the crate rooted at `root`, outside `#[cfg(test)]`
/// modules, found the way rustc finds them.
pub(crate) fn production_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    fn walk(file: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let text =
            std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let parsed = syn::parse_file(&text).expect("the crate's files parse");
        out.push(file.to_path_buf());
        let parent = file.parent().unwrap().to_path_buf();
        let stem = file.file_stem().unwrap().to_string_lossy().into_owned();
        let children = if matches!(stem.as_str(), "main" | "lib" | "mod") {
            parent.clone()
        } else {
            parent.join(&stem)
        };
        items(&parsed.items, &parent, &children, out);
    }
    fn items(
        list: &[syn::Item],
        parent: &std::path::Path,
        children: &std::path::Path,
        out: &mut Vec<std::path::PathBuf>,
    ) {
        for item in list {
            let syn::Item::Mod(m) = item else { continue };
            if is_cfg_test(&m.attrs) {
                continue;
            }
            let name = m.ident.to_string();
            if let Some((_, inner)) = &m.content {
                let dir = children.join(&name);
                items(inner, &dir, &dir, out);
                continue;
            }
            let explicit = m.attrs.iter().find_map(|a| match &a.meta {
                syn::Meta::NameValue(nv) if nv.path.is_ident("path") => match &nv.value {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(s),
                        ..
                    }) => Some(parent.join(s.value())),
                    _ => None,
                },
                _ => None,
            });
            let file = explicit.unwrap_or_else(|| {
                let flat = children.join(format!("{name}.rs"));
                if flat.is_file() {
                    flat
                } else {
                    children.join(&name).join("mod.rs")
                }
            });
            walk(&file, out);
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}
