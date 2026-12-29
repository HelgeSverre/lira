//! Lira UI (`.liui`) frontend: lexer, AST, and parser.
//!
//! This crate supports `#![no_std]` with `alloc` when compiled with
//! `--no-default-features`, making it usable both in the desktop toolchain and
//! in embedded / OS targets.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod ast;
pub mod error;
pub mod lexer;
pub mod parser;

pub use ast::{
    AnimationDirective, AnimationKind, BindingModifier, ComponentDecl, ComputedDecl, ConstDecl,
    Element, ElseIfBranch, ForDirective, FragmentDirective, IfDirective, ImportDecl, ImportItem,
    LifecycleHook, LifecycleKind, LiuiFile, MethodDecl, Node, ObjectEntry, PropDecl, Property,
    PropertyKind, PropertyValue, RawExpr, SlotDirective, Span, SpreadExpr, StateDecl, WhenArm,
    WhenDirective,
};
pub use error::{UiError, UiResult};
pub use lexer::{tokenize, DirectiveKind, Keyword, Lexer, Token, TokenKind};
pub use parser::{parse, Parser};
