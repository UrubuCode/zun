//! Instance field initializers that observe construction order.
//!
//! `new C()` stores literal field defaults up front, and construction through a
//! dynamic value finds them in a table. Any other initializer (`[]`, `null`, a
//! call, a read of `this`) must run in the constructor, the one place every way
//! of constructing goes through: base-class fields first, then the base
//! constructor body, then the derived fields right after `super(...)` returns.
//! This pass moves such initializers into `this.field = <init>;` statements at the correct
//! point of each class's constructor (synthesizing an empty constructor when the
//! class has none), leaving the field with its `undefined` default.

use zun_common::Span;
use zun_syntax::ast;

fn is_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .any(|w| w == word)
}

/// Offset of the first standalone occurrence of `word` in `source`.
fn find_word(source: &str, word: &str) -> Option<Span> {
    let bytes = source.as_bytes();
    let mut from = 0;
    while let Some(found) = source[from..].find(word) {
        let start = from + found;
        let end = start + word.len();
        let before_ok = start == 0
            || !(bytes[start - 1].is_ascii_alphanumeric()
                || bytes[start - 1] == b'_'
                || bytes[start - 1] == b'$');
        let after_ok = end >= bytes.len()
            || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'$');
        if before_ok && after_ok {
            return Some(Span::new(start as u32, end as u32));
        }
        from = end;
    }
    None
}

/// A synthetic hidden slot (`__cfN`) made by the OXC adapter for a computed
/// class field key; its initializer defines the property on `this`, so it
/// always has to run inside the constructor.
fn is_computed_field_slot(field: &ast::ClassField) -> bool {
    ast::synthetic_ident_text(field.name).is_some_and(|text| text.starts_with("__cf"))
}

/// Whether an initializer reads `this` or has an effect of its own.
fn observes_construction(source: &str, init: &ast::Expr) -> bool {
    let span = init.span();
    let Some(text) = source.get(span.start as usize..span.end as usize) else {
        return false;
    };
    if matches!(init, ast::Expr::Function(_)) && text.contains("=>") && is_word(text, "this") {
        return true;
    }
    if text.contains("=>") || text.starts_with("function") || text.starts_with("class") {
        return false;
    }
    is_word(text, "this")
        || text.contains(".push(")
        || (text.starts_with('(') && text.contains(','))
}

/// Whether a field's initializer has to run in the constructor. For a class of
/// the program that is anything but a literal the default table records. The
/// prelude's classes are constructed by the runtime itself (an `Error` by the
/// lowering of `throw`), which fills their slots without a constructor, so
/// theirs move only when they observe the construction.
fn moves_to_constructor(source: &str, of_prelude: bool, field: &ast::ClassField) -> bool {
    let Some(init) = field.initializer.as_deref() else {
        return false;
    };
    if field.is_static || !field.decorators.is_empty() || is_void_default(init) {
        return false;
    }
    if is_computed_field_slot(field) {
        return true;
    }
    if of_prelude {
        return !field.is_private && observes_construction(source, init);
    }
    !is_literal_default(init)
}

/// Whether the default table records `init`: the instance is then built
/// without running any code (see `append_class_named_methods_and_defaults`).
pub(crate) fn is_literal_default(init: &ast::Expr) -> bool {
    match init {
        ast::Expr::Number { .. }
        | ast::Expr::String { .. }
        | ast::Expr::Bool { .. }
        | ast::Expr::Null { .. } => true,
        ast::Expr::Unary { op: ast::UnaryOp::Neg, operand, .. } => {
            matches!(operand.as_ref(), ast::Expr::Number { .. })
        }
        _ => false,
    }
}

fn is_void_default(init: &ast::Expr) -> bool {
    matches!(
        init,
        ast::Expr::Unary {
            op: ast::UnaryOp::Void,
            ..
        }
    )
}

fn name_is(source: &str, name: &ast::Name, expected: &str) -> bool {
    source.get(name.span.start as usize..name.span.end as usize) == Some(expected)
}

/// Whether `field`'s literal default can simply be stored again. `null` is left
/// out: assigning it to a typed field is not always accepted.
fn is_restorable(field: &ast::ClassField) -> bool {
    !field.is_static
        && !field.is_private
        && field.decorators.is_empty()
        && field.initializer.as_deref().is_some_and(|init| {
            is_literal_default(init) && !matches!(init, ast::Expr::Null { .. })
        })
}

/// Whether `text` uses `this` other than as the target of a `this.name = ...`
/// store, so that code of a derived class may be reached through it.
fn lets_this_out(text: &str) -> bool {
    let is_identifier = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    text.match_indices("this").any(|(at, word)| {
        let after = &text[at + word.len()..];
        if text[..at].chars().next_back().is_some_and(is_identifier)
            || after.chars().next().is_some_and(is_identifier)
        {
            return false;
        }
        let Some(member) = after.strip_prefix('.') else {
            return true;
        };
        let rest = member.trim_start_matches(is_identifier).trim_start();
        !rest.strip_prefix('=').is_some_and(|value| !value.starts_with('='))
    })
}

/// §15.7.14 / §10.2.2: a derived class defines its fields after `super()`, over
/// whatever the base constructor stored through a setter or an overriding
/// method. The default table fills literal fields at allocation, so where a
/// base constructor can reach such code they are stored once more.
fn restores_literals(source: &str, classes: &[ast::Class], class: &ast::Class) -> bool {
    let is_ctor = |m: &ast::Function| !m.is_static && name_is(source, &m.name, "constructor");
    // Only with `super(...)` written as a statement is there a place for them.
    let has_place = class.methods.iter().find(|m| is_ctor(m)).is_none_or(|ctor| {
        ctor.body.statements.iter().any(|s| {
            matches!(s, ast::Stmt::Expr(ast::Expr::Call { callee, .. }) if name_is(source, callee, "super"))
        })
    });
    if !has_place {
        return false;
    }
    let has_setter = class
        .methods
        .iter()
        .any(|m| !m.is_static && m.accessor == Some(ast::AccessorKind::Set));
    let has_method = class.methods.iter().any(|m| !m.is_static && !is_ctor(m));
    if !has_method {
        return false;
    }
    let mut current = class;
    // Which collection adders the classes walked so far override.
    let (mut overrides_set, mut overrides_add) = (false, false);
    for _ in 0..classes.len() {
        overrides_set |= current
            .methods
            .iter()
            .any(|m| !m.is_static && name_is(source, &m.name, "set"));
        overrides_add |= current
            .methods
            .iter()
            .any(|m| !m.is_static && name_is(source, &m.name, "add"));
        let Some(base) = current.base.as_ref() else { break };
        let base_name = source.get(base.span.start as usize..base.span.end as usize);
        let Some(parent) = classes.iter().find(|c| {
            source.get(c.name.span.start as usize..c.name.span.end as usize) == base_name
        }) else {
            // §24.1.1.2 AddEntriesFromIterable: the `Map` and `Set`
            // constructors do call the adder of the new object.
            return match base_name.and_then(collection_wrapper) {
                Some((_, "set")) => overrides_set,
                Some(_) => overrides_add,
                None => false,
            };
        };
        // Any other built-in constructor never calls into a program class.
        let prelude_start = source.rfind(super::PRELUDE_MARK).unwrap_or(usize::MAX);
        if parent.span.start as usize >= prelude_start || name_is(source, &parent.name, "Error") {
            break;
        }
        if let Some(ctor) = parent.methods.iter().find(|m| is_ctor(m)) {
            let text = source.get(ctor.span.start as usize..ctor.span.end as usize);
            if has_setter || text.is_some_and(lets_this_out) {
                return true;
            }
        }
        current = parent;
    }
    false
}

/// The fields with a literal default that an earlier initializer of `class`
/// reads off `this`. §15.7.14 defines fields in order, so such a read is
/// `undefined`, which neither a default stored at allocation nor a typed slot
/// can answer.
fn read_before_defined(source: &str, class: &ast::Class) -> Vec<Span> {
    let is_identifier = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let reads = |text: &str, name: &str| {
        // An arrow or function reads only once it is called.
        !text.contains("=>")
            && !text.contains("function")
            && ["this.", "this as any)."].iter().any(|receiver| {
                text.match_indices(receiver).any(|(at, _)| {
                    text[at + receiver.len()..]
                        .strip_prefix(name)
                        .is_some_and(|rest| !rest.starts_with(is_identifier))
                })
            })
    };
    let text_of = |span: Span| source.get(span.start as usize..span.end as usize);
    class
        .fields
        .iter()
        .enumerate()
        .filter(|(at, field)| {
            !field.is_static
                && !field.is_private
                && field.decorators.is_empty()
                && field.initializer.as_deref().is_some_and(is_literal_default)
                && text_of(field.name.span).is_some_and(|name| {
                    class.fields[..*at]
                        .iter()
                        .filter(|earlier| !earlier.is_static)
                        .filter_map(|earlier| earlier.initializer.as_deref())
                        .filter_map(|init| text_of(init.span()))
                        .any(|text| reads(text, name))
                })
        })
        .map(|(_, field)| field.name.span)
        .collect()
}

/// The prelude class standing behind `extends Map` and its kin, and the method
/// its constructor calls on the new object (§24.1.1.1, §24.2.1.1).
fn collection_wrapper(base: &str) -> Option<(&'static str, &'static str)> {
    match base {
        "Map" => Some(("__BuiltinMap", "set")),
        "Set" => Some(("__BuiltinSet", "add")),
        "WeakMap" => Some(("__BuiltinWeakMap", "set")),
        "WeakSet" => Some(("__BuiltinWeakSet", "add")),
        _ => None,
    }
}

fn class_named<'a>(source: &str, classes: &'a [ast::Class], name: &str) -> Option<&'a ast::Class> {
    classes.iter().find(|c| name_is(source, &c.name, name))
}

/// The literal-default fields of `class` that a base constructor reads off
/// `this`. §10.2.2 / §15.7.14: a derived class defines its fields only once
/// `super()` returns, so that read is `undefined`, which neither a default
/// stored at allocation nor a typed slot can answer. A name some ancestor also
/// declares is left alone: the base reads its own field there.
fn read_by_base_constructor(
    source: &str,
    classes: &[ast::Class],
    class: &ast::Class,
) -> Vec<Span> {
    let is_identifier = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let text_of = |span: Span| source.get(span.start as usize..span.end as usize);
    let mut ancestors: Vec<&ast::Class> = Vec::new();
    let mut current = class;
    // Only classes of the program: a built-in constructor knows no field of theirs.
    let prelude_start = source.rfind(super::PRELUDE_MARK).unwrap_or(usize::MAX);
    // Bounded: a cyclic `extends` chain is diagnosed elsewhere.
    for _ in 0..classes.len() {
        let parent = current
            .base
            .as_ref()
            .and_then(|base| text_of(base.span))
            .and_then(|name| class_named(source, classes, name));
        let Some(parent) = parent else { break };
        if parent.span.start as usize >= prelude_start || name_is(source, &parent.name, "Error") {
            break;
        }
        ancestors.push(parent);
        current = parent;
    }
    let reads = |name: &str| {
        ancestors
            .iter()
            .flat_map(|parent| &parent.methods)
            .filter(|m| !m.is_static && name_is(source, &m.name, "constructor"))
            .filter_map(|m| text_of(m.span))
            .any(|text| {
                ["this.", "this as any)."].iter().any(|receiver| {
                    text.match_indices(receiver).any(|(at, _)| {
                        text[at + receiver.len()..].strip_prefix(name).is_some_and(|rest| {
                            let after = rest.trim_start();
                            !rest.starts_with(is_identifier)
                                // A plain store is not a read.
                                && !(after.starts_with('=') && !after.starts_with("=="))
                        })
                    })
                })
            })
    };
    class
        .fields
        .iter()
        .filter(|field| {
            !field.is_static
                && !field.is_private
                && field.decorators.is_empty()
                && field.initializer.as_deref().is_some_and(is_literal_default)
                && text_of(field.name.span).is_some_and(|name| {
                    !ancestors
                        .iter()
                        .flat_map(|parent| &parent.fields)
                        .any(|f| !f.is_static && name_is(source, &f.name, name))
                        && reads(name)
                })
        })
        .map(|field| field.name.span)
        .collect()
}

/// Parameters of the nearest constructor up `class`'s base chain (empty when
/// no ancestor declares one). `None` when the chain cannot be resolved
/// statically or the constructor takes a rest parameter, which `super(...)`
/// forwarding cannot express.
fn inherited_ctor_params(
    source: &str,
    classes: &[ast::Class],
    class: &ast::Class,
) -> Option<Vec<ast::Param>> {
    let mut current = class;
    for _ in 0..classes.len() + 1 {
        let base = current.base.as_ref()?;
        let base_name = source.get(base.span.start as usize..base.span.end as usize)?;
        let parent = class_named(source, classes, base_name).or_else(|| {
            class_named(source, classes, collection_wrapper(base_name)?.0)
        })?;
        if let Some(ctor) = parent
            .methods
            .iter()
            .find(|m| !m.is_static && name_is(source, &m.name, "constructor"))
        {
            if ctor.params.iter().any(|p| p.is_rest) {
                return None;
            }
            return Some(ctor.params.clone());
        }
        if parent.base.is_none() {
            return Some(Vec::new());
        }
        current = parent;
    }
    None
}

/// Rewrite `program` so order-sensitive instance field initializers run inside
/// constructors. Returns `None` when nothing needs rewriting.
pub(crate) fn hoist(source: &str, program: &ast::Program) -> Option<ast::Program> {
    let prelude_start = source.rfind(super::PRELUDE_MARK).unwrap_or(usize::MAX);
    // A standalone `class Error` (the prelude's, compiled by itself) is built by
    // the runtime just the same.
    let of_prelude = |class: &ast::Class| {
        class.span.start as usize >= prelude_start || name_is(source, &class.name, "Error")
    };
    let hoistable = |class: &ast::Class| {
        class.decorators.is_empty()
            && (class.base.is_none()
                || inherited_ctor_params(source, &program.classes, class).is_some()
                || class
                    .methods
                    .iter()
                    .any(|m| !m.is_static && name_is(source, &m.name, "constructor")))
            && (class
                .fields
                .iter()
                .any(|f| moves_to_constructor(source, of_prelude(class), f))
                || (!of_prelude(class)
                    && !read_by_base_constructor(source, &program.classes, class).is_empty())
                || (!of_prelude(class)
                    && class.fields.iter().any(is_restorable)
                    && restores_literals(source, &program.classes, class)))
    };
    if !program.classes.iter().any(hoistable) {
        return None;
    }
    let this_name = find_word(source, "this").map_or_else(|| ast::synthetic_ident("this"), |span| ast::Name { span });
    let ctor_name = find_word(source, "constructor").map_or_else(|| ast::synthetic_ident("constructor"), |span| ast::Name { span });
    let mut out = program.clone();
    let mut changed = false;
    for class in &mut out.classes {
        if !hoistable(class) {
            continue;
        }
        // Collect and neutralize the order-sensitive initializers.
        let mut statements: Vec<ast::Stmt> = Vec::new();
        let of_prelude = of_prelude(class);
        let restores = !of_prelude && restores_literals(source, &program.classes, class);
        let early = if of_prelude {
            Vec::new()
        } else {
            let mut early = read_before_defined(source, class);
            early.extend(read_by_base_constructor(source, &program.classes, class));
            early
        };
        for field in &mut class.fields {
            let read_early = early.contains(&field.name.span);
            if read_early {
                // An empty type annotation is `any`: the slot has to hold
                // `undefined` until the constructor reaches the field.
                field.ty = ast::TypeAnnotation {
                    name: ast::Name {
                        span: Span::new(field.name.span.start, field.name.span.start),
                    },
                    is_array: false,
                    array_depth: 0,
                    nullable: false,
                };
            }
            let moves = read_early || moves_to_constructor(source, of_prelude, field);
            if !moves && !(restores && is_restorable(field)) {
                continue;
            }
            let computed_slot = is_computed_field_slot(field);
            let value = if moves {
                let value = *field.initializer.take().expect("checked above");
                field.initializer = Some(Box::new(ast::Expr::Unary {
                    op: ast::UnaryOp::Void,
                    operand: Box::new(ast::Expr::Number {
                        value: 0.0,
                        span: field.name.span,
                    }),
                    span: field.name.span,
                }));
                value
            } else {
                // The default table keeps the literal; this stores it again.
                field.initializer.as_deref().expect("a literal").clone()
            };
            let span = value.span();
            if computed_slot {
                // The initializer only defines the property on `this`; the
                // hidden slot itself is never read.
                statements.push(ast::Stmt::Expr(value));
            } else {
                let this = Box::new(ast::Expr::Ident(this_name));
                statements.push(ast::Stmt::Expr(ast::Expr::FieldAssign {
                    // A private store is spelled over a `PrivateField` target.
                    object: if field.is_private {
                        Box::new(ast::Expr::PrivateField {
                            object: this,
                            field: field.name,
                            span,
                        })
                    } else {
                        this
                    },
                    field: field.name,
                    value: Box::new(value),
                    span,
                }));
            }
        }
        if statements.is_empty() {
            continue;
        }
        changed = true;
        let ctor = class
            .methods
            .iter_mut()
            .find(|m| !m.is_static && name_is(source, &m.name, "constructor"));
        match ctor {
            Some(ctor) => {
                let super_at = ctor.body.statements.iter().position(|s| {
                    matches!(s, ast::Stmt::Expr(ast::Expr::Call { callee, .. }) if name_is(source, callee, "super"))
                });
                // `arguments` is built first: an initializer may call functions.
                let head = usize::from(matches!(
                    ctor.body.statements.first(),
                    Some(ast::Stmt::Let { name, .. }) if name_is(source, name, "arguments")
                ));
                let at = super_at.map_or(head, |i| i + 1);
                ctor.body.statements.splice(at..at, statements);
            }
            None => {
                let mut statements = statements;
                let mut params = Vec::new();
                if class.base.is_some() {
                    params = inherited_ctor_params(source, &program.classes, class)
                        .unwrap_or_default();
                    let super_name = find_word(source, "super")
                        .map_or_else(|| ast::synthetic_ident("super"), |span| ast::Name { span });
                    let args = params.iter().map(|p| ast::Expr::Ident(p.name)).collect();
                    statements.insert(
                        0,
                        ast::Stmt::Expr(ast::Expr::Call {
                            callee: super_name,
                            args,
                            span: class.span,
                        }),
                    );
                }
                class.methods.push(ast::Function {
                    name: ctor_name,
                    type_params: Vec::new(),
                    decorators: Vec::new(),
                    params,
                    return_type: None,
                    is_extern: false,
                    is_static: false,
                    accessor: None,
                    external_module: None,
                    is_async: false,
                    is_generator: false,
                    body: ast::Block {
                        statements,
                        span: class.span,
                    },
                    span: class.span,
                });
            }
        }
    }
    changed.then_some(out)
}
