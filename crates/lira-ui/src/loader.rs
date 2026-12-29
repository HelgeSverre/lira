//! Multi-file `.liui` component resolution and pluggable [`UiSourceLoader`].
//!
//! Decouples `.liui` import resolution from host filesystem I/O so multi-file
//! declarative UI apps work identically on desktop filesystems (via
//! [`FsUiSourceLoader`]) and in `#![no_std]` + `alloc` targets such as WASM,
//! kernels, embedded hosts, and in-memory test suites (via
//! [`MemoryUiSourceLoader`] or any custom [`UiSourceLoader`]).

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::ast::{
    ComponentDecl, ConstDecl, Element, ImportDecl, ImportItem, LiuiFile, Node, ObjectEntry,
    PropertyKind, PropertyValue, RawExpr, Span, SpreadExpr,
};
use crate::codegen::{
    is_builtin_widget, is_gui_widgets_import, is_ident_continue, is_ident_start, is_lira_keyword,
    is_valid_lira_ident, lower_to_lira_with_options, scan_string_segment,
    split_lambda_header_and_body, split_top_level_commas, LowerOptions,
};
use crate::error::{UiError, UiResult};
use crate::parser::parse;

/// Abstraction over `.liui` source storage for multi-file UI resolution.
///
/// Implementations provide virtual or host-backed file lookup and UTF-8 reads,
/// enabling multi-file `.liui` compilation in both `std` and `#![no_std]` +
/// `alloc` environments.
pub trait UiSourceLoader {
    /// Return `true` if a source file exists at `path`.
    fn exists(&self, path: &str) -> bool;

    /// Read the UTF-8 source text at `path`.
    fn read_to_string(&self, path: &str) -> Result<String, String>;
}

impl<T: UiSourceLoader + ?Sized> UiSourceLoader for &T {
    fn exists(&self, path: &str) -> bool {
        (**self).exists(path)
    }

    fn read_to_string(&self, path: &str) -> Result<String, String> {
        (**self).read_to_string(path)
    }
}

/// In-memory [`UiSourceLoader`] backed by a deterministic [`BTreeMap`].
///
/// Always available, including in `#![no_std]` + `alloc` builds. Virtual paths
/// are normalized so `./`, internal `..`, redundant `/`, trailing `/`, and `\`
/// separators resolve consistently (matching `lirac::MemorySourceLoader`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryUiSourceLoader {
    files: BTreeMap<String, String>,
}

impl MemoryUiSourceLoader {
    /// Create an empty in-memory `.liui` source loader.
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

impl UiSourceLoader for MemoryUiSourceLoader {
    fn exists(&self, path: &str) -> bool {
        self.files.contains_key(&normalize_virtual_path(path))
    }

    fn read_to_string(&self, path: &str) -> Result<String, String> {
        let normalized = normalize_virtual_path(path);
        self.files
            .get(&normalized)
            .cloned()
            .ok_or_else(|| format!("file not found: {path}"))
    }
}

/// Host filesystem [`UiSourceLoader`] backed by `std::fs`.
#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy, Default)]
pub struct FsUiSourceLoader;

#[cfg(feature = "std")]
impl UiSourceLoader for FsUiSourceLoader {
    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).is_file()
    }

    fn read_to_string(&self, path: &str) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }
}

/// Parse `source` (located at `source_file`) and recursively resolve any
/// `.liui` module imports via `loader`, returning a self-contained, hygienically
/// merged [`LiuiFile`] AST ready for [`lower_to_lira_with_options`].
///
/// Non-`.liui` imports (such as `std.*`, `gui.*`, and `.li` state/utility
/// modules) are preserved for `lirac`, with relative subdirectory `.li` imports
/// rebased when detected via `loader`.
pub fn resolve_liui_with_loader(
    source_file: &str,
    source: &str,
    loader: &dyn UiSourceLoader,
) -> UiResult<LiuiFile> {
    let mut resolver = LiuiResolver::new(source_file, loader);
    resolver.resolve_entry(source)
}

/// Parse `source` (located at `source_file`), recursively resolve any `.liui`
/// imports via `loader`, and lower the merged UI to Lira source code.
pub fn compile_to_lira_with_loader(
    source_file: &str,
    source: &str,
    loader: &dyn UiSourceLoader,
    options: &LowerOptions,
) -> UiResult<String> {
    let merged = resolve_liui_with_loader(source_file, source, loader)?;
    lower_to_lira_with_options(&merged, options)
}

/// Parse `source` (located on the host filesystem at `source_file`), resolve
/// any `.liui` imports via [`FsUiSourceLoader`], and lower to Lira source code.
#[cfg(feature = "std")]
pub fn compile_file_to_lira(
    source_file: &str,
    source: &str,
    options: &LowerOptions,
) -> UiResult<String> {
    compile_to_lira_with_loader(source_file, source, &FsUiSourceLoader, options)
}

// =============================================================================
// Portable Path Normalization & Joining (`#![no_std]` + `alloc`)
// =============================================================================

/// Normalize a virtual path: convert `\` to `/`, strip leading/internal `.`,
/// collapse duplicate `/`, strip trailing `/`, and resolve non-leading `..`.
pub(crate) fn normalize_virtual_path(path: &str) -> String {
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

/// Portable parent directory extraction on a normalized `/` path.
fn parent_dir(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let trimmed = if path == "/" {
        "/"
    } else {
        path.trim_end_matches('/')
    };
    match trimmed.rfind('/') {
        Some(0) => String::from("/"),
        Some(idx) => trimmed[..idx].to_string(),
        None => String::new(),
    }
}

/// Portable `/` path join producing a normalized path string.
fn join_path(base: &str, segment: &str) -> String {
    if segment.is_empty() {
        return normalize_virtual_path(base);
    }
    if base.is_empty() || segment.starts_with('/') {
        return normalize_virtual_path(segment);
    }
    if base == "/" {
        return normalize_virtual_path(&format!("/{}", segment.trim_start_matches('/')));
    }
    let trimmed_base = base.trim_end_matches('/');
    normalize_virtual_path(&format!("{trimmed_base}/{segment}"))
}

/// Return the relative Lira module path segments from `root_dir` to
/// `current_dir` when `current_dir` is a strict subdirectory of `root_dir` and
/// every segment is a valid non-keyword Lira identifier.
fn relative_subdir_segments(root_dir: &str, current_dir: &str) -> Option<Vec<String>> {
    if root_dir == current_dir {
        return None;
    }
    let suffix = if root_dir.is_empty() {
        if current_dir.starts_with('/') {
            return None;
        }
        current_dir
    } else if root_dir == "/" {
        current_dir.strip_prefix('/')?
    } else {
        current_dir.strip_prefix(root_dir)?.strip_prefix('/')?
    };
    if suffix.is_empty() {
        return None;
    }
    let segments: Vec<String> = suffix.split('/').map(String::from).collect();
    if segments
        .iter()
        .all(|s| is_valid_lira_ident(s) && !is_lira_keyword(s))
    {
        Some(segments)
    } else {
        None
    }
}

// =============================================================================
// Recursive Multi-File `.liui` Resolver & Hygienic Merger
// =============================================================================

#[derive(Debug)]
struct ResolvedModule {
    /// Exported local component name -> canonical component name.
    exported_components: BTreeMap<String, String>,
    /// Exported local const name -> canonical const name.
    exported_consts: BTreeMap<String, String>,
    /// Rewritten non-`.liui` Lira imports required by this module.
    lira_imports: Vec<ImportDecl>,
    /// Rewritten inline `script { ... }` blocks from this module.
    scripts: Vec<RawExpr>,
    /// Rewritten `const` declarations with canonical names.
    consts: Vec<ConstDecl>,
    /// Rewritten `component` declarations with canonical names.
    components: Vec<ComponentDecl>,
    /// Root element (retained only for entry module `0`; `None` for libraries).
    root: Option<Element>,
}

struct EntrySeeds {
    comps: Vec<String>,
    consts: Vec<String>,
    whole_modules: Vec<usize>,
}

struct LiuiResolver<'a> {
    loader: &'a dyn UiSourceLoader,
    root_file: String,
    root_dir: String,
    /// Canonical `.liui` path -> module ID in `modules`.
    path_to_id: BTreeMap<String, usize>,
    /// Loaded modules indexed by module ID (`0` = entry file).
    modules: Vec<Option<ResolvedModule>>,
    /// Active DFS loading stack of canonical paths for cycle detection.
    loading_stack: Vec<String>,
    /// Dependency-first topological order of module IDs.
    topo_order: Vec<usize>,
}

impl<'a> LiuiResolver<'a> {
    fn new(source_file: &str, loader: &'a dyn UiSourceLoader) -> Self {
        let root_file = normalize_virtual_path(source_file);
        let root_dir = parent_dir(&root_file);
        Self {
            loader,
            root_file,
            root_dir,
            path_to_id: BTreeMap::new(),
            modules: Vec::new(),
            loading_stack: Vec::new(),
            topo_order: Vec::new(),
        }
    }

    fn resolve_entry(&mut self, source: &str) -> UiResult<LiuiFile> {
        let parsed = parse(source)?;
        let entry_path = self.root_file.clone();
        let entry_id = self.alloc_module_slot(&entry_path);

        self.loading_stack.push(entry_path.clone());
        let resolved_res = self.resolve_parsed_module(entry_id, &entry_path, parsed, true);
        self.loading_stack.pop();

        let (entry_module, seeds) = resolved_res?;
        self.modules[entry_id] = Some(entry_module);
        self.topo_order.push(entry_id);

        Ok(self.assemble_merged_file(entry_id, seeds))
    }

    fn alloc_module_slot(&mut self, canonical_path: &str) -> usize {
        let id = self.modules.len();
        self.modules.push(None);
        if !canonical_path.is_empty() {
            self.path_to_id.insert(canonical_path.to_string(), id);
        }
        id
    }

    /// Resolve an import's module path against `.liui` files on `loader`.
    ///
    /// - `std.*` and `gui.*` prefixes NEVER resolve to `.liui` files.
    /// - Checks `<current_dir>/<path>.liui` then `<current_dir>/<path>/mod.liui`.
    /// - If not found in `current_dir` (and no matching `.li` file exists in
    ///   `current_dir`), falls back to `<root_dir>/<path>.liui` and
    ///   `<root_dir>/<path>/mod.liui` so nested component libraries can import
    ///   root-level themes or sibling trees using project-root dotted paths.
    fn resolve_liui_candidate(&self, current_dir: &str, path: &[String]) -> Option<String> {
        if path.is_empty() || matches!(path[0].as_str(), "std" | "gui") {
            return None;
        }
        let rel = path.join("/");

        if let Some(found) = self.probe_liui_in_dir(current_dir, &rel) {
            return Some(found);
        }

        if current_dir != self.root_dir && !self.has_lira_file_in_dir(current_dir, &rel) {
            if let Some(found) = self.probe_liui_in_dir(&self.root_dir, &rel) {
                return Some(found);
            }
        }

        None
    }

    fn probe_liui_in_dir(&self, dir: &str, rel: &str) -> Option<String> {
        let direct = join_path(dir, &format!("{rel}.liui"));
        if (!self.root_file.is_empty() && direct == self.root_file) || self.loader.exists(&direct) {
            return Some(direct);
        }
        let mod_file = join_path(dir, &format!("{rel}/mod.liui"));
        if (!self.root_file.is_empty() && mod_file == self.root_file)
            || self.loader.exists(&mod_file)
        {
            return Some(mod_file);
        }
        None
    }

    fn has_lira_file_in_dir(&self, dir: &str, rel: &str) -> bool {
        let direct = join_path(dir, &format!("{rel}.li"));
        if self.loader.exists(&direct) {
            return true;
        }
        let mod_file = join_path(dir, &format!("{rel}/mod.li"));
        self.loader.exists(&mod_file)
    }

    fn load_or_get_module(&mut self, canonical_path: &str, import_span: Span) -> UiResult<usize> {
        // Cycle detection runs before cache lookup so active chains always error.
        if let Some(cycle_start) = self.loading_stack.iter().position(|p| p == canonical_path) {
            let mut chain: Vec<&str> = self.loading_stack[cycle_start..]
                .iter()
                .map(String::as_str)
                .collect();
            chain.push(canonical_path);
            return Err(UiError::new(
                import_span,
                format!("Circular .liui import detected: {}", chain.join(" -> ")),
            ));
        }

        if let Some(&existing_id) = self.path_to_id.get(canonical_path) {
            return Ok(existing_id);
        }

        let source = self.loader.read_to_string(canonical_path).map_err(|err| {
            UiError::new(
                import_span,
                format!("Failed to read .liui module '{canonical_path}': {err}"),
            )
        })?;

        let parsed = parse(&source).map_err(|err| {
            UiError::new(
                err.span(),
                format!("In '{canonical_path}': {}", err.message),
            )
        })?;

        let mod_id = self.alloc_module_slot(canonical_path);
        self.loading_stack.push(canonical_path.to_string());
        let resolved_res = self.resolve_parsed_module(mod_id, canonical_path, parsed, false);
        self.loading_stack.pop();

        match resolved_res {
            Ok((module, _)) => {
                self.modules[mod_id] = Some(module);
                self.topo_order.push(mod_id);
                Ok(mod_id)
            }
            Err(err) => {
                // Remove partial slot mapping so failed loads are never cached.
                self.path_to_id.remove(canonical_path);
                Err(err)
            }
        }
    }

    fn resolve_parsed_module(
        &mut self,
        mod_id: usize,
        canonical_path: &str,
        mut parsed: LiuiFile,
        is_entry: bool,
    ) -> UiResult<(ResolvedModule, EntrySeeds)> {
        let current_dir = parent_dir(canonical_path);
        let mut comp_map: BTreeMap<String, String> = BTreeMap::new();
        let mut const_map: BTreeMap<String, String> = BTreeMap::new();
        let mut elem_alias_map: BTreeMap<String, String> = BTreeMap::new();
        let mut lira_imports: Vec<ImportDecl> = Vec::new();
        let mut seeds = EntrySeeds {
            comps: Vec::new(),
            consts: Vec::new(),
            whole_modules: Vec::new(),
        };

        // 1. Resolve every `import` declaration in source order.
        for imp in core::mem::take(&mut parsed.imports) {
            if let Some(target_path) = self.resolve_liui_candidate(&current_dir, &imp.path) {
                let dep_id = self.load_or_get_module(&target_path, imp.span)?;
                let dep_comps = self.module_ref(dep_id).exported_components.clone();
                let dep_consts = self.module_ref(dep_id).exported_consts.clone();
                let mod_display = imp.path.join(".");

                match &imp.items {
                    None => {
                        if is_entry {
                            seeds.whole_modules.push(dep_id);
                        }
                        for (name, canonical) in dep_comps {
                            bind_imported_symbol(&mut comp_map, &name, &canonical, imp.span)?;
                            if is_entry {
                                seeds.comps.push(canonical);
                            }
                        }
                        for (name, canonical) in dep_consts {
                            bind_imported_symbol(&mut const_map, &name, &canonical, imp.span)?;
                            if is_entry {
                                seeds.consts.push(canonical);
                            }
                        }
                    }
                    Some(items) => {
                        for item in items {
                            let local = item.alias.as_deref().unwrap_or(&item.name);
                            let found_comp = dep_comps.get(&item.name);
                            let found_const = dep_consts.get(&item.name);

                            if found_comp.is_none() && found_const.is_none() {
                                return Err(UiError::new(
                                    item.span,
                                    format!(
                                        "Symbol '{}' not found in .liui module '{mod_display}'",
                                        item.name
                                    ),
                                ));
                            }

                            if let Some(canonical) = found_comp {
                                bind_imported_symbol(&mut comp_map, local, canonical, item.span)?;
                                if is_entry {
                                    seeds.comps.push(canonical.clone());
                                }
                            }
                            if let Some(canonical) = found_const {
                                bind_imported_symbol(&mut const_map, local, canonical, item.span)?;
                                if is_entry {
                                    seeds.consts.push(canonical.clone());
                                }
                            }
                        }
                    }
                }
            } else {
                // Non-`.liui` import: preserve for `lirac`, rebasing local `.li`
                // subdirectory imports when detectable via `loader`.
                let rebased = self.rebase_lira_import(imp, &current_dir);
                if is_entry {
                    lira_imports.push(rebased);
                } else {
                    self.record_imported_module_lira_import(
                        rebased,
                        &mut elem_alias_map,
                        &mut const_map,
                        &mut lira_imports,
                    )?;
                }
            }
        }

        // 2. Register local `const` declarations and build canonical names.
        let mut exported_consts: BTreeMap<String, String> = BTreeMap::new();
        for decl in &parsed.consts {
            if exported_consts.contains_key(&decl.name) {
                return Err(UiError::new(
                    decl.span,
                    format!("Duplicate const declaration '{}'", decl.name),
                ));
            }
            if const_map.contains_key(&decl.name) {
                return Err(UiError::new(
                    decl.span,
                    format!(
                        "Duplicate const declaration '{}' conflicts with imported symbol",
                        decl.name
                    ),
                ));
            }
            let canonical = canonical_symbol(mod_id, &decl.name, is_entry);
            exported_consts.insert(decl.name.clone(), canonical.clone());
            const_map.insert(decl.name.clone(), canonical);
        }

        // 3. Register local `component` declarations and build canonical names.
        let mut exported_components: BTreeMap<String, String> = BTreeMap::new();
        for comp in &parsed.components {
            if exported_components.contains_key(&comp.name) {
                return Err(UiError::new(
                    comp.span,
                    format!("Duplicate component declaration '{}'", comp.name),
                ));
            }
            if comp_map.contains_key(&comp.name) {
                return Err(UiError::new(
                    comp.span,
                    format!(
                        "Duplicate component declaration '{}' conflicts with imported symbol",
                        comp.name
                    ),
                ));
            }
            let canonical = canonical_symbol(mod_id, &comp.name, is_entry);
            exported_components.insert(comp.name.clone(), canonical.clone());
            comp_map.insert(comp.name.clone(), canonical);
        }

        // 4. Hygienically rewrite the module's AST using its local scopes.
        // Drop identity mappings (`x -> x`) so rewriting is a fast no-op when
        // nothing in the module needs renaming.
        let const_rewrites: BTreeMap<String, String> =
            const_map.into_iter().filter(|(k, v)| k != v).collect();
        let comp_rewrites: BTreeMap<String, String> =
            comp_map.into_iter().filter(|(k, v)| k != v).collect();

        let rewriter = AstRewriter {
            comp_rewrites: &comp_rewrites,
            elem_aliases: &elem_alias_map,
            const_rewrites: &const_rewrites,
        };

        let mut scripts = parsed.scripts;
        for script in &mut scripts {
            rewriter.rewrite_raw_expr(script, &BTreeSet::new());
        }

        let mut consts = parsed.consts;
        for decl in &mut consts {
            if let Some(canonical) = exported_consts.get(&decl.name) {
                decl.name = canonical.clone();
            }
            if !is_entry {
                decl.exported = false;
            }
            rewriter.rewrite_property_value(&mut decl.value, None, &BTreeSet::new());
        }

        let mut components = parsed.components;
        for comp in &mut components {
            let orig_name = comp.name.clone();
            if let Some(canonical) = exported_components.get(&orig_name) {
                comp.name = canonical.clone();
            }
            rewriter.rewrite_component(comp, &orig_name);
        }

        let root = if is_entry {
            parsed.root.map(|mut el| {
                rewriter.rewrite_element(&mut el, None, &BTreeSet::new());
                el
            })
        } else {
            // Imported `.liui` files act as component/theme libraries; ignore
            // any preview/demo `root` element they may contain.
            None
        };

        Ok((
            ResolvedModule {
                exported_components,
                exported_consts,
                lira_imports,
                scripts,
                consts,
                components,
                root,
            },
            seeds,
        ))
    }

    fn rebase_lira_import(&self, mut imp: ImportDecl, current_dir: &str) -> ImportDecl {
        if imp.path.is_empty() || matches!(imp.path[0].as_str(), "std" | "gui") {
            return imp;
        }
        if let Some(prefix) = relative_subdir_segments(&self.root_dir, current_dir) {
            let rel = imp.path.join("/");
            if self.has_lira_file_in_dir(current_dir, &rel) {
                let mut rebased_path = prefix;
                rebased_path.extend(imp.path);
                imp.path = rebased_path;
            }
        }
        imp
    }

    /// Normalize non-`.liui` Lira imports inside an imported `.liui` module so
    /// aliases (`import state.{counter as s}`, `import gui.widgets.{Button as Btn}`)
    /// stay scoped to that module instead of colliding or leaking into the
    /// importer's namespace.
    fn record_imported_module_lira_import(
        &self,
        mut imp: ImportDecl,
        elem_alias_map: &mut BTreeMap<String, String>,
        const_map: &mut BTreeMap<String, String>,
        lira_imports: &mut Vec<ImportDecl>,
    ) -> UiResult<()> {
        let is_gui_widgets = is_gui_widgets_import(&imp);
        if let Some(items) = &mut imp.items {
            for item in items.iter_mut() {
                if let Some(alias) = item.alias.take() {
                    if is_gui_widgets && is_builtin_widget(&item.name) {
                        bind_imported_symbol(elem_alias_map, &alias, &item.name, item.span)?;
                    } else {
                        bind_imported_symbol(elem_alias_map, &alias, &item.name, item.span)?;
                        bind_imported_symbol(const_map, &alias, &item.name, item.span)?;
                    }
                }
            }
        }
        if !is_gui_widgets {
            lira_imports.push(imp);
        }
        Ok(())
    }

    fn module_ref(&self, id: usize) -> &ResolvedModule {
        self.modules[id]
            .as_ref()
            .expect("resolved module must be populated before lookup")
    }

    fn assemble_merged_file(&mut self, entry_id: usize, seeds: EntrySeeds) -> LiuiFile {
        // Index every canonical component and const by owner `(mod_id, index)`.
        let mut comp_owner: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let mut const_owner: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for &mod_id in &self.topo_order {
            let m = self.module_ref(mod_id);
            for (idx, comp) in m.components.iter().enumerate() {
                comp_owner.insert(comp.name.clone(), (mod_id, idx));
            }
            for (idx, decl) in m.consts.iter().enumerate() {
                const_owner.insert(decl.name.clone(), (mod_id, idx));
            }
        }

        // BFS reachability from entry module + directly selected imports.
        let mut reachable_modules: BTreeSet<usize> = BTreeSet::new();
        let mut reachable_comps: BTreeSet<String> = BTreeSet::new();
        let mut reachable_consts: BTreeSet<String> = BTreeSet::new();
        let mut queue_modules: VecDeque<usize> = VecDeque::new();
        let mut queue_comps: VecDeque<String> = VecDeque::new();
        let mut queue_consts: VecDeque<String> = VecDeque::new();

        let enqueue_module = |id: usize, set: &mut BTreeSet<usize>, queue: &mut VecDeque<usize>| {
            if set.insert(id) {
                queue.push_back(id);
            }
        };
        let enqueue_comp =
            |name: &str, set: &mut BTreeSet<String>, queue: &mut VecDeque<String>| {
                if set.insert(name.to_string()) {
                    queue.push_back(name.to_string());
                }
            };
        let enqueue_const =
            |name: &str, set: &mut BTreeSet<String>, queue: &mut VecDeque<String>| {
                if set.insert(name.to_string()) {
                    queue.push_back(name.to_string());
                }
            };

        enqueue_module(entry_id, &mut reachable_modules, &mut queue_modules);
        for dep_id in seeds.whole_modules {
            enqueue_module(dep_id, &mut reachable_modules, &mut queue_modules);
        }
        for name in seeds.comps {
            if comp_owner.contains_key(&name) {
                enqueue_comp(&name, &mut reachable_comps, &mut queue_comps);
            }
        }
        for name in seeds.consts {
            if const_owner.contains_key(&name) {
                enqueue_const(&name, &mut reachable_consts, &mut queue_consts);
            }
        }

        {
            let entry = self.module_ref(entry_id);
            for comp in &entry.components {
                enqueue_comp(&comp.name, &mut reachable_comps, &mut queue_comps);
            }
            for decl in &entry.consts {
                enqueue_const(&decl.name, &mut reachable_consts, &mut queue_consts);
            }
            if let Some(root) = &entry.root {
                let mut refs = SymbolRefs::default();
                collect_element_refs(root, &mut refs);
                for c in refs.elements {
                    if comp_owner.contains_key(&c) {
                        enqueue_comp(&c, &mut reachable_comps, &mut queue_comps);
                    }
                }
                for k in refs.idents {
                    if const_owner.contains_key(&k) {
                        enqueue_const(&k, &mut reachable_consts, &mut queue_consts);
                    }
                }
            }
        }

        while !queue_modules.is_empty() || !queue_comps.is_empty() || !queue_consts.is_empty() {
            while let Some(mod_id) = queue_modules.pop_front() {
                let m = self.module_ref(mod_id);
                let mut refs = SymbolRefs::default();
                for script in &m.scripts {
                    collect_raw_expr_idents(&script.source, &mut refs.idents);
                }
                for k in refs.idents {
                    if const_owner.contains_key(&k) {
                        enqueue_const(&k, &mut reachable_consts, &mut queue_consts);
                    }
                }
            }

            while let Some(comp_name) = queue_comps.pop_front() {
                if let Some(&(mod_id, idx)) = comp_owner.get(&comp_name) {
                    enqueue_module(mod_id, &mut reachable_modules, &mut queue_modules);
                    let comp = &self.module_ref(mod_id).components[idx];
                    let mut refs = SymbolRefs::default();
                    collect_component_refs(comp, &mut refs);
                    for c in refs.elements {
                        if comp_owner.contains_key(&c) {
                            enqueue_comp(&c, &mut reachable_comps, &mut queue_comps);
                        }
                    }
                    for k in refs.idents {
                        if const_owner.contains_key(&k) {
                            enqueue_const(&k, &mut reachable_consts, &mut queue_consts);
                        }
                    }
                }
            }

            while let Some(const_name) = queue_consts.pop_front() {
                if let Some(&(mod_id, idx)) = const_owner.get(&const_name) {
                    enqueue_module(mod_id, &mut reachable_modules, &mut queue_modules);
                    let decl = &self.module_ref(mod_id).consts[idx];
                    let mut refs = SymbolRefs::default();
                    collect_property_value_refs(&decl.value, &mut refs);
                    for c in refs.elements {
                        if comp_owner.contains_key(&c) {
                            enqueue_comp(&c, &mut reachable_comps, &mut queue_comps);
                        }
                    }
                    for k in refs.idents {
                        if const_owner.contains_key(&k) {
                            enqueue_const(&k, &mut reachable_consts, &mut queue_consts);
                        }
                    }
                }
            }
        }

        // Emit merged sections in dependency-first topological order.
        let mut merged_imports: Vec<ImportDecl> = Vec::new();
        let mut merged_scripts: Vec<RawExpr> = Vec::new();
        let mut merged_consts: Vec<ConstDecl> = Vec::new();
        let mut merged_components: Vec<ComponentDecl> = Vec::new();
        let mut merged_root: Option<Element> = None;

        for &mod_id in &self.topo_order {
            let Some(m) = self.modules[mod_id].take() else {
                continue;
            };
            if reachable_modules.contains(&mod_id) {
                merged_imports.extend(m.lira_imports);
                merged_scripts.extend(m.scripts);
            }
            for decl in m.consts {
                if reachable_consts.contains(&decl.name) {
                    merged_consts.push(decl);
                }
            }
            for comp in m.components {
                if reachable_comps.contains(&comp.name) {
                    merged_components.push(comp);
                }
            }
            if mod_id == entry_id {
                merged_root = m.root;
            }
        }

        LiuiFile {
            imports: dedup_lira_imports(merged_imports),
            scripts: merged_scripts,
            consts: merged_consts,
            components: merged_components,
            root: merged_root,
        }
    }
}

fn canonical_symbol(mod_id: usize, name: &str, is_entry: bool) -> String {
    if is_entry {
        name.to_string()
    } else {
        format!("__m{mod_id}__{name}")
    }
}

fn bind_imported_symbol(
    map: &mut BTreeMap<String, String>,
    local: &str,
    canonical: &str,
    span: Span,
) -> UiResult<()> {
    if let Some(existing) = map.get(local) {
        if existing != canonical {
            return Err(UiError::new(
                span,
                format!("Duplicate imported symbol '{local}'"),
            ));
        }
        return Ok(());
    }
    map.insert(local.to_string(), canonical.to_string());
    Ok(())
}

/// Merge and deduplicate non-`.liui` Lira imports in deterministic order.
fn dedup_lira_imports(imports: Vec<ImportDecl>) -> Vec<ImportDecl> {
    struct PathBucket {
        path: Vec<String>,
        whole_span: Option<Span>,
        items_span: Option<Span>,
        items: Vec<ImportItem>,
    }

    let mut buckets: Vec<PathBucket> = Vec::new();
    let mut path_index: BTreeMap<Vec<String>, usize> = BTreeMap::new();

    for imp in imports {
        let idx = if let Some(&idx) = path_index.get(&imp.path) {
            idx
        } else {
            let idx = buckets.len();
            path_index.insert(imp.path.clone(), idx);
            buckets.push(PathBucket {
                path: imp.path,
                whole_span: None,
                items_span: None,
                items: Vec::new(),
            });
            idx
        };
        let bucket = &mut buckets[idx];
        match imp.items {
            None => {
                if bucket.whole_span.is_none() {
                    bucket.whole_span = Some(imp.span);
                }
            }
            Some(items) => {
                if bucket.items_span.is_none() {
                    bucket.items_span = Some(imp.span);
                }
                for item in items {
                    let already = bucket
                        .items
                        .iter()
                        .any(|i| i.name == item.name && i.alias == item.alias);
                    if !already {
                        bucket.items.push(item);
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for bucket in buckets {
        if let Some(span) = bucket.whole_span {
            out.push(ImportDecl {
                path: bucket.path.clone(),
                items: None,
                span,
            });
            // Keep any aliased items (e.g., `import foo.{bar as baz}`) so
            // codegen still emits their alias bindings.
            let aliased: Vec<ImportItem> = bucket
                .items
                .into_iter()
                .filter(|item| item.alias.is_some())
                .collect();
            if !aliased.is_empty() {
                out.push(ImportDecl {
                    path: bucket.path,
                    items: Some(aliased),
                    span: bucket.items_span.unwrap_or(span),
                });
            }
        } else if !bucket.items.is_empty() {
            out.push(ImportDecl {
                path: bucket.path,
                items: Some(bucket.items),
                span: bucket.items_span.unwrap_or(Span::new(1, 1)),
            });
        }
    }
    out
}

// =============================================================================
// Hygienic AST Rewriter
// =============================================================================

struct AstRewriter<'a> {
    comp_rewrites: &'a BTreeMap<String, String>,
    elem_aliases: &'a BTreeMap<String, String>,
    const_rewrites: &'a BTreeMap<String, String>,
}

impl<'a> AstRewriter<'a> {
    fn rewrite_component(&self, comp: &mut ComponentDecl, orig_name: &str) {
        let mut base_shadowed = BTreeSet::new();
        base_shadowed.insert(String::from("props"));
        base_shadowed.insert(String::from("state"));
        base_shadowed.insert(String::from("computed"));

        for prop in &mut comp.props {
            if let Some(default) = &mut prop.default {
                self.rewrite_raw_expr(default, &BTreeSet::new());
            }
        }
        for field in &mut comp.state {
            self.rewrite_raw_expr(&mut field.initial, &base_shadowed);
        }
        for computed in &mut comp.computed {
            self.rewrite_raw_expr(&mut computed.expr, &base_shadowed);
        }
        for method in &mut comp.methods {
            let mut shadowed = base_shadowed.clone();
            for param in extract_param_names(&method.params.source) {
                shadowed.insert(param);
            }
            self.rewrite_raw_expr(&mut method.body, &shadowed);
        }
        for hook in &mut comp.lifecycle {
            let mut shadowed = base_shadowed.clone();
            if let Some(param) = &hook.param {
                shadowed.insert(param.clone());
            }
            self.rewrite_raw_expr(&mut hook.body, &shadowed);
        }
        for node in &mut comp.template {
            self.rewrite_node(node, Some(orig_name), &base_shadowed);
        }
    }

    fn rewrite_node(
        &self,
        node: &mut Node,
        current_comp: Option<&str>,
        shadowed: &BTreeSet<String>,
    ) {
        match node {
            Node::Element(el) => self.rewrite_element(el, current_comp, shadowed),
            Node::If(dir) => {
                self.rewrite_raw_expr(&mut dir.condition, shadowed);
                for n in &mut dir.then_branch {
                    self.rewrite_node(n, current_comp, shadowed);
                }
                for branch in &mut dir.else_if_branches {
                    self.rewrite_raw_expr(&mut branch.condition, shadowed);
                    for n in &mut branch.body {
                        self.rewrite_node(n, current_comp, shadowed);
                    }
                }
                if let Some(else_branch) = &mut dir.else_branch {
                    for n in else_branch {
                        self.rewrite_node(n, current_comp, shadowed);
                    }
                }
            }
            Node::For(dir) => {
                // Rewrite iterable in outer scope before introducing loop bindings.
                self.rewrite_raw_expr(&mut dir.iterable, shadowed);
                let mut inner_shadowed = shadowed.clone();
                inner_shadowed.insert(dir.item.clone());
                if let Some(idx) = &dir.index {
                    inner_shadowed.insert(idx.clone());
                }
                for n in &mut dir.body {
                    self.rewrite_node(n, current_comp, &inner_shadowed);
                }
            }
            Node::When(dir) => {
                self.rewrite_raw_expr(&mut dir.subject, shadowed);
                for arm in &mut dir.arms {
                    let mut arm_shadowed = shadowed.clone();
                    let pat = arm.pattern.source.trim();
                    if is_valid_lira_ident(pat)
                        && !is_lira_keyword(pat)
                        && pat != "_"
                        && pat.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                    {
                        arm_shadowed.insert(pat.to_string());
                    }
                    if let Some(guard) = &mut arm.guard {
                        self.rewrite_raw_expr(guard, &arm_shadowed);
                    }
                    self.rewrite_node(&mut arm.body, current_comp, &arm_shadowed);
                }
            }
            Node::Slot(dir) => {
                for n in &mut dir.children {
                    self.rewrite_node(n, current_comp, shadowed);
                }
            }
            Node::Fragment(dir) => {
                if let Some(key) = &mut dir.key {
                    self.rewrite_property_value(key, current_comp, shadowed);
                }
                for n in &mut dir.children {
                    self.rewrite_node(n, current_comp, shadowed);
                }
            }
            Node::Expr(raw) => self.rewrite_raw_expr(raw, shadowed),
        }
    }

    fn rewrite_element(
        &self,
        el: &mut Element,
        current_comp: Option<&str>,
        shadowed: &BTreeSet<String>,
    ) {
        if el.name != "Window" {
            let skip_self_builtin =
                current_comp == Some(el.name.as_str()) && is_builtin_widget(&el.name);
            if !skip_self_builtin {
                if let Some(canonical) = self.comp_rewrites.get(&el.name) {
                    el.name = canonical.clone();
                } else if let Some(target) = self.elem_aliases.get(&el.name) {
                    el.name = target.clone();
                }
            }
        }

        for prop in &mut el.properties {
            match &mut prop.kind {
                PropertyKind::Named { value, .. } => {
                    self.rewrite_property_value(value, current_comp, shadowed);
                }
                PropertyKind::Spread(spread) => self.rewrite_spread(spread, shadowed),
            }
        }

        for child in &mut el.children {
            self.rewrite_node(child, current_comp, shadowed);
        }

        for anim in &mut el.animations {
            self.rewrite_property_value(&mut anim.config, current_comp, shadowed);
        }
    }

    fn rewrite_property_value(
        &self,
        val: &mut PropertyValue,
        current_comp: Option<&str>,
        shadowed: &BTreeSet<String>,
    ) {
        match val {
            PropertyValue::String(_)
            | PropertyValue::Int(_)
            | PropertyValue::Float(_)
            | PropertyValue::Bool(_)
            | PropertyValue::Null => {}
            PropertyValue::Object(entries) => {
                for entry in entries {
                    match entry {
                        ObjectEntry::Pair { value, .. } => {
                            self.rewrite_property_value(value, current_comp, shadowed);
                        }
                        ObjectEntry::Spread { spread, .. } => {
                            self.rewrite_spread(spread, shadowed);
                        }
                    }
                }
            }
            PropertyValue::Array(items) => {
                for item in items {
                    self.rewrite_property_value(item, current_comp, shadowed);
                }
            }
            PropertyValue::Binding(raw) => self.rewrite_raw_expr(raw, shadowed),
            PropertyValue::TwoWayBinding { target, modifiers } => {
                self.rewrite_raw_expr(target, shadowed);
                for modifier in modifiers {
                    for arg in &mut modifier.args {
                        self.rewrite_raw_expr(arg, shadowed);
                    }
                }
            }
            PropertyValue::Lambda(raw) => self.rewrite_lambda(raw, shadowed),
            PropertyValue::Reference(raw) => self.rewrite_dotted_reference(raw, shadowed),
            PropertyValue::Element(el) => self.rewrite_element(el, current_comp, shadowed),
        }
    }

    fn rewrite_spread(&self, spread: &mut SpreadExpr, shadowed: &BTreeSet<String>) {
        match spread {
            SpreadExpr::Reference(raw) => self.rewrite_dotted_reference(raw, shadowed),
            SpreadExpr::Binding(raw) => self.rewrite_raw_expr(raw, shadowed),
        }
    }

    fn rewrite_dotted_reference(&self, raw: &mut RawExpr, shadowed: &BTreeSet<String>) {
        if self.const_rewrites.is_empty() {
            return;
        }
        let trimmed = raw.source.trim();
        let (head, tail) = match trimmed.find('.') {
            Some(dot) => (&trimmed[..dot], &trimmed[dot..]),
            None => (trimmed, ""),
        };
        if shadowed.contains(head) {
            return;
        }
        if let Some(replacement) = self.const_rewrites.get(head) {
            raw.source = format!("{replacement}{tail}");
        }
    }

    fn rewrite_lambda(&self, raw: &mut RawExpr, shadowed: &BTreeSet<String>) {
        if self.const_rewrites.is_empty() {
            return;
        }
        let trimmed = raw.source.trim();
        let Some((params_src, body_src)) = split_lambda_header_and_body(trimmed) else {
            self.rewrite_raw_expr(raw, shadowed);
            return;
        };
        let mut inner_shadowed = shadowed.clone();
        for param in extract_param_names(params_src) {
            inner_shadowed.insert(param);
        }
        let rewritten_body = rewrite_ident_refs(body_src, self.const_rewrites, &inner_shadowed);
        let header = if params_src.is_empty() {
            String::from("||")
        } else {
            format!("|{params_src}|")
        };
        raw.source = format!("{header}{rewritten_body}");
    }

    fn rewrite_raw_expr(&self, raw: &mut RawExpr, shadowed: &BTreeSet<String>) {
        if self.const_rewrites.is_empty() {
            return;
        }
        raw.source = rewrite_ident_refs(&raw.source, self.const_rewrites, shadowed);
    }
}

fn extract_param_names(params_src: &str) -> Vec<String> {
    if params_src.trim().is_empty() {
        return Vec::new();
    }
    let mut names = Vec::new();
    for part in split_top_level_commas(params_src) {
        let name = part.split(':').next().unwrap_or("").trim();
        if is_valid_lira_ident(name) && !is_lira_keyword(name) {
            names.push(name.to_string());
        }
    }
    names
}

/// Token-aware identifier rewrite preserving comments, char literals, plain
/// string literal text (while rewriting inside `${...}` template interpolations),
/// `.field` accesses, declaration names, local `let`/`var`/`const`/`for`
/// bindings, and `key: value` / `param: Type` keys.
fn rewrite_ident_refs(
    src: &str,
    replacements: &BTreeMap<String, String>,
    shadowed: &BTreeSet<String>,
) -> String {
    if replacements.is_empty() {
        return src.to_string();
    }

    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut interp_brace_depths: Vec<usize> = Vec::new();
    let mut block_scopes: Vec<BTreeSet<String>> = alloc::vec![BTreeSet::new()];
    let mut pending_local: Option<String> = None;
    let mut pending_for_binding: Option<String> = None;
    let mut prev_non_ws: Option<u8> = None;
    let mut prev_word: Option<&str> = None;

    while i < len {
        if bytes[i] == b'}' && !interp_brace_depths.is_empty() {
            if let Some(depth) = interp_brace_depths.last_mut() {
                if *depth == 0 {
                    interp_brace_depths.pop();
                    out.push('}');
                    i += 1;
                    i = scan_string_segment(src, i, &mut out, &mut interp_brace_depths);
                    prev_non_ws = Some(b'"');
                    prev_word = None;
                    continue;
                }
                *depth -= 1;
            }
            out.push('}');
            prev_non_ws = Some(b'}');
            prev_word = None;
            i += 1;
            continue;
        }
        if bytes[i] == b'{' && !interp_brace_depths.is_empty() {
            if let Some(depth) = interp_brace_depths.last_mut() {
                *depth += 1;
            }
            out.push('{');
            prev_non_ws = Some(b'{');
            prev_word = None;
            i += 1;
            continue;
        }

        // Line comment `// ...`
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&src[start..i]);
            continue;
        }

        // Block comment `/* ... */`
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            out.push_str(&src[start..i]);
            continue;
        }

        // Char literal `'...'`
        if bytes[i] == b'\'' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&src[start..i]);
            prev_non_ws = Some(b'\'');
            prev_word = None;
            continue;
        }

        // String literal `"..."` (re-enters expression mode inside `${...}`).
        if bytes[i] == b'"' {
            out.push('"');
            i += 1;
            let depth_before = interp_brace_depths.len();
            i = scan_string_segment(src, i, &mut out, &mut interp_brace_depths);
            prev_non_ws = if interp_brace_depths.len() > depth_before {
                Some(b'{')
            } else {
                Some(b'"')
            };
            prev_word = None;
            continue;
        }

        if bytes[i].is_ascii_whitespace() {
            if bytes[i] == b'\n' {
                if let Some(name) = pending_local.take() {
                    if let Some(scope) = block_scopes.last_mut() {
                        scope.insert(name);
                    }
                }
            }
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }

        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &src[start..i];

            let preceded_by_dot = prev_non_ws == Some(b'.');
            let preceded_by_decl_kw = matches!(
                prev_word,
                Some(
                    "let"
                        | "var"
                        | "const"
                        | "fn"
                        | "class"
                        | "struct"
                        | "enum"
                        | "interface"
                        | "trait"
                        | "type"
                        | "for"
                        | "import"
                        | "as"
                )
            );
            let followed_by_single_colon = {
                let mut j = i;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                j < len && bytes[j] == b':' && (j + 1 >= len || bytes[j + 1] != b':')
            };

            if matches!(prev_word, Some("let" | "var" | "const")) && !preceded_by_dot {
                pending_local = Some(ident.to_string());
            } else if prev_word == Some("for") && !preceded_by_dot {
                pending_for_binding = Some(ident.to_string());
            }

            let is_shadowed =
                shadowed.contains(ident) || block_scopes.iter().any(|s| s.contains(ident));

            if !preceded_by_dot && !preceded_by_decl_kw && !followed_by_single_colon && !is_shadowed
            {
                if let Some(replacement) = replacements.get(ident) {
                    out.push_str(replacement);
                    prev_non_ws = Some(b'a');
                    prev_word = Some(ident);
                    continue;
                }
            }

            out.push_str(ident);
            prev_non_ws = Some(b'a');
            prev_word = Some(ident);
            continue;
        }

        if interp_brace_depths.is_empty() {
            match bytes[i] {
                b';' => {
                    if let Some(name) = pending_local.take() {
                        if let Some(scope) = block_scopes.last_mut() {
                            scope.insert(name);
                        }
                    }
                }
                b'{' => {
                    if let Some(name) = pending_local.take() {
                        if let Some(scope) = block_scopes.last_mut() {
                            scope.insert(name);
                        }
                    }
                    let mut new_scope = BTreeSet::new();
                    if let Some(for_name) = pending_for_binding.take() {
                        new_scope.insert(for_name);
                    }
                    block_scopes.push(new_scope);
                }
                b'}' => {
                    pending_local = None;
                    if block_scopes.len() > 1 {
                        block_scopes.pop();
                    }
                }
                _ => {}
            }
        }

        let ch = src[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        prev_non_ws = Some(bytes[i]);
        prev_word = None;
        i += ch.len_utf8();
    }

    out
}

// =============================================================================
// Reachability Reference Collector
// =============================================================================

#[derive(Default)]
struct SymbolRefs {
    elements: BTreeSet<String>,
    idents: BTreeSet<String>,
}

fn collect_component_refs(comp: &ComponentDecl, refs: &mut SymbolRefs) {
    for prop in &comp.props {
        if let Some(default) = &prop.default {
            collect_raw_expr_idents(&default.source, &mut refs.idents);
        }
    }
    for field in &comp.state {
        collect_raw_expr_idents(&field.initial.source, &mut refs.idents);
    }
    for computed in &comp.computed {
        collect_raw_expr_idents(&computed.expr.source, &mut refs.idents);
    }
    for method in &comp.methods {
        collect_raw_expr_idents(&method.body.source, &mut refs.idents);
    }
    for hook in &comp.lifecycle {
        collect_raw_expr_idents(&hook.body.source, &mut refs.idents);
    }
    for node in &comp.template {
        collect_node_refs(node, refs);
    }
}

fn collect_node_refs(node: &Node, refs: &mut SymbolRefs) {
    match node {
        Node::Element(el) => collect_element_refs(el, refs),
        Node::If(dir) => {
            collect_raw_expr_idents(&dir.condition.source, &mut refs.idents);
            for n in &dir.then_branch {
                collect_node_refs(n, refs);
            }
            for branch in &dir.else_if_branches {
                collect_raw_expr_idents(&branch.condition.source, &mut refs.idents);
                for n in &branch.body {
                    collect_node_refs(n, refs);
                }
            }
            if let Some(else_branch) = &dir.else_branch {
                for n in else_branch {
                    collect_node_refs(n, refs);
                }
            }
        }
        Node::For(dir) => {
            collect_raw_expr_idents(&dir.iterable.source, &mut refs.idents);
            for n in &dir.body {
                collect_node_refs(n, refs);
            }
        }
        Node::When(dir) => {
            collect_raw_expr_idents(&dir.subject.source, &mut refs.idents);
            for arm in &dir.arms {
                if let Some(guard) = &arm.guard {
                    collect_raw_expr_idents(&guard.source, &mut refs.idents);
                }
                collect_node_refs(&arm.body, refs);
            }
        }
        Node::Slot(dir) => {
            for n in &dir.children {
                collect_node_refs(n, refs);
            }
        }
        Node::Fragment(dir) => {
            if let Some(key) = &dir.key {
                collect_property_value_refs(key, refs);
            }
            for n in &dir.children {
                collect_node_refs(n, refs);
            }
        }
        Node::Expr(raw) => collect_raw_expr_idents(&raw.source, &mut refs.idents),
    }
}

fn collect_element_refs(el: &Element, refs: &mut SymbolRefs) {
    refs.elements.insert(el.name.clone());
    for prop in &el.properties {
        match &prop.kind {
            PropertyKind::Named { value, .. } => collect_property_value_refs(value, refs),
            PropertyKind::Spread(spread) => collect_spread_refs(spread, refs),
        }
    }
    for child in &el.children {
        collect_node_refs(child, refs);
    }
    for anim in &el.animations {
        collect_property_value_refs(&anim.config, refs);
    }
}

fn collect_property_value_refs(val: &PropertyValue, refs: &mut SymbolRefs) {
    match val {
        PropertyValue::String(_)
        | PropertyValue::Int(_)
        | PropertyValue::Float(_)
        | PropertyValue::Bool(_)
        | PropertyValue::Null => {}
        PropertyValue::Object(entries) => {
            for entry in entries {
                match entry {
                    ObjectEntry::Pair { value, .. } => collect_property_value_refs(value, refs),
                    ObjectEntry::Spread { spread, .. } => collect_spread_refs(spread, refs),
                }
            }
        }
        PropertyValue::Array(items) => {
            for item in items {
                collect_property_value_refs(item, refs);
            }
        }
        PropertyValue::Binding(raw) | PropertyValue::Lambda(raw) => {
            collect_raw_expr_idents(&raw.source, &mut refs.idents);
        }
        PropertyValue::TwoWayBinding { target, modifiers } => {
            collect_raw_expr_idents(&target.source, &mut refs.idents);
            for modifier in modifiers {
                for arg in &modifier.args {
                    collect_raw_expr_idents(&arg.source, &mut refs.idents);
                }
            }
        }
        PropertyValue::Reference(raw) => {
            let head = raw.source.trim().split('.').next().unwrap_or("");
            if !head.is_empty() {
                refs.idents.insert(head.to_string());
            }
        }
        PropertyValue::Element(el) => collect_element_refs(el, refs),
    }
}

fn collect_spread_refs(spread: &SpreadExpr, refs: &mut SymbolRefs) {
    match spread {
        SpreadExpr::Reference(raw) => {
            let head = raw.source.trim().split('.').next().unwrap_or("");
            if !head.is_empty() {
                refs.idents.insert(head.to_string());
            }
        }
        SpreadExpr::Binding(raw) => collect_raw_expr_idents(&raw.source, &mut refs.idents),
    }
}

fn collect_raw_expr_idents(src: &str, out: &mut BTreeSet<String>) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut interp_brace_depths: Vec<usize> = Vec::new();
    let mut scratch = String::new();

    while i < len {
        if bytes[i] == b'}' && !interp_brace_depths.is_empty() {
            if let Some(depth) = interp_brace_depths.last_mut() {
                if *depth == 0 {
                    interp_brace_depths.pop();
                    i += 1;
                    scratch.clear();
                    i = scan_string_segment(src, i, &mut scratch, &mut interp_brace_depths);
                    continue;
                }
                *depth -= 1;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'{' && !interp_brace_depths.is_empty() {
            if let Some(depth) = interp_brace_depths.last_mut() {
                *depth += 1;
            }
            i += 1;
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        if bytes[i] == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i] == b'"' {
            i += 1;
            scratch.clear();
            i = scan_string_segment(src, i, &mut scratch, &mut interp_brace_depths);
            continue;
        }
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            out.insert(src[start..i].to_string());
            continue;
        }
        let ch = src[i..].chars().next().unwrap_or('\0');
        i += ch.len_utf8();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_loader_normalizes_paths_consistently() {
        let mut loader = MemoryUiSourceLoader::new();
        assert!(loader.is_empty());
        assert_eq!(loader.len(), 0);

        loader.insert("./components\\sub/../card.liui/", "component Card {}");
        assert_eq!(loader.len(), 1);
        assert!(!loader.is_empty());
        assert!(loader.exists("components/card.liui"));
        assert!(loader.exists("./components/card.liui"));
        assert!(loader.exists("components\\card.liui"));
        assert!(loader.exists("components/./foo/../card.liui"));
        assert_eq!(
            loader.read_to_string("components/card.liui").unwrap(),
            "component Card {}"
        );

        let loader = loader.with_file("///app/ui/../theme.liui//", "const accent = \"#fff\"");
        assert!(loader.exists("/app/theme.liui"));
        assert_eq!(
            loader.read_to_string("/app/./theme.liui").unwrap(),
            "const accent = \"#fff\""
        );
        assert!(!loader.exists("missing.liui"));
        assert!(loader.read_to_string("missing.liui").is_err());
    }

    #[test]
    fn no_std_resolves_components_aliases_consts_and_mod_liui() {
        let loader = MemoryUiSourceLoader::new()
            .with_file(
                "theme.liui",
                r##"
export const theme = {
    primary: "#007AFF"
}
"##,
            )
            .with_file(
                "components/mod.liui",
                r#"
import theme.{theme}

component SecretBadge {
    props { text: string }
    Label { text: ${props.text}, style: { color: theme.primary } }
}

component ActionButton {
    props { label: string }
    HBox {
        SecretBadge { text: "!" }
        Button { text: ${props.label} }
    }
}

component UnusedDialog {
    Modal { title: "Unused" }
}
"#,
            );

        let app_src = r#"
import components.{ActionButton as PrimaryButton}
import theme.{theme as appTheme}

Window {
    title: "NoStd"
    VBox {
        PrimaryButton { label: "Go" }
        Label { text: ${appTheme.primary} }
    }
}
"#;
        let merged = resolve_liui_with_loader("app.liui", app_src, &loader)
            .expect("should resolve multi-file .liui in no_std");

        // `UnusedDialog` was not selected or referenced -> pruned.
        assert_eq!(merged.components.len(), 2);
        assert!(merged
            .components
            .iter()
            .any(|c| c.name.ends_with("__SecretBadge")));
        assert!(merged
            .components
            .iter()
            .any(|c| c.name.ends_with("__ActionButton")));
        assert!(!merged
            .components
            .iter()
            .any(|c| c.name.contains("UnusedDialog")));
        assert_eq!(merged.consts.len(), 1);

        let lira =
            compile_to_lira_with_loader("app.liui", app_src, &loader, &LowerOptions::default())
                .expect("should lower multi-file .liui in no_std");
        assert!(lira.contains("pub fn __liui_component___m1__ActionButton"));
        assert!(lira.contains("pub fn __liui_component___m1__SecretBadge"));
        assert!(lira.contains("pub fn build_ui() -> Window"));
    }

    #[test]
    fn detects_circular_imports_with_span() {
        let loader = MemoryUiSourceLoader::new()
            .with_file("a.liui", "import b.{B}\ncomponent A { B {} }\n")
            .with_file("b.liui", "\nimport a.{A}\ncomponent B { A {} }\n");

        let err =
            resolve_liui_with_loader("a.liui", "import b.{B}\ncomponent A { B {} }\n", &loader)
                .unwrap_err();
        assert_eq!(err.span(), Span::new(2, 1));
        assert!(
            err.message.contains("Circular .liui import detected"),
            "unexpected error: {err}"
        );
        assert!(err.message.contains("a.liui -> b.liui -> a.liui"));
    }

    #[test]
    fn detects_missing_symbol_with_exact_item_span() {
        let loader = MemoryUiSourceLoader::new().with_file(
            "components/card.liui",
            "component UserCard { Label { text: \"ok\" } }\n",
        );

        let app_src = "import components.card.{UserCard, MissingCard}\nVBox { UserCard {} }\n";
        let err = resolve_liui_with_loader("app.liui", app_src, &loader).unwrap_err();
        assert_eq!(err.span(), Span::new(1, 35));
        assert_eq!(
            err.message,
            "Symbol 'MissingCard' not found in .liui module 'components.card'"
        );
    }

    #[test]
    fn std_and_gui_prefixes_never_resolve_to_liui() {
        let loader = MemoryUiSourceLoader::new()
            .with_file("std/strings.liui", "component Fake {}")
            .with_file("gui/widgets.liui", "component FakeWidget {}");

        let app_src = r#"
import std.strings.{trim}
import gui.widgets.{Button as PrimaryButton}

VBox {
    PrimaryButton { text: ${trim(" hi ")} }
}
"#;
        let merged = resolve_liui_with_loader("app.liui", app_src, &loader)
            .expect("std.* and gui.* must bypass .liui resolution");
        assert!(merged.components.is_empty());
        assert_eq!(merged.imports.len(), 2);
    }

    #[test]
    fn unselected_private_component_does_not_leak_into_importer() {
        let loader = MemoryUiSourceLoader::new().with_file(
            "kit.liui",
            r#"
component PrivateHelper {
    Label { text: "helper" }
}
component PublicCard {
    VBox { PrivateHelper {} }
}
"#,
        );
        let app_src = r#"
import kit.{PublicCard}

VBox {
    PublicCard {}
    PrivateHelper {}
}
"#;
        let err =
            compile_to_lira_with_loader("app.liui", app_src, &loader, &LowerOptions::default())
                .unwrap_err();
        assert_eq!(err.span(), Span::new(6, 5));
        assert!(err.message.contains("PrivateHelper"));
    }

    #[test]
    fn diamond_imports_deduplicate_components_consts_and_scripts() {
        let loader = MemoryUiSourceLoader::new()
            .with_file(
                "shared.liui",
                r##"
script {
    fn tag(s: string) -> string { return "[" + s + "]" }
}
const sharedAccent = "#123456"
component Badge {
    props { text: string }
    Label { text: ${tag(props.text)}, style: { color: sharedAccent } }
}
"##,
            )
            .with_file(
                "left.liui",
                r#"
import shared.{Badge}
component Left {
    VBox { Badge { text: "L" } }
}
"#,
            )
            .with_file(
                "right.liui",
                r#"
import shared.{Badge as Pill, sharedAccent as accent}
component Right {
    VBox {
        Pill { text: "R" }
        Label { text: ${accent} }
    }
}
"#,
            );

        let app_src = r#"
import left.{Left}
import right.{Right}

VBox {
    Left {}
    Right {}
}
"#;
        let merged = resolve_liui_with_loader("app.liui", app_src, &loader)
            .expect("diamond imports should resolve without duplicates");
        assert_eq!(merged.scripts.len(), 1);
        assert_eq!(merged.consts.len(), 1);
        assert_eq!(merged.components.len(), 3);
    }

    #[test]
    fn rebases_subdirectory_lira_imports_when_present_in_loader() {
        let loader = MemoryUiSourceLoader::new()
            .with_file(
                "components/fmt.li",
                "pub fn fmt(x: int) -> string { return \"\" + x }",
            )
            .with_file(
                "components/card.liui",
                r#"
import fmt.{fmt}
import state.{app_state}

component Card {
    Label { text: ${fmt(app_state.count)} }
}
"#,
            );

        let app_src = r#"
import state.{app_state}
import components.card.{Card}

VBox { Card {} }
"#;
        let merged = resolve_liui_with_loader("app.liui", app_src, &loader)
            .expect("should rebase subdir .li import");
        assert_eq!(merged.imports.len(), 2);
        assert_eq!(merged.imports[0].path, alloc::vec!["components", "fmt"]);
        assert_eq!(merged.imports[1].path, alloc::vec!["state"]);
    }

    #[test]
    fn detects_cycle_back_to_entry_even_when_entry_not_registered_in_loader() {
        let loader =
            MemoryUiSourceLoader::new().with_file("b.liui", "import a.{A}\ncomponent B { A {} }\n");
        let err =
            resolve_liui_with_loader("a.liui", "import b.{B}\ncomponent A { B {} }\n", &loader)
                .unwrap_err();
        assert_eq!(err.span(), Span::new(1, 1));
        assert!(err.message.contains("Circular .liui import detected"));
        assert!(err.message.contains("a.liui -> b.liui -> a.liui"));
    }

    #[test]
    fn rewrite_ident_refs_respects_local_let_and_for_shadowing() {
        let mut replacements = BTreeMap::new();
        replacements.insert(String::from("prefix"), String::from("__m1__prefix"));
        let shadowed = BTreeSet::new();

        let src = r#"let x = prefix
{
    let prefix = prefix + "!"
    println(prefix)
}
for prefix in items {
    println(prefix)
}
let y = prefix"#;
        let out = rewrite_ident_refs(src, &replacements, &shadowed);
        assert!(out.contains("let x = __m1__prefix"));
        assert!(out.contains("let prefix = __m1__prefix + \"!\""));
        assert!(out.contains("println(prefix)"));
        assert!(out.contains("let y = __m1__prefix"));
        assert!(!out.contains("println(__m1__prefix)"));
    }
}
