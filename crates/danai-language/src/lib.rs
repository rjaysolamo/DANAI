//! Bounded, syntax-aware source analysis for supported languages.
//!
//! Rust syntax analysis and deterministic multi-language segmentation are
//! pure operations over caller-supplied text. They never read files, execute
//! macros, expand procedural macros, or run repository code.

#![forbid(unsafe_code)]

pub mod segmentation;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Component, Path};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Item, UseTree, Visibility};

/// Structured information extracted from one Rust source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAnalysis {
    /// Caller-supplied repository-relative source path.
    pub path: String,
    /// Number of source lines.
    pub line_count: usize,
    /// Top-level and nested declarations found by the syntax visitor.
    pub symbols: Vec<Symbol>,
    /// Fully qualified import paths, sorted and deduplicated.
    pub imports: Vec<String>,
}

/// A declaration discovered in Rust syntax.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub visibility: SymbolVisibility,
    pub line_start: usize,
    pub line_end: usize,
}

/// Supported Rust declaration categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Module,
    Function,
    Struct,
    Enum,
    Trait,
    Method,
    Constant,
    Static,
    TypeAlias,
    Union,
}

/// Visibility as expressed in the source declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolVisibility {
    Public,
    Restricted,
    Private,
}

/// Maximum source size accepted by the default analysis policy (1 MiB).
pub const DEFAULT_MAX_SOURCE_BYTES: usize = 1024 * 1024;

/// Parses Rust source text into a deterministic symbol and import inventory.
///
/// This function is intentionally pure: callers supply the source bytes and
/// path. It does not open files, resolve modules, expand macros, or execute
/// repository-controlled code.
pub fn analyze_rust_source(
    path: impl AsRef<Path>,
    source: &str,
    max_source_bytes: usize,
) -> Result<SourceAnalysis> {
    let path = path.as_ref();
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("source path must be repository-relative and cannot traverse parent directories");
    }
    if path.extension() != Some(OsStr::new("rs")) {
        bail!("Rust source analysis requires a .rs file");
    }
    if max_source_bytes == 0 {
        bail!("max_source_bytes must be greater than zero");
    }
    if source.len() > max_source_bytes {
        bail!("source exceeds the configured limit of {max_source_bytes} bytes");
    }

    let syntax = syn::parse_file(source)
        .with_context(|| format!("failed to parse Rust source {}", path.display()))?;

    let mut collector = SymbolCollector::default();
    collector.visit_file(&syntax);

    let imports = collector.imports.into_iter().collect();

    Ok(SourceAnalysis {
        path: path.to_string_lossy().into_owned(),
        line_count: source.lines().count(),
        symbols: collector.symbols,
        imports,
    })
}

#[derive(Default)]
struct SymbolCollector {
    symbols: Vec<Symbol>,
    imports: BTreeSet<String>,
}

impl SymbolCollector {
    fn push<T: Spanned>(
        &mut self,
        node: &T,
        name: impl Into<String>,
        kind: SymbolKind,
        visibility: SymbolVisibility,
    ) {
        let span: proc_macro2::Span = node.span();
        let start = span.start().line;
        let end = span.end().line;
        self.symbols.push(Symbol {
            name: name.into(),
            kind,
            visibility,
            line_start: start,
            line_end: end.max(start),
        });
    }
}

impl<'ast> Visit<'ast> for SymbolCollector {
    fn visit_item(&mut self, item: &'ast Item) {
        visit::visit_item(self, item);
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.push(
            item,
            item.ident.to_string(),
            SymbolKind::Module,
            visibility_of(&item.vis),
        );
        visit::visit_item_mod(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.push(
            item,
            item.sig.ident.to_string(),
            SymbolKind::Function,
            visibility_of(&item.vis),
        );
        visit::visit_item_fn(self, item);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.push(
            item,
            item.ident.to_string(),
            SymbolKind::Struct,
            visibility_of(&item.vis),
        );
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.push(
            item,
            item.ident.to_string(),
            SymbolKind::Enum,
            visibility_of(&item.vis),
        );
        visit::visit_item_enum(self, item);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.push(
            item,
            item.ident.to_string(),
            SymbolKind::Trait,
            visibility_of(&item.vis),
        );
        visit::visit_item_trait(self, item);
    }

    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        self.push(
            item,
            item.ident.to_string(),
            SymbolKind::TypeAlias,
            visibility_of(&item.vis),
        );
        visit::visit_item_type(self, item);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.push(
            item,
            item.ident.to_string(),
            SymbolKind::Constant,
            visibility_of(&item.vis),
        );
        visit::visit_item_const(self, item);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.push(
            item,
            item.ident.to_string(),
            SymbolKind::Static,
            visibility_of(&item.vis),
        );
        visit::visit_item_static(self, item);
    }

    fn visit_item_union(&mut self, item: &'ast syn::ItemUnion) {
        self.push(
            item,
            item.ident.to_string(),
            SymbolKind::Union,
            visibility_of(&item.vis),
        );
        visit::visit_item_union(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.push(
            item,
            item.sig.ident.to_string(),
            SymbolKind::Method,
            visibility_of(&item.vis),
        );
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.push(
            item,
            item.sig.ident.to_string(),
            SymbolKind::Method,
            SymbolVisibility::Public,
        );
        visit::visit_trait_item_fn(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        collect_use_tree("", &item.tree, &mut self.imports);
    }
}

fn visibility_of(visibility: &Visibility) -> SymbolVisibility {
    match visibility {
        Visibility::Public(_) => SymbolVisibility::Public,
        Visibility::Restricted(_) => SymbolVisibility::Restricted,
        Visibility::Inherited => SymbolVisibility::Private,
    }
}

fn collect_use_tree(prefix: &str, tree: &UseTree, imports: &mut BTreeSet<String>) {
    match tree {
        UseTree::Path(path) => {
            let next = join_path(prefix, &path.ident.to_string());
            collect_use_tree(&next, &path.tree, imports);
        }
        UseTree::Name(name) => {
            imports.insert(join_path(prefix, &name.ident.to_string()));
        }
        UseTree::Rename(rename) => {
            imports.insert(format!(
                "{} as {}",
                join_path(prefix, &rename.ident.to_string()),
                rename.rename
            ));
        }
        UseTree::Glob(_) => {
            imports.insert(join_path(prefix, "*"));
        }
        UseTree::Group(group) => {
            for item in &group.items {
                collect_use_tree(prefix, item, imports);
            }
        }
    }
}

fn join_path(prefix: &str, segment: &str) -> String {
    if prefix.is_empty() {
        segment.to_owned()
    } else {
        format!("{prefix}::{segment}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_declarations_and_import_groups() {
        let source = r#"
use std::{fmt, io::Read};

pub mod api {
    pub struct User {
        id: u64,
    }

    pub enum State {
        Ready,
    }

    pub trait Store {
        fn load(&self);
    }

    impl Store for User {
        fn load(&self) {}
    }

    pub fn run() {}
}
"#;

        let analysis = analyze_rust_source("src/lib.rs", source, DEFAULT_MAX_SOURCE_BYTES)
            .expect("valid Rust source");

        assert!(analysis.imports.contains(&"std::fmt".to_owned()));
        assert!(analysis.imports.contains(&"std::io::Read".to_owned()));
        assert!(
            analysis
                .symbols
                .iter()
                .any(|symbol| { symbol.name == "api" && symbol.kind == SymbolKind::Module })
        );
        assert!(analysis.symbols.iter().any(|symbol| {
            symbol.name == "User"
                && symbol.kind == SymbolKind::Struct
                && symbol.visibility == SymbolVisibility::Public
        }));
        assert!(
            analysis
                .symbols
                .iter()
                .any(|symbol| { symbol.name == "run" && symbol.kind == SymbolKind::Function })
        );
        assert_eq!(
            analysis
                .symbols
                .iter()
                .filter(|symbol| { symbol.name == "load" && symbol.kind == SymbolKind::Method })
                .count(),
            2
        );
        assert!(analysis.symbols.iter().any(|symbol| {
            symbol.name == "load"
                && symbol.kind == SymbolKind::Method
                && symbol.visibility == SymbolVisibility::Public
        }));
    }

    #[test]
    fn records_line_ranges_and_restricted_visibility() {
        let source = "pub(crate) struct Internal;\n\nfn helper() {}\n";
        let analysis =
            analyze_rust_source("src/internal.rs", source, 1024).expect("valid Rust source");

        assert_eq!(analysis.line_count, 3);
        assert_eq!(analysis.symbols[0].line_start, 1);
        assert_eq!(analysis.symbols[0].line_end, 1);
        assert_eq!(analysis.symbols[0].visibility, SymbolVisibility::Restricted);
        assert_eq!(analysis.symbols[1].line_start, 3);
    }

    #[test]
    fn rejects_invalid_rust_syntax() {
        let result = analyze_rust_source("src/lib.rs", "pub fn broken(", 1024);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_non_rust_paths() {
        let result = analyze_rust_source("src/main.ts", "export const x = 1;", 1024);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_paths_outside_the_repository_relative_scope() {
        assert!(analyze_rust_source("../outside.rs", "fn main() {}", 1024).is_err());
        assert!(analyze_rust_source("/tmp/main.rs", "fn main() {}", 1024).is_err());
    }

    #[test]
    fn rejects_sources_over_the_configured_limit() {
        let result = analyze_rust_source("src/lib.rs", "fn main() {}", 4);
        assert!(result.is_err());
    }

    #[test]
    fn sorts_and_deduplicates_imports() {
        let source = "use z::Item;\nuse a::Item;\nuse z::Item;\n";
        let analysis = analyze_rust_source("src/lib.rs", source, 1024).expect("valid Rust source");

        assert_eq!(
            analysis.imports,
            vec!["a::Item".to_owned(), "z::Item".to_owned()]
        );
    }
}
