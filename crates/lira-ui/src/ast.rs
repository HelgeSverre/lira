//! Abstract syntax tree for declarative `.liui` UI files.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

/// 1-based source location in a `.liui` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    /// 1-based line number.
    pub line: usize,
    /// 1-based column number (Unicode scalar offset from start of line).
    pub column: usize,
}

impl Span {
    /// Construct a new source span.
    pub const fn new(line: usize, column: usize) -> Self {
        Self { line, column }
    }
}

/// Embedded Lira source fragment (expression, pattern, type, or block) captured
/// verbatim with its starting [`Span`] so downstream lowering can emit
/// source-accurate Lira code for `lirac`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawExpr {
    /// Verbatim Lira source text (trimmed of outer padding).
    pub source: String,
    /// Source location of the first character of `source`.
    pub span: Span,
}

impl RawExpr {
    /// Construct a new [`RawExpr`].
    pub fn new(source: impl Into<String>, span: Span) -> Self {
        Self {
            source: source.into(),
            span,
        }
    }
}

/// Top-level parsed `.liui` file.
///
/// A file may define reusable components and constants without a root element
/// (e.g., component libraries or theme files), or provide a root element
/// representing a view or window.
#[derive(Debug, Clone, PartialEq)]
pub struct LiuiFile {
    pub imports: Vec<ImportDecl>,
    /// Optional top-level `script { ... }` Lira code blocks for single-file apps.
    pub scripts: Vec<RawExpr>,
    pub consts: Vec<ConstDecl>,
    pub components: Vec<ComponentDecl>,
    pub root: Option<Element>,
}

/// Module or component import declaration:
/// `import path.to.module` or `import path.to.module.{Item, Other as Alias}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDecl {
    pub path: Vec<String>,
    pub items: Option<Vec<ImportItem>>,
    pub span: Span,
}

/// Single named item inside an import list (`Name` or `Name as Alias`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportItem {
    pub name: String,
    pub alias: Option<String>,
    pub span: Span,
}

/// Top-level `[export] const name = value` declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstDecl {
    pub doc: Option<String>,
    pub exported: bool,
    pub name: String,
    pub value: PropertyValue,
    pub span: Span,
}

/// Reusable `component Name { ... }` declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentDecl {
    pub doc: Option<String>,
    pub name: String,
    pub props: Vec<PropDecl>,
    pub state: Vec<StateDecl>,
    pub computed: Vec<ComputedDecl>,
    pub methods: Vec<MethodDecl>,
    pub lifecycle: Vec<LifecycleHook>,
    pub template: Vec<Node>,
    pub span: Span,
}

/// Property definition inside a component's `props { ... }` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropDecl {
    pub name: String,
    pub ty: RawExpr,
    pub default: Option<RawExpr>,
    pub span: Span,
}

/// Local reactive state field inside a component's `state { ... }` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateDecl {
    pub name: String,
    pub ty: RawExpr,
    pub initial: RawExpr,
    pub span: Span,
}

/// Derived reactive property inside a component's `computed { ... }` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputedDecl {
    pub name: String,
    pub ty: RawExpr,
    pub expr: RawExpr,
    pub span: Span,
}

/// Method declaration inside a `component` block:
/// `fn name(params) [-> ReturnType] { body }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodDecl {
    pub name: String,
    pub params: RawExpr,
    pub return_type: Option<RawExpr>,
    pub body: RawExpr,
    pub span: Span,
}

/// Kind of component lifecycle hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleKind {
    OnMount,
    OnUpdate,
    OnUnmount,
}

/// Lifecycle hook inside a `component` block (`onMount`, `onUpdate`, `onUnmount`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleHook {
    pub kind: LifecycleKind,
    pub param: Option<String>,
    pub body: RawExpr,
    pub span: Span,
}

/// Node in a declarative UI template tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Element(Element),
    If(IfDirective),
    For(ForDirective),
    When(WhenDirective),
    Slot(SlotDirective),
    Fragment(FragmentDirective),
    /// Embedded expression node (e.g., scoped slot call `${props.renderItem(item, index)}`).
    Expr(RawExpr),
}

impl Node {
    /// Return the starting [`Span`] of this node.
    pub const fn span(&self) -> Span {
        match self {
            Self::Element(e) => e.span,
            Self::If(d) => d.span,
            Self::For(d) => d.span,
            Self::When(d) => d.span,
            Self::Slot(d) => d.span,
            Self::Fragment(d) => d.span,
            Self::Expr(e) => e.span,
        }
    }
}

/// Declarative widget or component invocation: `Widget { props..., children... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    pub name: String,
    pub properties: Vec<Property>,
    pub children: Vec<Node>,
    pub animations: Vec<AnimationDirective>,
    pub span: Span,
}

/// An entry in an element's property list: either a named property or a `...` spread.
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub kind: PropertyKind,
    pub span: Span,
}

impl Property {
    /// Construct a named property entry (`name[.mod...]: value`).
    pub fn named(name: String, modifiers: Vec<String>, value: PropertyValue, span: Span) -> Self {
        Self {
            kind: PropertyKind::Named {
                name,
                modifiers,
                value,
            },
            span,
        }
    }

    /// Construct a spread attribute entry (`...expr` or `...${expr}`).
    pub fn spread(spread: SpreadExpr, span: Span) -> Self {
        Self {
            kind: PropertyKind::Spread(spread),
            span,
        }
    }

    /// Return the property name if this is a named property.
    pub fn name(&self) -> Option<&str> {
        match &self.kind {
            PropertyKind::Named { name, .. } => Some(name.as_str()),
            PropertyKind::Spread(_) => None,
        }
    }

    /// Destructure as `(name, modifiers, value)` if this is a named property.
    pub fn as_named(&self) -> Option<(&str, &[String], &PropertyValue)> {
        match &self.kind {
            PropertyKind::Named {
                name,
                modifiers,
                value,
            } => Some((name.as_str(), modifiers.as_slice(), value)),
            PropertyKind::Spread(_) => None,
        }
    }

    /// Return `true` if this entry is a spread attribute.
    pub const fn is_spread(&self) -> bool {
        matches!(self.kind, PropertyKind::Spread(_))
    }
}

/// Discriminant for [`Property`].
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyKind {
    /// Named property with optional dot-modifiers: `onClick.stop.prevent: || ...`.
    Named {
        name: String,
        modifiers: Vec<String>,
        value: PropertyValue,
    },
    /// Spread attribute: `...buttonProps` or `...${expr}`.
    Spread(SpreadExpr),
}

/// Expression source for a `...` spread in an element or object literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpreadExpr {
    /// Static/identifier reference spread: `...baseStyle`.
    Reference(RawExpr),
    /// Reactive binding spread: `...${if cond { a } else { b }}`.
    Binding(RawExpr),
}

impl SpreadExpr {
    /// Return the underlying [`RawExpr`].
    pub const fn expr(&self) -> &RawExpr {
        match self {
            Self::Reference(expr) | Self::Binding(expr) => expr,
        }
    }

    /// Return `true` if the spread comes from a reactive `${...}` binding.
    pub const fn is_reactive(&self) -> bool {
        matches!(self, Self::Binding(_))
    }
}

/// Value assigned to a property, object field, array item, or `const`.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
    Object(Vec<ObjectEntry>),
    Array(Vec<PropertyValue>),
    /// One-way reactive binding: `${expr}`.
    Binding(RawExpr),
    /// Two-way reactive binding: `<=> target [| mod[(args)]]*`.
    TwoWayBinding {
        target: RawExpr,
        modifiers: Vec<BindingModifier>,
    },
    /// Lira pipe lambda: `|| expr` or `|params| expr_or_block`.
    Lambda(RawExpr),
    /// Identifier or dotted path reference: `handleClick`, `styles.title`, `state.increment`.
    Reference(RawExpr),
    /// Nested element value (e.g. `component: Chart { ... }` or inside `children: [...]`).
    Element(Box<Element>),
}

/// Entry inside an object literal `{ key: value, ...spread }`.
#[derive(Debug, Clone, PartialEq)]
pub enum ObjectEntry {
    Pair {
        key: String,
        value: PropertyValue,
        span: Span,
    },
    Spread {
        spread: SpreadExpr,
        span: Span,
    },
}

impl ObjectEntry {
    /// Return the starting [`Span`] of this object entry.
    pub const fn span(&self) -> Span {
        match self {
            Self::Pair { span, .. } | Self::Spread { span, .. } => *span,
        }
    }
}

/// Binding modifier on a `<=>` two-way binding (`| debounce(300)`, `| lazy`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingModifier {
    pub name: String,
    pub args: Vec<RawExpr>,
    pub span: Span,
}

/// Kind of element animation directive (`@enter` or `@exit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimationKind {
    Enter,
    Exit,
}

/// Enter/exit animation directive inside an element body.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationDirective {
    pub kind: AnimationKind,
    pub config: PropertyValue,
    pub span: Span,
}

/// Conditional rendering directive: `@if (cond) { ... } [@else if ...] [@else { ... }]`.
#[derive(Debug, Clone, PartialEq)]
pub struct IfDirective {
    pub condition: RawExpr,
    pub then_branch: Vec<Node>,
    pub else_if_branches: Vec<ElseIfBranch>,
    pub else_branch: Option<Vec<Node>>,
    pub span: Span,
}

/// Single `@else if (cond) { ... }` branch in an [`IfDirective`].
#[derive(Debug, Clone, PartialEq)]
pub struct ElseIfBranch {
    pub condition: RawExpr,
    pub body: Vec<Node>,
    pub span: Span,
}

/// List rendering directive: `@for (item[, index] in iterable) { ... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct ForDirective {
    pub item: String,
    pub index: Option<String>,
    pub iterable: RawExpr,
    pub body: Vec<Node>,
    pub span: Span,
}

/// Pattern-matching directive: `@when (subject) { pattern [if guard] => node ... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct WhenDirective {
    pub subject: RawExpr,
    pub arms: Vec<WhenArm>,
    pub span: Span,
}

/// Single arm inside a [`WhenDirective`].
#[derive(Debug, Clone, PartialEq)]
pub struct WhenArm {
    pub pattern: RawExpr,
    pub guard: Option<RawExpr>,
    pub body: Node,
    pub span: Span,
}

/// Slot placeholder or slotted content block: `@slot [(name: "header")] [{ ... }]`.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotDirective {
    pub name: Option<String>,
    pub children: Vec<Node>,
    pub span: Span,
}

/// Keyed or unkeyed wrapperless fragment: `@fragment [(key: value)] { ... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentDirective {
    pub key: Option<PropertyValue>,
    pub children: Vec<Node>,
    pub span: Span,
}
