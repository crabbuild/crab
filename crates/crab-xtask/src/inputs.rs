//! Trace source inputs from Cargo targets, including inactive cfg branches.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::{Expr, Item, Lit, LitStr, Meta};

use super::Result;

pub(super) fn trace(roots: &[String]) -> Result<()> {
    let repo = std::env::current_dir()?;
    let mut tree = Tree::default();
    for root in roots {
        let path = Path::new(root);
        let package = path
            .ancestors()
            .find(|dir| dir.join("Cargo.toml").is_file())
            .ok_or_else(|| format!("no manifest for {root}"))?;
        tree.visit(path, package)?;
    }
    for (kind, files) in [("module", tree.modules), ("embed", tree.embeds)] {
        for file in files {
            println!("{kind}\t{}", file.strip_prefix(&repo)?.display());
        }
    }
    Ok(())
}

// Source used for a digest can also be compiled. Only a module visit
// discovers its children, and embedding text cannot register a test.
#[derive(Default)]
struct Tree {
    modules: BTreeSet<PathBuf>,
    embeds: BTreeSet<PathBuf>,
}

impl Tree {
    fn visit(&mut self, file: &Path, package: &Path) -> Result<()> {
        let file = file
            .canonicalize()
            .map_err(|e| format!("{}: {e}", file.display()))?;
        if !self.modules.insert(file.clone()) {
            return Ok(());
        }
        let source = fs::read_to_string(&file)?;
        let dir = file.parent().ok_or("source has no parent")?;
        let parsed = syn::parse_file(&source).map_err(|e| format!("{}: {e}", file.display()))?;
        self.items(&parsed.items, dir, package)?;
        if source.contains("include") {
            self.macros(source.parse()?, dir, package)
                .map_err(|e| format!("{}: {e}", file.display()))?;
        }
        Ok(())
    }

    fn items(&mut self, items: &[Item], dir: &Path, package: &Path) -> Result<()> {
        for item in items {
            let Item::Mod(module) = item else { continue };
            let path = module.attrs.iter().find_map(|attr| {
                if attr.path().is_ident("path")
                    && let Meta::NameValue(pair) = &attr.meta
                    && let Expr::Lit(value) = &pair.value
                    && let Lit::Str(path) = &value.lit
                {
                    return Some(dir.join(path.value()));
                }
                None
            });
            let child = dir.join(module.ident.to_string());
            if let Some((_, items)) = &module.content {
                self.items(items, path.as_deref().unwrap_or(&child), package)?;
            } else if let Some(path) = path {
                self.visit(&path, package)?;
            } else if child.with_extension("rs").is_file() {
                self.visit(&child.with_extension("rs"), package)?;
            } else {
                self.visit(&child.join("mod.rs"), package)?;
            }
        }
        Ok(())
    }

    // Includes also appear inside other macros. Ignore comments and strings.
    fn macros(&mut self, tokens: TokenStream, dir: &Path, package: &Path) -> Result<()> {
        let mut tokens = tokens.into_iter().peekable();
        while let Some(token) = tokens.next() {
            if let TokenTree::Group(group) = token {
                self.macros(group.stream(), dir, package)?;
                continue;
            }
            let TokenTree::Ident(name) = token else {
                continue;
            };
            if !(name == "include" || name == "include_str" || name == "include_bytes")
                || !matches!(tokens.peek(), Some(TokenTree::Punct(p)) if p.as_char() == '!')
            {
                continue;
            }
            tokens.next();
            let Some(TokenTree::Group(args)) = tokens.next() else {
                continue;
            };
            let Some(path) = include_path(args.stream(), dir, package)? else {
                continue;
            };
            if name == "include" {
                self.visit(&path, package)?;
            } else {
                if !path.is_file() {
                    return Err(format!("missing embedded file {}", path.display()).into());
                }
                self.embeds.insert(path.canonicalize()?);
            }
        }
        Ok(())
    }
}

fn include_path(args: TokenStream, dir: &Path, package: &Path) -> Result<Option<PathBuf>> {
    if let Ok(lit) = syn::parse2::<LitStr>(args.clone()) {
        return Ok(Some(dir.join(lit.value())));
    }
    let expr = syn::parse2::<syn::Macro>(args)?;
    let args = expr
        .parse_body_with(syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated)?;
    if expr.path.is_ident("concat")
        && args.len() == 2
        && let Expr::Macro(env) = &args[0]
        && env.mac.path.is_ident("env")
        && let Expr::Lit(value) = &args[1]
        && let Lit::Str(path) = &value.lit
    {
        match env.mac.parse_body::<LitStr>()?.value().as_str() {
            "OUT_DIR" => return Ok(None),
            "CARGO_MANIFEST_DIR" => {
                return Ok(Some(package.join(path.value().trim_start_matches('/'))));
            }
            _ => {}
        }
    }
    Err("unsupported include path".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedding_a_source_does_not_skip_its_test_modules() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut tree = Tree::default();
        let tokens = r#"outer!(include_bytes!("layout.rs")); // include!("absent.rs")"#;
        tree.macros(tokens.parse().unwrap(), &dir, &dir).unwrap();
        assert!(tree.modules.is_empty());
        let file = syn::parse_file("#[cfg(test)] #[path = \"layout.rs\"] mod cases;").unwrap();
        tree.items(&file.items, &dir, &dir).unwrap();
        assert_eq!(tree.modules, tree.embeds);
        assert_eq!(tree.modules.len(), 1);
    }

    #[test]
    fn static_inputs_must_exist_but_build_outputs_are_generated_later() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        for (tokens, valid) in [
            (r#"include_str!("missing.sql")"#, false),
            (
                r#"include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))"#,
                true,
            ),
            (
                r#"include!(concat!(env!("OUT_DIR"), "/generated.rs"))"#,
                true,
            ),
        ] {
            let result = Tree::default().macros(tokens.parse().unwrap(), dir, dir);
            assert_eq!(result.is_ok(), valid, "{tokens}");
        }
    }
}
