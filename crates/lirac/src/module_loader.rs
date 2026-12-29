//! Lira Module Loader
//!
//! Handles module resolution, loading, and dependency management.
//!
//! Module paths are resolved as follows:
//! - `std.fs` → `<stdlib_dir>/fs.li` or `<stdlib_dir>/fs/mod.li`
//! - `foo.bar` → `<source_dir>/foo/bar.li` or `<source_dir>/foo/bar/mod.li`
//! - `gui.widget` → relative first, then fallback to `<stdlib_dir>/gui/widget.li` or `<stdlib_dir>/gui/widget/mod.li`
//!
//! Source I/O is abstracted through [`SourceLoader`] so `ModuleLoader` works
//! identically under `std` (via [`FsSourceLoader`]) and `#![no_std]` + `alloc`
//! (via [`MemorySourceLoader`] or any custom implementation).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::ast::{Pattern, PatternKind, Program, Statement, StatementKind};
use crate::collections::{BTreeMap, HashMap, HashSet};
use crate::lexer;
use crate::parser;

/// Abstraction over module source storage for [`ModuleLoader`].
///
/// Decouples import resolution from host filesystem I/O so `lirac` can resolve
/// and compile multi-module programs in `#![no_std]` + `alloc` environments
/// (kernels, WASM, embedded hosts, or in-memory test suites).
pub trait SourceLoader {
    /// Return `true` if a source file exists at `path`.
    fn exists(&self, path: &str) -> bool;

    /// Read the UTF-8 source text at `path`.
    fn read_to_string(&self, path: &str) -> Result<String, String>;
}

/// In-memory [`SourceLoader`] backed by a deterministic [`BTreeMap`].
///
/// Always available, including in `#![no_std]` + `alloc` builds. Virtual paths
/// are normalized so leading `./`, redundant `/`, internal `..`, and `\`
/// separators resolve consistently (for example `"./foo/bar.li"`,
/// `"foo\\bar.li"`, and `"foo/bar.li"` address the same file).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemorySourceLoader {
    files: BTreeMap<String, String>,
}

impl MemorySourceLoader {
    /// Create an empty in-memory source loader.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace a virtual file, returning any previous contents.
    pub fn insert(&mut self, path: impl AsRef<str>, source: impl Into<String>) -> Option<String> {
        self.files
            .insert(normalize_virtual_path(path.as_ref()), source.into())
    }

    /// Builder-style helper that registers a virtual file and returns `self`.
    pub fn with_file(mut self, path: impl AsRef<str>, source: impl Into<String>) -> Self {
        self.insert(path, source);
        self
    }

    /// Number of registered virtual files.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Return `true` if no virtual files are registered.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

impl SourceLoader for MemorySourceLoader {
    fn exists(&self, path: &str) -> bool {
        self.files.contains_key(&normalize_virtual_path(path))
    }

    fn read_to_string(&self, path: &str) -> Result<String, String> {
        let normalized = normalize_virtual_path(path);
        self.files
            .get(&normalized)
            .cloned()
            .ok_or_else(|| format!("file not found: {}", path))
    }
}

/// Host filesystem [`SourceLoader`] backed by `std::fs`.
#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy, Default)]
pub struct FsSourceLoader;

#[cfg(feature = "std")]
impl SourceLoader for FsSourceLoader {
    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }

    fn read_to_string(&self, path: &str) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }
}

/// Normalize a virtual path for [`MemorySourceLoader`]:
/// convert `\` to `/`, strip leading/internal `.`, collapse duplicate `/`,
/// and resolve non-leading `..` segments.
fn normalize_virtual_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let is_abs = replaced.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in replaced.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if let Some(&last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                    } else if !is_abs {
                        parts.push("..");
                    }
                } else if !is_abs {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if is_abs {
        let mut out = String::from("/");
        out.push_str(&parts.join("/"));
        out
    } else {
        parts.join("/")
    }
}

/// Portable parent directory extraction matching `std::path::Path::parent` semantics.
fn parent_dir(path: &str) -> String {
    if path.is_empty() {
        return String::from(".");
    }
    let normalized = path.replace('\\', "/");
    let trimmed = if normalized == "/" {
        "/"
    } else {
        normalized.trim_end_matches('/')
    };
    match trimmed.rfind('/') {
        Some(0) => String::from("/"),
        Some(idx) => trimmed[..idx].to_string(),
        None => String::new(),
    }
}

/// Portable `/` path join matching `std::path::Path::join` semantics.
fn join_path(base: &str, segment: &str) -> String {
    if segment.is_empty() {
        return base.to_string();
    }
    if base.is_empty() || segment.starts_with('/') {
        return segment.to_string();
    }
    if base == "/" {
        return format!("/{}", segment.trim_start_matches('/'));
    }
    let trimmed_base = base.trim_end_matches('/');
    format!("{}/{}", trimmed_base, segment)
}

/// Module loader for resolving and loading Lira modules
pub struct ModuleLoader {
    /// Directory containing the main source file
    source_dir: String,
    /// Standard library directory
    stdlib_dir: String,
    /// Underlying source storage
    loader: Box<dyn SourceLoader>,
    /// Cache of loaded modules (path -> parsed AST)
    module_cache: HashMap<String, Program>,
    /// Set of modules currently being loaded (for cycle detection)
    loading: HashSet<String>,
    /// Next file index for globally-unique NodeId assignment.
    /// Each loaded module gets a successive index starting at 1 (main file = 0).
    next_file_index: u32,
}

impl ModuleLoader {
    /// Create a new module loader backed by the host filesystem ([`FsSourceLoader`]).
    #[cfg(feature = "std")]
    pub fn new(source_file: &str) -> Self {
        let source_dir = parent_dir(source_file);
        let stdlib_dir = Self::find_stdlib_dir(&source_dir);
        Self::with_loader(source_file, &stdlib_dir, Box::new(FsSourceLoader))
    }

    /// Create a new module loader backed by a custom [`SourceLoader`].
    ///
    /// Works identically in both `std` and `#![no_std]` + `alloc` builds.
    pub fn with_loader(source_file: &str, stdlib_dir: &str, loader: Box<dyn SourceLoader>) -> Self {
        let source_dir = parent_dir(source_file);
        Self {
            source_dir,
            stdlib_dir: stdlib_dir.to_string(),
            loader,
            module_cache: HashMap::new(),
            loading: HashSet::new(),
            next_file_index: 1,
        }
    }

    /// Find the stdlib directory on the host filesystem.
    #[cfg(feature = "std")]
    fn find_stdlib_dir(source_dir: &str) -> String {
        let candidates = [
            join_path(source_dir, "stdlib"),
            join_path(source_dir, "../stdlib"),
            join_path(source_dir, "../../stdlib"),
            String::from("lira/stdlib"),
            String::from("stdlib"),
        ];

        for candidate in &candidates {
            if std::path::Path::new(candidate).exists() {
                return candidate.clone();
            }
        }

        // Default to relative stdlib
        join_path(source_dir, "stdlib")
    }

    /// Resolve a module path to a portable file path string.
    pub fn resolve_module_path_str(&self, module_path: &[String]) -> Option<String> {
        if module_path.is_empty() {
            return None;
        }

        // Check if it's a standard library module (starts with "std")
        if module_path[0] == "std" {
            return self.resolve_in_dir(&self.stdlib_dir, &module_path[1..]);
        }

        // Resolve relative to source directory first, then fall back to built-in
        // `stdlib/gui/` for `gui.*` imports (matching docs/30-standard-library.md).
        if let Some(relative) = self.resolve_in_dir(&self.source_dir, module_path) {
            return Some(relative);
        }
        if module_path[0] == "gui" {
            return self.resolve_in_dir(&self.stdlib_dir, module_path);
        }
        None
    }

    /// Resolve a module path to a `PathBuf`.
    #[cfg(feature = "std")]
    pub fn resolve_module_path(&self, module_path: &[String]) -> Option<std::path::PathBuf> {
        self.resolve_module_path_str(module_path)
            .map(std::path::PathBuf::from)
    }

    /// Resolve a module path relative to `base_dir` (trying `<name>.li` then `<name>/mod.li`).
    fn resolve_in_dir(&self, base_dir: &str, path: &[String]) -> Option<String> {
        if path.is_empty() {
            return None;
        }

        let mut dir = base_dir.to_string();
        for component in &path[..path.len() - 1] {
            dir = join_path(&dir, component);
        }

        let module_name = &path[path.len() - 1];
        let direct_path = join_path(&dir, &format!("{}.li", module_name));
        if self.loader.exists(&direct_path) {
            return Some(direct_path);
        }

        let mod_path = join_path(&join_path(&dir, module_name), "mod.li");
        if self.loader.exists(&mod_path) {
            return Some(mod_path);
        }

        None
    }

    /// Load a module by path, returning its parsed AST
    pub fn load_module(&mut self, module_path: &[String]) -> Result<Program, String> {
        let path_key = module_path.join(".");

        // Check for circular imports before cache lookup so an active import
        // chain is always detected even if the module was already parsed.
        if self.loading.contains(&path_key) {
            return Err(format!("Circular import detected: {}", path_key));
        }

        // Check cache
        if let Some(cached) = self.module_cache.get(&path_key) {
            return Ok(cached.clone());
        }

        // Resolve to file path
        let file_path = self
            .resolve_module_path_str(module_path)
            .ok_or_else(|| format!("Module not found: {}", path_key))?;

        // Mark as loading and ensure cleanup on every exit path (including errors)
        self.loading.insert(path_key.clone());
        let load_result = (|| -> Result<Program, String> {
            let source = self
                .loader
                .read_to_string(&file_path)
                .map_err(|e| format!("Failed to read module {}: {}", path_key, e))?;
            let tokens = lexer::tokenize(&source)?;
            let file_index = self.next_file_index;
            self.next_file_index += 1;
            parser::parse_with_index(&tokens, file_index)
        })();
        self.loading.remove(&path_key);

        let ast = load_result?;

        // Cache the result
        self.module_cache.insert(path_key, ast.clone());

        Ok(ast)
    }

    /// Process all imports in a program, returning merged statements
    pub fn process_imports(&mut self, program: &Program) -> Result<Program, String> {
        let mut all_statements: Vec<Statement> = Vec::new();
        let mut imported_names: HashSet<String> = HashSet::new();

        // Recursively collect all imported statements
        self.collect_imports(program, &mut all_statements, &mut imported_names)?;

        // Then add the main program's statements (excluding imports)
        for stmt in &program.statements {
            if !matches!(&stmt.kind, StatementKind::Import { .. }) {
                all_statements.push(stmt.clone());
            }
        }

        Ok(Program {
            statements: all_statements,
        })
    }

    /// Recursively collect imports from a program and its dependencies
    fn collect_imports(
        &mut self,
        program: &Program,
        all_statements: &mut Vec<Statement>,
        imported_names: &mut HashSet<String>,
    ) -> Result<(), String> {
        for stmt in &program.statements {
            if let StatementKind::Import { path, items } = &stmt.kind {
                let path_key = path.join(".");
                if self.loading.contains(&path_key) {
                    return Err(format!("Circular import detected: {}", path_key));
                }

                let module = self.load_module(path)?;

                // Keep `path_key` in `self.loading` across recursive dependency
                // traversal so mutual imports (A -> B -> A) are detected, and
                // always remove it even if a nested import fails.
                self.loading.insert(path_key.clone());
                let recurse_result = self.collect_imports(&module, all_statements, imported_names);
                self.loading.remove(&path_key);
                recurse_result?;

                // When importing from `std.reactive` (even selectively, e.g.
                // `import std.reactive.{effect}` or `import std.reactive.{batch}`),
                // always include the internal reactive runtime declarations
                // (`__rx_*` and `__lira_reactive_*`) plus supporting structs for
                // selected APIs so both the imported helpers and `@reactive`
                // classes always have the full reactive runtime available.
                let is_std_reactive = path.len() == 2 && path[0] == "std" && path[1] == "reactive";
                let is_reactive_runtime_name = |name: &str| {
                    name.starts_with("__rx_")
                        || name.starts_with("__RX_")
                        || name.starts_with("__lira_reactive_")
                };
                let reactive_support_type_needed = |type_name: &str| -> bool {
                    if !is_std_reactive {
                        return false;
                    }
                    let Some(selected) = items.as_ref() else {
                        return true;
                    };
                    match type_name {
                        "Effect" => selected.iter().any(|s| {
                            matches!(s.as_str(), "Effect" | "effect" | "Signal" | "signal")
                        }),
                        "Signal" => selected
                            .iter()
                            .any(|s| matches!(s.as_str(), "Signal" | "signal")),
                        "Computed" => selected
                            .iter()
                            .any(|s| matches!(s.as_str(), "Computed" | "computed")),
                        _ => false,
                    }
                };

                // Then add this module's statements (functions, types, constants, etc.)
                for module_stmt in &module.statements {
                    match &module_stmt.kind {
                        StatementKind::FnDecl { name, .. }
                        | StatementKind::ExternFn { name, .. }
                        | StatementKind::StructDecl { name, .. }
                        | StatementKind::EnumDecl { name, .. }
                        | StatementKind::ClassDecl { name, .. }
                        | StatementKind::TraitDecl { name, .. }
                        | StatementKind::InterfaceDecl { name, .. }
                        | StatementKind::TypeAlias { name, .. }
                        | StatementKind::ConstDecl { name, .. } => {
                            // Import specific items or all if items is None
                            let should_import = items
                                .as_ref()
                                .map(|i| {
                                    i.contains(name)
                                        || (is_std_reactive
                                            && (is_reactive_runtime_name(name)
                                                || reactive_support_type_needed(name)))
                                })
                                .unwrap_or(true);

                            if should_import && imported_names.insert(name.clone()) {
                                all_statements.push(module_stmt.clone());
                            }
                        }
                        StatementKind::VarDecl { pattern, .. } => {
                            let mut names = Vec::new();
                            Self::collect_pattern_names(pattern, &mut names);
                            let should_import = !names.is_empty()
                                && items
                                    .as_ref()
                                    .map(|i| {
                                        names.iter().any(|n| {
                                            i.contains(n)
                                                || (is_std_reactive && is_reactive_runtime_name(n))
                                        })
                                    })
                                    .unwrap_or(true);

                            if should_import && names.iter().any(|n| !imported_names.contains(n)) {
                                for name in names {
                                    imported_names.insert(name);
                                }
                                all_statements.push(module_stmt.clone());
                            }
                        }
                        StatementKind::ImplDecl {
                            trait_name,
                            type_name,
                            ..
                        } => {
                            if is_std_reactive
                                && items.is_some()
                                && !imported_names.contains(type_name)
                                && !reactive_support_type_needed(type_name)
                            {
                                continue;
                            }
                            // Impl blocks extend types - always import them when the module is imported.
                            // They can't be selectively imported by name since they don't have their own name.
                            // Use module path + trait name + type name as key to allow multiple impl blocks
                            // for the same type from different modules (e.g., impl int in core.li
                            // and impl int in math.li should both be imported).
                            let impl_key = format!(
                                "__impl_{}_{}_{}",
                                path.join("."),
                                trait_name.as_deref().unwrap_or(""),
                                type_name
                            );
                            if imported_names.insert(impl_key) {
                                all_statements.push(module_stmt.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }

    /// Collect all identifier names bound by a `VarDecl` pattern.
    fn collect_pattern_names(pattern: &Pattern, out: &mut Vec<String>) {
        match &pattern.kind {
            PatternKind::Variable(name) => out.push(name.clone()),
            PatternKind::Binding { name, pattern } => {
                out.push(name.clone());
                Self::collect_pattern_names(pattern, out);
            }
            PatternKind::Tuple(elements) => {
                for element in elements {
                    Self::collect_pattern_names(element, out);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for (_, field_pattern) in fields {
                    Self::collect_pattern_names(field_pattern, out);
                }
            }
            PatternKind::Constructor { fields, .. } => {
                for field in fields {
                    Self::collect_pattern_names(field, out);
                }
            }
            PatternKind::Or(alternatives) => {
                if let Some(first) = alternatives.first() {
                    Self::collect_pattern_names(first, out);
                }
            }
            PatternKind::Wildcard | PatternKind::Literal(_) | PatternKind::Range { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    // ------------------------------------------------------------------------
    // Portable (`std` + `#![no_std]`) tests for `MemorySourceLoader` and
    // loader-backed compilation / checking / analysis.
    // ------------------------------------------------------------------------

    #[test]
    fn test_memory_source_loader_path_normalization() {
        let mut loader = MemorySourceLoader::new();
        assert!(loader.is_empty());
        assert_eq!(loader.len(), 0);

        assert!(loader
            .insert("./foo/bar.li", "fn a() -> int { return 1 }")
            .is_none());
        assert_eq!(loader.len(), 1);
        assert!(!loader.is_empty());

        // All equivalent spellings must match the same virtual entry.
        assert!(loader.exists("foo/bar.li"));
        assert!(loader.exists("./foo/bar.li"));
        assert!(loader.exists("././foo/./bar.li"));
        assert!(loader.exists("foo\\bar.li"));
        assert!(loader.exists(".\\foo\\bar.li"));
        assert!(loader.exists("foo//bar.li"));
        assert!(loader.exists("foo/sub/../bar.li"));

        assert_eq!(
            loader.read_to_string("foo\\bar.li").unwrap(),
            "fn a() -> int { return 1 }"
        );

        // Replacing via a different spelling updates the same entry.
        let prev = loader.insert("foo\\bar.li", "fn a() -> int { return 2 }");
        assert_eq!(prev.as_deref(), Some("fn a() -> int { return 1 }"));
        assert_eq!(loader.len(), 1);
        assert_eq!(
            loader.read_to_string("foo/bar.li").unwrap(),
            "fn a() -> int { return 2 }"
        );

        // Absolute paths and leading `..` paths remain distinct from relative paths.
        let loader = loader
            .with_file("/abs/mod.li", "fn abs_fn() -> int { return 3 }")
            .with_file("../shared/util.li", "fn up_fn() -> int { return 4 }");
        assert!(loader.exists("/abs/mod.li"));
        assert!(loader.exists("/abs/sub/../mod.li"));
        assert!(!loader.exists("abs/mod.li"));
        assert!(loader.exists("../shared/util.li"));
        assert!(!loader.exists("shared/util.li"));

        // Missing file reports an error.
        let err = loader
            .read_to_string("does/not/exist.li")
            .expect_err("missing file must error");
        assert!(err.contains("does/not/exist.li"));
    }

    #[test]
    fn test_empty_and_bare_std_paths_return_none() {
        let loader =
            ModuleLoader::with_loader("app/main.li", "stdlib", Box::new(MemorySourceLoader::new()));
        assert!(loader.resolve_module_path_str(&[]).is_none());
        assert!(loader
            .resolve_module_path_str(&["std".to_string()])
            .is_none());
    }

    #[test]
    fn test_memory_loader_resolves_relative_mod_std_and_gui_imports() {
        let vfs = MemorySourceLoader::new()
            .with_file("app/helper.li", "fn helper() -> int { return 10 }\n")
            .with_file("app/pkg/mod.li", "fn from_mod() -> int { return 20 }\n")
            .with_file(
                "stdlib/math_extra.li",
                "fn add_one(x: int) -> int { return x + 1 }\n",
            )
            .with_file(
                "stdlib/gui/widget.li",
                "fn widget_id() -> int { return 30 }\n",
            )
            .with_file(
                "stdlib/gui/layout/mod.li",
                "fn layout_kind() -> int { return 40 }\n",
            );

        let loader = ModuleLoader::with_loader("app/main.li", "stdlib", Box::new(vfs));
        assert_eq!(
            loader
                .resolve_module_path_str(&["helper".to_string()])
                .as_deref(),
            Some("app/helper.li")
        );
        assert_eq!(
            loader
                .resolve_module_path_str(&["pkg".to_string()])
                .as_deref(),
            Some("app/pkg/mod.li")
        );
        assert_eq!(
            loader
                .resolve_module_path_str(&["std".to_string(), "math_extra".to_string()])
                .as_deref(),
            Some("stdlib/math_extra.li")
        );
        assert_eq!(
            loader
                .resolve_module_path_str(&["gui".to_string(), "widget".to_string()])
                .as_deref(),
            Some("stdlib/gui/widget.li")
        );
        assert_eq!(
            loader
                .resolve_module_path_str(&["gui".to_string(), "layout".to_string(),])
                .as_deref(),
            Some("stdlib/gui/layout/mod.li")
        );
        assert!(loader
            .resolve_module_path_str(&["missing".to_string()])
            .is_none());

        // Relative `gui.*` takes precedence over stdlib `gui.*`.
        let override_vfs = MemorySourceLoader::new()
            .with_file("app/gui/widget.li", "fn widget_id() -> int { return 99 }\n")
            .with_file(
                "stdlib/gui/widget.li",
                "fn widget_id() -> int { return 30 }\n",
            );
        let override_loader =
            ModuleLoader::with_loader("app/main.li", "stdlib", Box::new(override_vfs));
        assert_eq!(
            override_loader
                .resolve_module_path_str(&["gui".to_string(), "widget".to_string()])
                .as_deref(),
            Some("app/gui/widget.li")
        );
    }

    #[test]
    fn test_memory_loader_std_reactive_selective_import_includes_runtime_helpers() {
        let reactive_stub = r#"
const __RX_MAX_FLUSH_DEPTH: int = 100
var __rx_version: int = 0
pub fn __lira_reactive_alloc_id() -> int { return 1 }
pub fn __lira_reactive_track(obj_id: int, field: string) {}
pub fn __lira_reactive_notify(obj_id: int, field: string) {}

pub struct Effect { id: int }
impl Effect {
    pub fn dispose(self) {}
}

pub struct Signal { id: int }
impl Signal {
    pub fn get(self) -> int { return self.id }
}

pub struct Computed { id: int }
impl Computed {
    pub fn get(self) -> int { return self.id }
}

pub fn signal(v: int) -> Signal {
    return Signal { id: v }
}

pub fn computed(v: int) -> Computed {
    return Computed { id: v }
}
"#;
        let main_src = "import std.reactive.{signal}\nlet s = signal(7)\nlet x = s.get()\n";

        let vfs = MemorySourceLoader::new().with_file("stdlib/reactive.li", reactive_stub);
        let tokens = lexer::tokenize(main_src).unwrap();
        let ast = parser::parse(&tokens).unwrap();

        let mut loader = ModuleLoader::with_loader("app/main.li", "stdlib", Box::new(vfs));
        let merged = loader
            .process_imports(&ast)
            .expect("std.reactive selective import should succeed");

        let has_decl = |target: &str| {
            merged.statements.iter().any(|stmt| match &stmt.kind {
                StatementKind::FnDecl { name, .. }
                | StatementKind::StructDecl { name, .. }
                | StatementKind::ConstDecl { name, .. } => name == target,
                StatementKind::VarDecl { pattern, .. } => {
                    let mut names = Vec::new();
                    ModuleLoader::collect_pattern_names(pattern, &mut names);
                    names.iter().any(|n| n == target)
                }
                _ => false,
            })
        };
        let has_impl = |target: &str| {
            merged.statements.iter().any(|stmt| {
                matches!(
                    &stmt.kind,
                    StatementKind::ImplDecl { type_name, .. } if type_name == target
                )
            })
        };

        // Internal runtime helpers + required support types (`Signal`, `Effect`) are pulled in.
        assert!(has_decl("__RX_MAX_FLUSH_DEPTH"));
        assert!(has_decl("__rx_version"));
        assert!(has_decl("__lira_reactive_alloc_id"));
        assert!(has_decl("__lira_reactive_track"));
        assert!(has_decl("__lira_reactive_notify"));
        assert!(has_decl("signal"));
        assert!(has_decl("Signal"));
        assert!(has_decl("Effect"));
        assert!(has_impl("Signal"));
        assert!(has_impl("Effect"));

        // Unselected `Computed` + `computed` are NOT pulled in.
        assert!(!has_decl("computed"));
        assert!(!has_decl("Computed"));
        assert!(!has_impl("Computed"));
    }

    #[test]
    fn test_memory_loader_diamond_imports_deduplicate_and_assign_unique_node_ids() {
        let vfs = MemorySourceLoader::new()
            .with_file("c.li", "fn fc() -> int { return 42 }\n")
            .with_file("a.li", "import c\nfn fa() -> int { return fc() }\n")
            .with_file("b.li", "import c\nfn fb() -> int { return fc() }\n");
        let main_src = "import a\nimport b\nlet total = fa() + fb()\n";

        let tokens = lexer::tokenize(main_src).unwrap();
        let ast = parser::parse(&tokens).unwrap();

        let mut loader = ModuleLoader::with_loader("main.li", "stdlib", Box::new(vfs));
        let merged = loader
            .process_imports(&ast)
            .expect("diamond import should succeed");
        assert!(loader.loading.is_empty());

        let fn_names: Vec<&str> = merged
            .statements
            .iter()
            .filter_map(|s| match &s.kind {
                StatementKind::FnDecl { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(fn_names, vec!["fc", "fa", "fb"]);

        // Statement NodeIds across main + imported modules must be globally unique.
        let mut seen_ids = HashSet::new();
        for stmt in &merged.statements {
            assert!(
                seen_ids.insert(stmt.id),
                "duplicate NodeId across merged modules: {:?}",
                stmt.id
            );
        }
    }

    #[test]
    fn test_memory_loader_circular_import_detected_and_cleans_up() {
        let vfs = MemorySourceLoader::new()
            .with_file("a.li", "import b\nfn fa() -> int { return 1 }\n")
            .with_file("b.li", "import a\nfn fb() -> int { return 2 }\n");
        let main_src = "import a\nlet x = fa()\n";

        let tokens = lexer::tokenize(main_src).unwrap();
        let ast = parser::parse(&tokens).unwrap();

        let mut loader = ModuleLoader::with_loader("main.li", "stdlib", Box::new(vfs));
        let err = loader
            .process_imports(&ast)
            .expect_err("circular import must fail");
        assert!(
            err.contains("Circular import detected"),
            "unexpected error: {}",
            err
        );
        assert!(
            loader.loading.is_empty(),
            "loading set must be empty after circular import error"
        );
    }

    #[test]
    fn test_memory_loader_missing_module_and_parse_error_clean_up() {
        let vfs = MemorySourceLoader::new().with_file("broken.li", "fn ( {\n");
        let mut loader = ModuleLoader::with_loader("main.li", "stdlib", Box::new(vfs));

        let missing = loader
            .load_module(&["nope".to_string()])
            .expect_err("missing module must fail");
        assert!(missing.contains("Module not found: nope"));
        assert!(loader.loading.is_empty());

        let broken = loader
            .load_module(&["broken".to_string()])
            .expect_err("broken module must fail");
        assert!(!broken.is_empty());
        assert!(loader.loading.is_empty());
    }

    #[test]
    fn test_compile_check_and_analyze_with_loader() {
        let vfs = MemorySourceLoader::new()
            .with_file("app/math.li", "fn square(n: int) -> int { return n * n }\n")
            .with_file(
                "app/pkg/mod.li",
                "import math\nfn sum_squares(a: int, b: int) -> int { return square(a) + square(b) }\n",
            )
            .with_file(
                "stdlib/extra.li",
                "const BONUS: int = 10\n",
            )
            .with_file(
                "stdlib/gui/label.li",
                "pub extern \"host.label\" fn set_label(text: string) -> int\n",
            );

        let main_src = r#"
import pkg
import std.extra.{BONUS}
import gui.label.{set_label}

let res = sum_squares(3, 4) + BONUS
let _ = set_label("ok")
"#;

        // `compile_with_loader` succeeds and emits bytecode with valid magic header.
        let bytecode =
            crate::compile_with_loader("app/main.li", main_src, "stdlib", Box::new(vfs.clone()))
                .expect("compile_with_loader should succeed");
        assert!(bytecode.len() >= 4);
        assert_eq!(
            u32::from_le_bytes([bytecode[0], bytecode[1], bytecode[2], bytecode[3]]),
            lira_core::BYTECODE_MAGIC
        );

        // `check_with_loader` accepts valid source and rejects type mismatch.
        crate::check_with_loader("app/main.li", main_src, "stdlib", Box::new(vfs.clone()))
            .expect("check_with_loader should succeed");

        let bad_type_src = "import math\nlet x: string = square(5)\n";
        let err =
            crate::check_with_loader("app/main.li", bad_type_src, "stdlib", Box::new(vfs.clone()))
                .expect_err("type mismatch must fail check_with_loader");
        assert!(
            err.contains("Type mismatch"),
            "expected type mismatch error, got: {}",
            err
        );

        // `analyze_with_loader` populates sema on success, keeps sema on type error,
        // and returns `Err(Diagnostic)` on missing module.
        let analysis =
            crate::analyze_with_loader("app/main.li", main_src, "stdlib", Box::new(vfs.clone()))
                .expect("analyze_with_loader should succeed");
        assert!(analysis.diagnostics.is_empty());
        assert!(!analysis.sema.expr_types.is_empty());

        let err_analysis = crate::analyze_with_loader(
            "app/main.li",
            bad_type_src,
            "stdlib",
            Box::new(vfs.clone()),
        )
        .expect("analyze_with_loader returns Analysis on type error");
        assert!(!err_analysis.diagnostics.is_empty());
        assert!(!err_analysis.sema.expr_types.is_empty());

        let missing_diag = crate::analyze_with_loader(
            "app/main.li",
            "import missing_mod\n",
            "stdlib",
            Box::new(vfs),
        )
        .expect_err("missing import must return Err(Diagnostic)");
        assert!(missing_diag.message.contains("Module not found"));
    }

    // ------------------------------------------------------------------------
    // Host filesystem (`feature = "std"`) tests for `ModuleLoader::new` and
    // `FsSourceLoader`.
    // ------------------------------------------------------------------------

    #[cfg(feature = "std")]
    mod fs_tests {
        use super::*;
        use std::path::PathBuf;

        #[test]
        fn test_resolve_stdlib_path() {
            let _loader = ModuleLoader::new("test.li");
            // This test depends on stdlib existing
        }

        #[test]
        fn test_module_path_parsing() {
            // Test that module paths are correctly structured
            let path = ["std".to_string(), "fs".to_string()];
            assert_eq!(path.len(), 2);
            assert_eq!(path[0], "std");
            assert_eq!(path[1], "fs");
        }

        #[test]
        fn test_empty_path_returns_none() {
            let loader = ModuleLoader::new("test.li");
            let result = loader.resolve_module_path(&[]);
            assert!(result.is_none());
        }

        #[test]
        fn test_loading_set_management() {
            let mut loader = ModuleLoader::new("test.li");
            let path_key = "test.module".to_string();

            // Initially not in loading set
            assert!(!loader.loading.contains(&path_key));

            // Add to loading set
            loader.loading.insert(path_key.clone());
            assert!(loader.loading.contains(&path_key));

            // Remove from loading set
            loader.loading.remove(&path_key);
            assert!(!loader.loading.contains(&path_key));
        }

        #[test]
        fn test_cache_stores_modules() {
            let mut loader = ModuleLoader::new("test.li");

            // Create a simple test program
            let program = Program { statements: vec![] };

            // Store in cache
            loader
                .module_cache
                .insert("test.module".to_string(), program.clone());

            // Verify it's cached
            assert!(loader.module_cache.contains_key("test.module"));
            let cached = loader.module_cache.get("test.module").unwrap();
            assert_eq!(cached.statements.len(), 0);
        }

        struct TempDir {
            path: PathBuf,
        }

        impl TempDir {
            fn new(label: &str) -> Self {
                use std::sync::atomic::{AtomicU64, Ordering};
                static COUNTER: AtomicU64 = AtomicU64::new(0);
                let id = COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "lira_module_loader_{}_{}_{}",
                    label,
                    std::process::id(),
                    id
                ));
                std::fs::create_dir_all(&path).expect("create temp test dir");
                Self { path }
            }

            fn write(&self, name: &str, content: &str) -> PathBuf {
                let file_path = self.path.join(name);
                if let Some(parent) = file_path.parent() {
                    std::fs::create_dir_all(parent).expect("create parent dir");
                }
                std::fs::write(&file_path, content).expect("write temp file");
                file_path
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.path);
            }
        }

        #[test]
        fn test_mutual_circular_import_detected_end_to_end() {
            let dir = TempDir::new("mutual_cycle");
            let a_path = dir.write("a.li", "import b\nfn fa() -> int { return 1 }\n");
            dir.write("b.li", "import a\nfn fb() -> int { return 2 }\n");
            let main_path = dir.write("main.li", "import a\nprintln(fa())\n");

            // Starting from main.li -> a.li -> b.li -> a.li
            let main_src = std::fs::read_to_string(&main_path).unwrap();
            let main_tokens = lexer::tokenize(&main_src).unwrap();
            let main_ast = parser::parse(&main_tokens).unwrap();

            let mut loader = ModuleLoader::new(main_path.to_str().unwrap());
            let err = loader
                .process_imports(&main_ast)
                .expect_err("mutual circular import must fail");
            assert!(
                err.contains("Circular import detected"),
                "expected circular import error, got: {}",
                err
            );
            assert!(
                loader.loading.is_empty(),
                "loading set must be cleaned up after circular import error"
            );

            // Starting directly from a.li -> b.li -> a.li
            let a_src = std::fs::read_to_string(&a_path).unwrap();
            let a_tokens = lexer::tokenize(&a_src).unwrap();
            let a_ast = parser::parse(&a_tokens).unwrap();

            let mut direct_loader = ModuleLoader::new(a_path.to_str().unwrap());
            let err = direct_loader
                .process_imports(&a_ast)
                .expect_err("direct mutual circular import must fail");
            assert!(
                err.contains("Circular import detected"),
                "expected circular import error, got: {}",
                err
            );
            assert!(
                direct_loader.loading.is_empty(),
                "loading set must be cleaned up after direct circular import error"
            );
        }

        #[test]
        fn test_diamond_import_succeeds() {
            let dir = TempDir::new("diamond");
            dir.write("c.li", "fn fc() -> int { return 42 }\n");
            dir.write("a.li", "import c\nfn fa() -> int { return fc() }\n");
            dir.write("b.li", "import c\nfn fb() -> int { return fc() }\n");
            let main_path = dir.write("main.li", "import a\nimport b\nprintln(fa() + fb())\n");

            let main_src = std::fs::read_to_string(&main_path).unwrap();
            let main_tokens = lexer::tokenize(&main_src).unwrap();
            let main_ast = parser::parse(&main_tokens).unwrap();

            let mut loader = ModuleLoader::new(main_path.to_str().unwrap());
            let merged = loader
                .process_imports(&main_ast)
                .expect("diamond import should succeed");
            assert!(loader.loading.is_empty());

            let fn_names: Vec<&str> = merged
                .statements
                .iter()
                .filter_map(|s| match &s.kind {
                    StatementKind::FnDecl { name, .. } => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(fn_names, vec!["fc", "fa", "fb"]);
        }

        #[test]
        fn test_loading_set_cleaned_up_on_parse_error() {
            let dir = TempDir::new("parse_error_cleanup");
            dir.write("broken.li", "fn ( {\n");
            let main_path = dir.write("main.li", "import broken\n");

            let mut loader = ModuleLoader::new(main_path.to_str().unwrap());
            let result = loader.load_module(&["broken".to_string()]);
            assert!(result.is_err(), "broken module must fail to load");
            assert!(
                loader.loading.is_empty(),
                "loading set must be empty after parse error"
            );
        }

        #[test]
        fn test_wildcard_import_includes_all_declaration_kinds() {
            let dir = TempDir::new("all_decl_kinds_wildcard");
            dir.write(
                "defs.li",
                r#"
type Num = int
const ANSWER: Num = 42
let SHARED: int = 7

interface Greeter {
    fn greet(self) -> string
}

trait Measurable {
    fn size(self) -> int
}

class Boxed : Greeter {
    value: int

    fn greet(self) -> string {
        return "hi"
    }
}

struct Item {
    n: int
}

impl Measurable for Item {
    fn size(self) -> int {
        return self.n
    }
}
"#,
            );
            let main_path = dir.write(
                "main.li",
                r#"
import defs

let b = Boxed { value: ANSWER }
let g: Greeter = b
let it = Item { n: SHARED }
println(g.greet())
println(b.value)
println(it.size())
"#,
            );

            let main_src = std::fs::read_to_string(&main_path).unwrap();
            let bytecode = crate::compile_with_imports(main_path.to_str().unwrap(), &main_src)
                .expect("wildcard import of all declaration kinds should compile");
            let (status, lines) = liravm::run_with_capture(&bytecode).expect("VM execution");
            assert_eq!(status, 0);
            assert_eq!(lines, vec!["hi", "42", "7"]);
        }

        #[test]
        fn test_selective_import_filters_all_declaration_kinds() {
            let dir = TempDir::new("all_decl_kinds_selective");
            dir.write(
                "defs.li",
                r#"
type Num = int
type UnusedAlias = string
const KEPT_CONST: Num = 10
const DROPPED_CONST: int = 99
let KEPT_VAR: int = 5
let DROPPED_VAR: int = 88

interface KeptIface {
    fn ping(self) -> int
}

interface DroppedIface {
    fn pong(self) -> int
}

trait KeptTrait {
    fn score(self) -> int
}

trait DroppedTrait {
    fn unused(self) -> int
}

class KeptClass : KeptIface {
    x: Num

    fn ping(self) -> int {
        return self.x
    }
}

class DroppedClass {
    y: int
}
"#,
            );
            let main_path = dir.write(
                "main.li",
                r#"
import defs.{Num, KEPT_CONST, KEPT_VAR, KeptIface, KeptTrait, KeptClass}

let c = KeptClass { x: KEPT_CONST + KEPT_VAR }
let iface: KeptIface = c
println(iface.ping())
"#,
            );

            let main_src = std::fs::read_to_string(&main_path).unwrap();
            let main_tokens = lexer::tokenize(&main_src).unwrap();
            let main_ast = parser::parse(&main_tokens).unwrap();

            let mut loader = ModuleLoader::new(main_path.to_str().unwrap());
            let merged = loader
                .process_imports(&main_ast)
                .expect("selective import should succeed");

            let has_name = |target: &str| {
                merged.statements.iter().any(|stmt| match &stmt.kind {
                    StatementKind::TypeAlias { name, .. }
                    | StatementKind::ConstDecl { name, .. }
                    | StatementKind::InterfaceDecl { name, .. }
                    | StatementKind::TraitDecl { name, .. }
                    | StatementKind::ClassDecl { name, .. } => name == target,
                    StatementKind::VarDecl { pattern, .. } => {
                        let mut names = Vec::new();
                        ModuleLoader::collect_pattern_names(pattern, &mut names);
                        names.iter().any(|n| n == target)
                    }
                    _ => false,
                })
            };

            assert!(has_name("Num"));
            assert!(has_name("KEPT_CONST"));
            assert!(has_name("KEPT_VAR"));
            assert!(has_name("KeptIface"));
            assert!(has_name("KeptTrait"));
            assert!(has_name("KeptClass"));

            assert!(!has_name("UnusedAlias"));
            assert!(!has_name("DROPPED_CONST"));
            assert!(!has_name("DROPPED_VAR"));
            assert!(!has_name("DroppedIface"));
            assert!(!has_name("DroppedTrait"));
            assert!(!has_name("DroppedClass"));

            let bytecode = crate::compile_with_imports(main_path.to_str().unwrap(), &main_src)
                .expect("selective import should compile");
            let (status, lines) = liravm::run_with_capture(&bytecode).expect("VM execution");
            assert_eq!(status, 0);
            assert_eq!(lines, vec!["15"]);
        }

        #[test]
        fn test_extern_fn_wildcard_and_selective_imports() {
            let dir = TempDir::new("extern_fn_imports");
            dir.write(
                "host_api.li",
                r#"
pub extern "host.add" fn host_add(a: int, b: int) -> int
@host("host.mul")
pub extern fn host_mul(a: int, b: int) -> int
"#,
            );
            let wildcard_main = dir.write(
                "main_all.li",
                r#"
import host_api
println(host_add(2, 3))
println(host_mul(4, 5))
"#,
            );
            let selective_main = dir.write(
                "main_one.li",
                r#"
import host_api.{host_add}
println(host_add(10, 20))
"#,
            );

            let run_with_host = |path: &PathBuf| -> Vec<String> {
                let src = std::fs::read_to_string(path).unwrap();
                let bytecode = crate::compile_with_imports(path.to_str().unwrap(), &src)
                    .expect("extern fn module import should compile");
                let mut vm = liravm::create_vm(&bytecode).expect("load bytecode");
                vm.set_fiber_mode(true);
                vm.set_capture_output(true);
                vm.register_host_fn("host.add", |_vm, args| match args {
                    [liravm::Value::Int(a), liravm::Value::Int(b)] => Ok(liravm::Value::Int(a + b)),
                    _ => Err("expected (int, int)".to_string()),
                });
                vm.register_host_fn("host.mul", |_vm, args| match args {
                    [liravm::Value::Int(a), liravm::Value::Int(b)] => Ok(liravm::Value::Int(a * b)),
                    _ => Err("expected (int, int)".to_string()),
                });
                assert_eq!(vm.run().expect("VM execution"), 0);
                vm.get_output().to_vec()
            };

            assert_eq!(run_with_host(&wildcard_main), vec!["5", "20"]);
            assert_eq!(run_with_host(&selective_main), vec!["30"]);

            // Selective import must NOT expose unselected extern fns
            let bad_main = dir.write(
                "main_bad.li",
                r#"
import host_api.{host_add}
println(host_mul(1, 2))
"#,
            );
            let bad_src = std::fs::read_to_string(&bad_main).unwrap();
            assert!(
                crate::compile_with_imports(bad_main.to_str().unwrap(), &bad_src).is_err(),
                "unselected extern fn must not be imported"
            );
        }
    }
}
