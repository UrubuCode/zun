use super::*;

pub(super) fn collect_mutated_names(
    checker: &Checker<'_>,
    statements: &[ast::Stmt],
    names: &mut HashSet<String>,
) {
    for statement in statements {
        match statement {
            ast::Stmt::Let { name, init, .. } => {
                note_declaration(checker.text(name), names);
                collect_mutated_expr(checker, init, names);
            }
            ast::Stmt::Destructure { init, .. }
            | ast::Stmt::Expr(init) => collect_mutated_expr(checker, init, names),
            ast::Stmt::If {
                cond,
                then_block,
                else_block,
                ..
            } => {
                collect_mutated_expr(checker, cond, names);
                collect_mutated_names(checker, &then_block.statements, names);
                if let Some(block) = else_block {
                    collect_mutated_names(checker, &block.statements, names);
                }
            }
            ast::Stmt::While { cond, body, .. } => {
                collect_mutated_expr(checker, cond, names);
                collect_mutated_names(checker, &body.statements, names);
            }
            ast::Stmt::DoWhile { body, cond, .. } => {
                collect_mutated_names(checker, &body.statements, names);
                collect_mutated_expr(checker, cond, names);
            }
            ast::Stmt::For {
                init,
                extra_init,
                cond,
                update,
                body,
                ..
            } => {
                if let Some(init) = init {
                    collect_mutated_names(checker, std::slice::from_ref(init), names);
                }
                collect_mutated_names(checker, extra_init, names);
                if let Some(cond) = cond {
                    collect_mutated_expr(checker, cond, names);
                }
                if let Some(update) = update {
                    collect_mutated_expr(checker, update, names);
                }
                collect_mutated_names(checker, &body.statements, names);
            }
            ast::Stmt::ForOf { iterable, body, .. } => {
                collect_mutated_expr(checker, iterable, names);
                collect_mutated_names(checker, &body.statements, names);
            }
            ast::Stmt::ForIn { object, body, .. } => {
                collect_mutated_expr(checker, object, names);
                collect_mutated_names(checker, &body.statements, names);
            }
            ast::Stmt::Switch {
                discriminant,
                cases,
                ..
            } => {
                collect_mutated_expr(checker, discriminant, names);
                for case in cases {
                    if let Some(test) = &case.test {
                        collect_mutated_expr(checker, test, names);
                    }
                    collect_mutated_names(checker, &case.body.statements, names);
                }
            }
            ast::Stmt::Return { value, .. } => {
                if let Some(value) = value {
                    collect_mutated_expr(checker, value, names);
                }
            }
            ast::Stmt::Throw { value, .. } => collect_mutated_expr(checker, value, names),
            ast::Stmt::Try {
                body,
                catches,
                finally,
                ..
            } => {
                collect_mutated_names(checker, &body.statements, names);
                for catch in catches {
                    collect_mutated_names(checker, &catch.body.statements, names);
                }
                if let Some(block) = finally {
                    collect_mutated_names(checker, &block.statements, names);
                }
            }
            ast::Stmt::Labeled { statement, .. } => {
                collect_mutated_names(checker, std::slice::from_ref(statement), names)
            }
            ast::Stmt::Break { .. } | ast::Stmt::Continue { .. } => {}
        }
    }
}

pub(super) fn collect_mutated_expr(
    checker: &Checker<'_>,
    expr: &ast::Expr,
    names: &mut HashSet<String>,
) {
    match expr {
        ast::Expr::Assign { target, value, .. } => {
            note_assignment(checker, checker.text(target), value, names);
            names.insert(checker.text(target).to_string());
            collect_mutated_expr(checker, value, names);
        }
        ast::Expr::Binary { lhs, rhs, .. } => {
            collect_mutated_expr(checker, lhs, names);
            collect_mutated_expr(checker, rhs, names);
        }
        ast::Expr::Conditional {
            condition,
            when_true,
            when_false,
            ..
        } => {
            collect_mutated_expr(checker, condition, names);
            collect_mutated_expr(checker, when_true, names);
            collect_mutated_expr(checker, when_false, names);
        }
        ast::Expr::Unary { operand, .. } | ast::Expr::Cast { expr: operand, .. } => {
            collect_mutated_expr(checker, operand, names)
        }
        ast::Expr::Await { operand, .. } => collect_mutated_expr(checker, operand, names),
        ast::Expr::ImportCall { specifier, .. } => collect_mutated_expr(checker, specifier, names),
        ast::Expr::Yield { value, .. } => collect_mutated_expr(checker, value, names),
        ast::Expr::Call { args, .. } | ast::Expr::New { args, .. } => {
            for arg in args {
                collect_mutated_expr(checker, arg, names);
            }
        }
        ast::Expr::ComputedCall { callee, args, .. }
        | ast::Expr::NewDynamic { callee, args, .. } => {
            collect_mutated_expr(checker, callee, names);
            for arg in args {
                collect_mutated_expr(checker, arg, names);
            }
        }
        ast::Expr::MethodCall { receiver, args, .. } => {
            collect_mutated_expr(checker, receiver, names);
            for arg in args {
                collect_mutated_expr(checker, arg, names);
            }
        }
        ast::Expr::OptionalMethodCall { object, args, .. } => {
            collect_mutated_expr(checker, object, names);
            for arg in args {
                collect_mutated_expr(checker, arg, names);
            }
        }
        ast::Expr::StaticMethodCall { args, .. } => {
            for arg in args {
                collect_mutated_expr(checker, arg, names);
            }
        }
        ast::Expr::StaticField { .. } => {}
        // `xs.length` and the read `xs[i]` are the only uses of an array local that
        // cannot grow or retype its contents; every other mention of a name is
        // recorded as an escape (`\u{2}name`), which blocks element-type inference
        // for a local array literal (see `is_numeric_array_literal`).
        ast::Expr::Field { object, field, .. } => {
            let is_length = checker.text(field) == "length";
            if !(is_length && matches!(**object, ast::Expr::Ident(_))) {
                collect_mutated_expr(checker, object, names)
            }
        }
        ast::Expr::Index { object, index, .. } => {
            if !matches!(**object, ast::Expr::Ident(_)) {
                collect_mutated_expr(checker, object, names);
            }
            collect_mutated_expr(checker, index, names);
        }
        ast::Expr::PrivateField { object, .. } => collect_mutated_expr(checker, object, names),
        ast::Expr::OptionalField { object, .. } => collect_mutated_expr(checker, object, names),
        ast::Expr::OptionalIndex { object, index, .. } => {
            collect_mutated_expr(checker, object, names);
            collect_mutated_expr(checker, index, names);
        }
        ast::Expr::ChainRoot { .. } => {}
        ast::Expr::TempBind { value, body, .. } => {
            collect_mutated_expr(checker, value, names);
            collect_mutated_expr(checker, body, names);
        }
        ast::Expr::OptionalChain { object, body, .. } => {
            collect_mutated_expr(checker, object, names);
            collect_mutated_expr(checker, body, names);
        }
        ast::Expr::OptionalCall { callee, args, .. } => {
            collect_mutated_expr(checker, callee, names);
            for arg in args {
                collect_mutated_expr(checker, arg, names);
            }
        }
        ast::Expr::FieldAssign { object, value, .. } => {
            collect_mutated_expr(checker, object, names);
            collect_mutated_expr(checker, value, names);
        }
        ast::Expr::PrivateFieldAssign { object, value, .. } => {
            collect_mutated_expr(checker, object, names);
            collect_mutated_expr(checker, value, names);
        }
        ast::Expr::IndexAssign {
            object,
            index,
            value,
            ..
        } => {
            collect_mutated_expr(checker, object, names);
            collect_mutated_expr(checker, index, names);
            collect_mutated_expr(checker, value, names);
        }
        // A nested closure may assign an outer variable (possibly after an
        // earlier sibling closure already captured it), so its assignments
        // count: every closure over that variable must then share a cell.
        ast::Expr::Function(function) => {
            collect_mutated_names(checker, &function.body.statements, names);
            // Record every identifier-like token in the closure source so a
            // declaration can be boxed up front when a closure may capture it
            // (a superset is safe: extra boxing only costs a cell).
            let start = function.span.start as usize;
            let end = (function.span.end as usize).min(checker.source.len());
            if start < end {
                let text = &checker.source[start..end];
                let mut token = String::new();
                for ch in text.chars().chain(std::iter::once(' ')) {
                    if ch.is_alphanumeric() || ch == '_' || ch == '$' {
                        token.push(ch);
                    } else if !token.is_empty() {
                        names.insert(format!("\u{1}{token}"));
                        token.clear();
                    }
                }
            }
        }
        ast::Expr::Ident(name) => {
            names.insert(format!("\u{2}{}", checker.text(name)));
        }
        ast::Expr::Number { .. }
        | ast::Expr::BigInt { .. }
        | ast::Expr::String { .. }
        | ast::Expr::Template { .. }
        | ast::Expr::RegexLiteral { .. }
        | ast::Expr::Bool { .. }
        | ast::Expr::Null { .. } => {}
        ast::Expr::TaggedTemplate { tag, exprs, .. } => {
            collect_mutated_expr(checker, tag, names);
            for expression in exprs {
                collect_mutated_expr(checker, expression, names);
            }
        }
        ast::Expr::Spread { expr, .. } => collect_mutated_expr(checker, expr, names),
        ast::Expr::ArrayLiteral { elements, .. } => {
            for element in elements {
                match element {
                    ast::ArrayElement::Expr(expr) | ast::ArrayElement::Spread(expr) => {
                        collect_mutated_expr(checker, expr, names);
                    }
                    ast::ArrayElement::Hole => {}
                }
            }
        }
        ast::Expr::ObjectLiteral { properties, .. } => {
            for member in properties {
                match member {
                    ast::ObjectMember::Property(property) => {
                        if let ast::PropertyKey::Computed(key) = &property.key {
                            collect_mutated_expr(checker, key, names);
                        }
                        collect_mutated_expr(checker, &property.value, names);
                    }
                    ast::ObjectMember::Spread { expr, .. } => {
                        collect_mutated_expr(checker, expr, names);
                    }
                }
            }
        }
    }
}

// Markers recorded next to the mutated names, consumed by `reassigned_numeric_only`
// (`stmt/declarations.rs`). Like the `\u{1}` / `\u{2}` markers they share the set.
/// `\u{3}name`: some assignment to `name` is not provably a number.
pub(super) const UNSAFE_ASSIGNMENT: char = '\u{3}';
/// `\u{4}name\u{4}array`: `name` is assigned `array[...]`, a number only if `array`
/// is a numeric typed array.
pub(super) const ASSIGNED_FROM_READ: char = '\u{4}';
/// `\u{6}name`: a `let`/`const` declares `name` in the body.
pub(super) const DECLARED: char = '\u{6}';
/// `\u{7}name`: `name` is declared more than once in the body (shadowing).
pub(super) const REDECLARED: char = '\u{7}';

fn note_declaration(name: &str, names: &mut HashSet<String>) {
    if !names.insert(format!("{DECLARED}{name}")) {
        names.insert(format!("{REDECLARED}{name}"));
    }
}

/// Record what an assignment `name = value` can store, syntactically. `x += e`
/// and `x++` arrive here already desugared to `x = x + e`.
fn note_assignment(checker: &Checker<'_>, name: &str, value: &ast::Expr, names: &mut HashSet<String>) {
    let mut reads = Vec::new();
    if numeric_source(checker, name, value, &mut reads) {
        for array in reads {
            names.insert(format!("{ASSIGNED_FROM_READ}{name}{ASSIGNED_FROM_READ}{array}"));
        }
    } else {
        names.insert(format!("{UNSAFE_ASSIGNMENT}{name}"));
    }
}

/// Whether `expr` is a number (or `undefined`, from a typed-array read) whatever
/// the types of the other names involved; the typed-array reads it relies on are
/// pushed to `reads` by array name. Deliberately narrow: a literal, the variable
/// itself, `array[...]`, `-x`, and arithmetic with such an operand. A `+` needs
/// both operands to be such sources (a string operand would concatenate); the other
/// arithmetic operators yield a number (or throw on a BigInt) once either is one.
fn numeric_source(
    checker: &Checker<'_>,
    name: &str,
    expr: &ast::Expr,
    reads: &mut Vec<String>,
) -> bool {
    use ast::BinaryOp::*;
    match expr {
        ast::Expr::Number { .. } => true,
        ast::Expr::Ident(n) => checker.text(n) == name,
        ast::Expr::Index { object, .. } => match object.as_ref() {
            ast::Expr::Ident(array) => {
                reads.push(checker.text(array).to_string());
                true
            }
            _ => false,
        },
        ast::Expr::Unary {
            op: ast::UnaryOp::Neg,
            operand,
            ..
        } => numeric_source(checker, name, operand, reads),
        ast::Expr::Binary { op, lhs, rhs, .. } => match op {
            Add => {
                numeric_source(checker, name, lhs, reads) && numeric_source(checker, name, rhs, reads)
            }
            Sub | Mul | Div | Rem | BitAnd | BitOr | BitXor | Shl | Shr | UShr => {
                let left = numeric_source(checker, name, lhs, reads);
                let right = numeric_source(checker, name, rhs, reads);
                left || right
            }
            _ => false,
        },
        _ => false,
    }
}
