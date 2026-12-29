//! Shared exhaustive AST visitor for `lira-lsp`.
//!
//! Centralizes recursive traversal over `lirac::ast` nodes so semantic indexing,
//! reference collection, and semantic token extraction do not each duplicate
//! exhaustive `match` trees over `StatementKind`, `ExpressionKind`,
//! `PatternKind`, and `TypeExprKind`.
//!
//! Every `walk_*` helper matches exhaustively (no wildcard `_` arms), so adding
//! a new AST variant in `lirac` will surface as a compile error here rather
//! than silently skipping nodes across LSP features.

use lirac::ast::{
    Block, Expression, ExpressionKind, Parameter, Pattern, PatternKind, Program, SelectArmKind,
    Statement, StatementKind, TypeExpr, TypeExprKind,
};

/// Immutable visitor over a parsed Lira AST.
///
/// Default implementations delegate to the corresponding `walk_*` free
/// functions. Override any `visit_*` method to inspect nodes and call the
/// corresponding `walk_*` helper to continue recursing into children.
pub trait AstVisitor<'ast>: Sized {
    fn visit_program(&mut self, program: &'ast Program) {
        walk_program(self, program);
    }

    fn visit_statement(&mut self, stmt: &'ast Statement) {
        walk_statement(self, stmt);
    }

    fn visit_block(&mut self, block: &'ast Block) {
        walk_block(self, block);
    }

    fn visit_parameter(&mut self, param: &'ast Parameter) {
        walk_parameter(self, param);
    }

    fn visit_expression(&mut self, expr: &'ast Expression) {
        walk_expression(self, expr);
    }

    fn visit_pattern(&mut self, pattern: &'ast Pattern) {
        walk_pattern(self, pattern);
    }

    fn visit_type_expr(&mut self, type_expr: &'ast TypeExpr) {
        walk_type_expr(self, type_expr);
    }
}

/// Walk every top-level statement in a [`Program`].
pub fn walk_program<'ast, V: AstVisitor<'ast>>(visitor: &mut V, program: &'ast Program) {
    for stmt in &program.statements {
        visitor.visit_statement(stmt);
    }
}

/// Walk every statement in a [`Block`].
pub fn walk_block<'ast, V: AstVisitor<'ast>>(visitor: &mut V, block: &'ast Block) {
    for stmt in &block.statements {
        visitor.visit_statement(stmt);
    }
}

/// Walk a function/lambda/method [`Parameter`]'s type annotation and default value.
pub fn walk_parameter<'ast, V: AstVisitor<'ast>>(visitor: &mut V, param: &'ast Parameter) {
    visitor.visit_type_expr(&param.type_ann);
    if let Some(default) = &param.default {
        visitor.visit_expression(default);
    }
}

/// Exhaustively walk all child AST nodes of a [`Statement`].
pub fn walk_statement<'ast, V: AstVisitor<'ast>>(visitor: &mut V, stmt: &'ast Statement) {
    match &stmt.kind {
        StatementKind::VarDecl {
            pattern,
            mutable: _,
            type_ann,
            initializer,
        } => {
            visitor.visit_pattern(pattern);
            if let Some(ty) = type_ann {
                visitor.visit_type_expr(ty);
            }
            if let Some(init) = initializer {
                visitor.visit_expression(init);
            }
        }
        StatementKind::ConstDecl {
            name: _,
            type_ann,
            initializer,
        } => {
            if let Some(ty) = type_ann {
                visitor.visit_type_expr(ty);
            }
            visitor.visit_expression(initializer);
        }
        StatementKind::FnDecl {
            name: _,
            type_params: _,
            params,
            return_type,
            body,
            is_public: _,
            is_override: _,
        } => {
            for param in params {
                visitor.visit_parameter(param);
            }
            if let Some(ret) = return_type {
                visitor.visit_type_expr(ret);
            }
            visitor.visit_block(body);
        }
        StatementKind::ExternFn {
            name: _,
            host_name: _,
            params,
            return_type,
            is_public: _,
        } => {
            for param in params {
                visitor.visit_parameter(param);
            }
            if let Some(ret) = return_type {
                visitor.visit_type_expr(ret);
            }
        }
        StatementKind::ClassDecl {
            name: _,
            parent: _,
            interfaces: _,
            fields,
            methods,
            is_reactive: _,
        } => {
            for field in fields {
                visitor.visit_type_expr(&field.type_ann);
            }
            for method in methods {
                visitor.visit_statement(method);
            }
        }
        StatementKind::StructDecl {
            name: _,
            type_params: _,
            fields,
            methods,
        } => {
            for field in fields {
                visitor.visit_type_expr(&field.type_ann);
            }
            for method in methods {
                visitor.visit_statement(method);
            }
        }
        StatementKind::EnumDecl {
            name: _,
            type_params: _,
            variants,
        } => {
            for variant in variants {
                for field_ty in &variant.fields {
                    visitor.visit_type_expr(field_ty);
                }
            }
        }
        StatementKind::InterfaceDecl { name: _, methods } => {
            for method in methods {
                for param in &method.params {
                    visitor.visit_parameter(param);
                }
                if let Some(ret) = &method.return_type {
                    visitor.visit_type_expr(ret);
                }
            }
        }
        StatementKind::TypeAlias { name: _, type_expr } => {
            visitor.visit_type_expr(type_expr);
        }
        StatementKind::Expression(expr) => {
            visitor.visit_expression(expr);
        }
        StatementKind::Return(expr) | StatementKind::Break(expr) => {
            if let Some(e) = expr {
                visitor.visit_expression(e);
            }
        }
        StatementKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            visitor.visit_expression(condition);
            visitor.visit_block(then_branch);
            if let Some(else_block) = else_branch {
                visitor.visit_block(else_block);
            }
        }
        StatementKind::While { condition, body } => {
            visitor.visit_expression(condition);
            visitor.visit_block(body);
        }
        StatementKind::For {
            variable: _,
            iterable,
            body,
        } => {
            visitor.visit_expression(iterable);
            visitor.visit_block(body);
        }
        StatementKind::Loop { body } | StatementKind::Block(body) => {
            visitor.visit_block(body);
        }
        StatementKind::Continue
        | StatementKind::Import { path: _, items: _ }
        | StatementKind::Use {
            path: _,
            alias: _,
            items: _,
        } => {}
        StatementKind::TraitDecl {
            name: _,
            type_params: _,
            supertraits: _,
            methods,
            is_public: _,
        } => {
            for method in methods {
                for param in &method.params {
                    visitor.visit_parameter(param);
                }
                if let Some(ret) = &method.return_type {
                    visitor.visit_type_expr(ret);
                }
                if let Some(body) = &method.default_impl {
                    visitor.visit_block(body);
                }
            }
        }
        StatementKind::ImplDecl {
            trait_name: _,
            type_name: _,
            type_params: _,
            methods,
        } => {
            for method in methods {
                visitor.visit_statement(method);
            }
        }
    }
}

/// Exhaustively walk all child AST nodes of an [`Expression`].
pub fn walk_expression<'ast, V: AstVisitor<'ast>>(visitor: &mut V, expr: &'ast Expression) {
    match &expr.kind {
        ExpressionKind::IntLiteral(_)
        | ExpressionKind::FloatLiteral(_)
        | ExpressionKind::StringLiteral(_)
        | ExpressionKind::CharLiteral(_)
        | ExpressionKind::BoolLiteral(_)
        | ExpressionKind::Null
        | ExpressionKind::Identifier(_)
        | ExpressionKind::EnumVariant {
            enum_name: _,
            variant_name: _,
        }
        | ExpressionKind::Path { segments: _ } => {}
        ExpressionKind::Binary { left, op: _, right } => {
            visitor.visit_expression(left);
            visitor.visit_expression(right);
        }
        ExpressionKind::Unary { op: _, operand } => {
            visitor.visit_expression(operand);
        }
        ExpressionKind::Call {
            callee,
            type_args,
            args,
        } => {
            visitor.visit_expression(callee);
            for ty in type_args {
                visitor.visit_type_expr(ty);
            }
            for arg in args {
                visitor.visit_expression(&arg.value);
            }
        }
        ExpressionKind::MethodCall {
            receiver,
            method: _,
            type_args,
            args,
        } => {
            visitor.visit_expression(receiver);
            for ty in type_args {
                visitor.visit_type_expr(ty);
            }
            for arg in args {
                visitor.visit_expression(&arg.value);
            }
        }
        ExpressionKind::FieldAccess { object, field: _ }
        | ExpressionKind::OptionalAccess { object, field: _ } => {
            visitor.visit_expression(object);
        }
        ExpressionKind::Index { object, index } => {
            visitor.visit_expression(object);
            visitor.visit_expression(index);
        }
        ExpressionKind::Array(items) | ExpressionKind::Tuple(items) => {
            for item in items {
                visitor.visit_expression(item);
            }
        }
        ExpressionKind::Map(pairs) => {
            for (k, v) in pairs {
                visitor.visit_expression(k);
                visitor.visit_expression(v);
            }
        }
        ExpressionKind::StructLiteral { name: _, fields } => {
            for (_, value) in fields {
                visitor.visit_expression(value);
            }
        }
        ExpressionKind::Lambda { params, body } => {
            for param in params {
                visitor.visit_parameter(param);
            }
            visitor.visit_expression(body);
        }
        ExpressionKind::IfExpr {
            condition,
            then_expr,
            else_expr,
        } => {
            visitor.visit_expression(condition);
            visitor.visit_expression(then_expr);
            visitor.visit_expression(else_expr);
        }
        ExpressionKind::Match { subject, arms } => {
            visitor.visit_expression(subject);
            for arm in arms {
                visitor.visit_pattern(&arm.pattern);
                if let Some(guard) = &arm.guard {
                    visitor.visit_expression(guard);
                }
                visitor.visit_expression(&arm.body);
            }
        }
        ExpressionKind::Range {
            start,
            end,
            inclusive: _,
        } => {
            if let Some(s) = start {
                visitor.visit_expression(s);
            }
            if let Some(e) = end {
                visitor.visit_expression(e);
            }
        }
        ExpressionKind::Cast { expr, type_expr }
        | ExpressionKind::TypeCheck { expr, type_expr } => {
            visitor.visit_expression(expr);
            visitor.visit_type_expr(type_expr);
        }
        ExpressionKind::Assign { target, value }
        | ExpressionKind::CompoundAssign {
            target,
            op: _,
            value,
        } => {
            visitor.visit_expression(target);
            visitor.visit_expression(value);
        }
        ExpressionKind::Block(block) => {
            visitor.visit_block(block);
        }
        ExpressionKind::Spawn(inner) | ExpressionKind::Try(inner) => {
            visitor.visit_expression(inner);
        }
        ExpressionKind::Select(arms) => {
            for arm in arms {
                match &arm.kind {
                    SelectArmKind::Recv {
                        variable: _,
                        channel,
                    } => visitor.visit_expression(channel),
                    SelectArmKind::Send { value, channel } => {
                        visitor.visit_expression(value);
                        visitor.visit_expression(channel);
                    }
                    SelectArmKind::Default => {}
                }
                visitor.visit_expression(&arm.body);
            }
        }
    }
}

/// Exhaustively walk all child AST nodes of a [`Pattern`].
pub fn walk_pattern<'ast, V: AstVisitor<'ast>>(visitor: &mut V, pattern: &'ast Pattern) {
    match &pattern.kind {
        PatternKind::Wildcard | PatternKind::Variable(_) => {}
        PatternKind::Literal(expr) => {
            visitor.visit_expression(expr);
        }
        PatternKind::Tuple(patterns)
        | PatternKind::Constructor {
            name: _,
            fields: patterns,
        }
        | PatternKind::Or(patterns) => {
            for p in patterns {
                visitor.visit_pattern(p);
            }
        }
        PatternKind::Struct {
            name: _,
            fields,
            rest: _,
        } => {
            for (_, p) in fields {
                visitor.visit_pattern(p);
            }
        }
        PatternKind::Range {
            start,
            end,
            inclusive: _,
        } => {
            visitor.visit_pattern(start);
            visitor.visit_pattern(end);
        }
        PatternKind::Binding { name: _, pattern } => {
            visitor.visit_pattern(pattern);
        }
    }
}

/// Exhaustively walk all child AST nodes of a [`TypeExpr`].
pub fn walk_type_expr<'ast, V: AstVisitor<'ast>>(visitor: &mut V, type_expr: &'ast TypeExpr) {
    match &type_expr.kind {
        TypeExprKind::Named(_) | TypeExprKind::Path(_) | TypeExprKind::Infer => {}
        TypeExprKind::Generic { name: _, args } => {
            for arg in args {
                visitor.visit_type_expr(arg);
            }
        }
        TypeExprKind::Optional(inner) | TypeExprKind::Array(inner) => {
            visitor.visit_type_expr(inner);
        }
        TypeExprKind::Function {
            params,
            return_type,
        } => {
            for p in params {
                visitor.visit_type_expr(p);
            }
            visitor.visit_type_expr(return_type);
        }
        TypeExprKind::Tuple(elements) => {
            for elem in elements {
                visitor.visit_type_expr(elem);
            }
        }
        TypeExprKind::Result { ok_type, err_type } => {
            visitor.visit_type_expr(ok_type);
            visitor.visit_type_expr(err_type);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct NodeCounter {
        stmts: usize,
        exprs: usize,
        patterns: usize,
        types: usize,
        params: usize,
    }

    impl<'ast> AstVisitor<'ast> for NodeCounter {
        fn visit_statement(&mut self, stmt: &'ast Statement) {
            self.stmts += 1;
            walk_statement(self, stmt);
        }

        fn visit_expression(&mut self, expr: &'ast Expression) {
            self.exprs += 1;
            walk_expression(self, expr);
        }

        fn visit_pattern(&mut self, pattern: &'ast Pattern) {
            self.patterns += 1;
            walk_pattern(self, pattern);
        }

        fn visit_type_expr(&mut self, type_expr: &'ast TypeExpr) {
            self.types += 1;
            walk_type_expr(self, type_expr);
        }

        fn visit_parameter(&mut self, param: &'ast Parameter) {
            self.params += 1;
            walk_parameter(self, param);
        }
    }

    #[test]
    fn walks_nested_declarations_expressions_patterns_and_types() {
        let src = r#"
struct Point {
    x: int,
    y: int,
}

fn sum(p: Point, extra: int) -> int {
    let (a, b) = (p.x, p.y)
    let f = |n: int| n + extra
    match a {
        0 => f(b),
        v => f(v + b),
    }
}
"#;
        let program = lirac::parse_source(src).expect("sample parses");
        let mut counter = NodeCounter::default();
        counter.visit_program(&program);

        assert!(
            counter.stmts >= 4,
            "expected statements, got {}",
            counter.stmts
        );
        assert!(
            counter.params >= 3,
            "expected fn + lambda params, got {}",
            counter.params
        );
        assert!(
            counter.patterns >= 5,
            "expected var + match patterns, got {}",
            counter.patterns
        );
        assert!(
            counter.types >= 5,
            "expected field/param/ret types, got {}",
            counter.types
        );
        assert!(
            counter.exprs >= 10,
            "expected expressions, got {}",
            counter.exprs
        );
    }
}
