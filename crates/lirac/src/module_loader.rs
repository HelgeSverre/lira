//! Lira Module Loader
//!
//! Handles module resolution, loading, and dependency management.
//!
//! Module paths are resolved as follows:
//! - `std.fs` → `<stdlib_path>/fs.li`
//! - `foo.bar` → `<source_dir>/foo/bar.li` or `<source_dir>/foo/bar/mod.li`

use crate::ast::{Pattern, PatternKind, Program, Statement, StatementKind};
use crate::lexer;
use crate::parser;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Module loader for resolving and loading Lira modules
pub struct ModuleLoader {
    /// Directory containing the main source file
    source_dir: PathBuf,
    /// Standard library directory
    stdlib_dir: PathBuf,
    /// Cache of loaded modules (path -> parsed AST)
    module_cache: HashMap<String, Program>,
    /// Set of modules currently being loaded (for cycle detection)
    loading: HashSet<String>,
    /// Next file index for globally-unique NodeId assignment.
    /// Each loaded module gets a successive index starting at 1 (main file = 0).
    next_file_index: u32,
}

impl ModuleLoader {
    /// Create a new module loader
    pub fn new(source_file: &str) -> Self {
        let source_path = Path::new(source_file);
        let source_dir = source_path.parent().unwrap_or(Path::new(".")).to_path_buf();

        // Try to find stdlib relative to source or in standard locations
        let stdlib_dir = Self::find_stdlib_dir(&source_dir);

        Self {
            source_dir,
            stdlib_dir,
            module_cache: HashMap::new(),
            loading: HashSet::new(),
            next_file_index: 1,
        }
    }

    /// Find the stdlib directory
    fn find_stdlib_dir(source_dir: &Path) -> PathBuf {
        // Try various locations for stdlib
        let candidates = [
            source_dir.join("stdlib"),
            source_dir.join("../stdlib"),
            source_dir.join("../../stdlib"),
            PathBuf::from("lira/stdlib"),
            PathBuf::from("stdlib"),
        ];

        for candidate in &candidates {
            if candidate.exists() {
                return candidate.clone();
            }
        }

        // Default to relative stdlib
        source_dir.join("stdlib")
    }

    /// Resolve a module path to a file path
    pub fn resolve_module_path(&self, module_path: &[String]) -> Option<PathBuf> {
        if module_path.is_empty() {
            return None;
        }

        // Check if it's a standard library module (starts with "std")
        if module_path[0] == "std" {
            return self.resolve_stdlib_path(&module_path[1..]);
        }

        // Resolve relative to source directory first, then fall back to built-in
        // `stdlib/gui/` for `gui.*` imports (matching docs/30-standard-library.md).
        if let Some(relative) = self.resolve_relative_path(module_path) {
            return Some(relative);
        }
        if module_path[0] == "gui" {
            return self.resolve_stdlib_path(module_path);
        }
        None
    }

    /// Resolve a stdlib module path (without the "std" prefix)
    fn resolve_stdlib_path(&self, path: &[String]) -> Option<PathBuf> {
        if path.is_empty() {
            return None;
        }

        let mut file_path = self.stdlib_dir.clone();
        for component in &path[..path.len() - 1] {
            file_path = file_path.join(component);
        }

        // Try module.li first
        let module_name = &path[path.len() - 1];
        let direct_path = file_path.join(format!("{}.li", module_name));
        if direct_path.exists() {
            return Some(direct_path);
        }

        // Try module/mod.li
        let mod_path = file_path.join(module_name).join("mod.li");
        if mod_path.exists() {
            return Some(mod_path);
        }

        None
    }

    /// Resolve a relative module path
    fn resolve_relative_path(&self, path: &[String]) -> Option<PathBuf> {
        let mut file_path = self.source_dir.clone();
        for component in &path[..path.len() - 1] {
            file_path = file_path.join(component);
        }

        let module_name = &path[path.len() - 1];
        let direct_path = file_path.join(format!("{}.li", module_name));
        if direct_path.exists() {
            return Some(direct_path);
        }

        let mod_path = file_path.join(module_name).join("mod.li");
        if mod_path.exists() {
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
            .resolve_module_path(module_path)
            .ok_or_else(|| format!("Module not found: {}", path_key))?;

        // Mark as loading and ensure cleanup on every exit path (including errors)
        self.loading.insert(path_key.clone());
        let load_result = (|| -> Result<Program, String> {
            let source = std::fs::read_to_string(&file_path)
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
