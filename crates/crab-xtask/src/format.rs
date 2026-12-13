use std::fs;
use std::process::Command;

use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::{ImplItem, Item, TraitItem};

pub(super) fn run(check: bool) -> super::Result<()> {
    let mut command = Command::new("cargo");
    command.args(["fmt", "--all"]);
    if check {
        command.arg("--check");
    }
    if !command.status()?.success() {
        return Err("cargo fmt failed".into());
    }
    let mut changed = false;
    for path in super::sources()? {
        let source = fs::read_to_string(&path)?;
        let formatted = spaced(&source).map_err(|error| format!("{}: {error}", path.display()))?;
        if source == formatted {
            continue;
        }
        if check {
            eprintln!("{} needs declaration spacing", path.display());
            changed = true;
        } else {
            fs::write(path, formatted)?;
        }
    }
    if changed {
        return Err("run cargo format".into());
    }
    Ok(())
}

struct Spacing<'a> {
    lines: Vec<&'a str>,
    breaks: Vec<bool>,
}

impl Spacing<'_> {
    fn separate<T: Spanned>(&mut self, items: &[T], standalone: impl Fn(&T) -> bool) {
        for pair in items.windows(2) {
            let [left, right] = pair else { continue };
            if !standalone(left) && !standalone(right) {
                continue;
            }
            let end = left.span().end().line;
            let mut start = right.span().start().line - 1;
            // Keep leading comments attached to the declaration they describe.
            while start > end && self.lines[start - 1].trim_start().starts_with("//") {
                start -= 1;
            }
            if start == end {
                self.breaks[start] = true;
            }
        }
    }

    fn items(&mut self, items: &[Item]) {
        self.separate(items, |item| {
            matches!(
                item,
                Item::Fn(_)
                    | Item::Impl(_)
                    | Item::Struct(_)
                    | Item::Enum(_)
                    | Item::Trait(_)
                    | Item::Union(_)
            ) || matches!(item, Item::Mod(m) if m.content.is_some())
        });
        for item in items {
            self.visit_item(item);
        }
    }
}

fn skipped(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let mut segments = attr.path().segments.iter();
        segments.next().is_some_and(|s| s.ident == "rustfmt")
            && segments.next().is_some_and(|s| s.ident == "skip")
    })
}

impl<'ast> Visit<'ast> for Spacing<'_> {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if !skipped(&module.attrs)
            && let Some((_, items)) = &module.content
        {
            self.items(items);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if !skipped(&item.attrs) {
            self.separate(&item.items, |i| matches!(i, ImplItem::Fn(_)));
        }
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        if !skipped(&item.attrs) {
            self.separate(&item.items, |i| matches!(i, TraitItem::Fn(_)));
        }
    }

    fn visit_block(&mut self, _: &'ast syn::Block) {}
}

fn spaced(source: &str) -> syn::Result<String> {
    let file = syn::parse_file(source)?;
    let mut spacing = Spacing {
        lines: source.split_inclusive('\n').collect(),
        breaks: vec![false; source.lines().count()],
    };
    if !skipped(&file.attrs) {
        spacing.items(&file.items);
    }
    let mut result = String::with_capacity(source.len());
    for (line, separate) in spacing.lines.into_iter().zip(spacing.breaks) {
        if separate {
            result.push('\n');
        }
        result.push_str(line);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_comments_and_attributes_with_their_declaration() {
        let input = "use a::b;\nuse a::c;\n// reason\n#[cfg(test)]\nfn a() {}\nfn b() {}\n";
        let expected = "use a::b;\nuse a::c;\n\n// reason\n#[cfg(test)]\nfn a() {}\n\nfn b() {}\n";
        assert_eq!(spaced(input).unwrap(), expected);
        assert_eq!(spaced(expected).unwrap(), expected);
    }

    #[test]
    fn leaves_literals_and_skipped_modules_untouched() {
        let input = "#[rustfmt::skip]\nmod x {\nfn a() {}\nfn b() {}\n}\n\nconst S: &str = r#\"fn a() {}\nfn b() {}\"#;\n";
        assert_eq!(spaced(input).unwrap(), input);
    }
}
