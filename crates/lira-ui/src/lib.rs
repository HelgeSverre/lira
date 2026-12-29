//! Lira UI (`.liui`) frontend: lexer, AST, parser, multi-file loader, and
//! Lira code generator.
//!
//! This crate supports `#![no_std]` with `alloc` when compiled with
//! `--no-default-features`, making it usable both in the desktop toolchain and
//! in embedded / WASM / OS targets.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod ast;
pub mod codegen;
pub mod error;
pub mod lexer;
pub mod loader;
pub mod parser;

pub use ast::{
    AnimationDirective, AnimationKind, BindingModifier, ComponentDecl, ComputedDecl, ConstDecl,
    Element, ElseIfBranch, ForDirective, FragmentDirective, IfDirective, ImportDecl, ImportItem,
    LifecycleHook, LifecycleKind, LiuiFile, MethodDecl, Node, ObjectEntry, PropDecl, Property,
    PropertyKind, PropertyValue, RawExpr, SlotDirective, Span, SpreadExpr, StateDecl, WhenArm,
    WhenDirective,
};
pub use codegen::{
    compile_to_lira, compile_to_lira_with_options, lower_to_lira, lower_to_lira_with_options,
    LowerOptions,
};
pub use error::{UiError, UiResult};
pub use lexer::{tokenize, DirectiveKind, Keyword, Lexer, Token, TokenKind};
#[cfg(feature = "std")]
pub use loader::{compile_file_to_lira, FsUiSourceLoader};
pub use loader::{
    compile_to_lira_with_loader, resolve_liui_with_loader, MemoryUiSourceLoader, UiSourceLoader,
};
pub use parser::{parse, Parser};
