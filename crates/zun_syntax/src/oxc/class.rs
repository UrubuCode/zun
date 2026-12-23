use super::*;

/// First index in `Class::methods` for each (name, accessor, static) member.
type MethodIndex =
    std::collections::HashMap<(String, Option<crate::ast::AccessorKind>, bool), usize>;

thread_local! {
    /// Per-compilation counter for synthetic computed-field key/slot names
    /// (`__ck{n}` / `__cf{n}`). Reset at the top of `parse_subset` so the
    /// generated names are deterministic across repeated compiles in the same
    /// process / thread.
    pub(super) static COMPUTED_FIELD_COUNTER: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Map an OXC decorator node to our [`crate::ast::Decorator`].
///
/// Phase 1 is syntax only. The callee is the decorator expression (an
/// identifier or member-access chain); the `@foo(...)` call form carries its
/// arguments, a bare `@foo` carries `None`. Unsupported callee/argument forms
/// surface as an explicit error (no silent drop) because `convert_expression`
/// and `convert_argument` reject what they cannot represent.
pub(super) fn convert_decorator(
    source: &str,
    decorator: &OxcDecorator<'_>,
) -> Result<crate::ast::Decorator, String> {
    let span = |span: oxc_span::Span| Span::new(span.start, span.end);
    let (callee, args) = match &decorator.expression {
        Expression::CallExpression(call) => {
            let mut args = Vec::with_capacity(call.arguments.len());
            for argument in &call.arguments {
                args.push(convert_argument(source, argument)?);
            }
            (convert_expression(source, &call.callee)?, Some(args))
        }
        other => (convert_expression(source, other)?, None),
    };
    Ok(crate::ast::Decorator {
        callee,
        args,
        span: span(decorator.span),
    })
}

pub(super) fn convert_class_declaration(
    source: &str,
    class_declaration: &oxc_ast::ast::Class<'_>,
) -> Result<crate::ast::Class, Vec<String>> {
    let mut names: Vec<(String, bool)> = Vec::new();
    for element in &class_declaration.body.body {
        match element {
            ClassElement::PropertyDefinition(property) => {
                if let PropertyKey::PrivateIdentifier(identifier) = &property.key {
                    names.push((identifier.name.to_string(), property.r#static));
                }
            }
            ClassElement::MethodDefinition(method) => {
                if let PropertyKey::PrivateIdentifier(identifier) = &method.key {
                    names.push((identifier.name.to_string(), method.r#static));
                }
            }
            _ => {}
        }
    }
    let id_span = class_declaration
        .id
        .as_ref()
        .map(|id| Span::new(id.span.start, id.span.end))
        .unwrap_or(Span::new(
            class_declaration.span.start,
            class_declaration.span.end,
        ));
    // Inside this class its private names are the checker's, even when an
    // enclosing run-time class declares the same name.
    let _privates = shadow_private_names(names.iter().map(|(name, _)| name.as_str()));
    PRIVATE_SCOPES.with(|scopes| scopes.borrow_mut().push((id_span, names)));
    // A static class's members have the ordinary `this` and leave `super` to
    // the checker, even when the class sits inside a run-time class member.
    let _frames = enter_member_frames(None, None);
    let result = convert_class_declaration_inner(source, class_declaration);
    PRIVATE_SCOPES.with(|scopes| scopes.borrow_mut().pop());
    result
}

pub(super) fn convert_class_declaration_inner(
    source: &str,
    class_declaration: &oxc_ast::ast::Class<'_>,
) -> Result<crate::ast::Class, Vec<String>> {
    // Anonymous class expressions get their name patched by the caller.
    let id_span = class_declaration
        .id
        .as_ref()
        .map(|id| id.span)
        .unwrap_or(class_declaration.span);
    let base = convert_heritage(source, class_declaration)?;
    let null_heritage = class_declaration.heritage.as_ref().is_some_and(|heritage| {
        matches!(peel_heritage(&heritage.expression), Expression::NullLiteral(_))
    });
    let mut fields = Vec::new();
    let mut methods = Vec::new();
    let mut method_index = MethodIndex::new();
    let mut symbol_methods = Vec::new();
    // `constructor(public x: T)` declares the field ahead of the written ones.
    for element in &class_declaration.body.body {
        if let ClassElement::MethodDefinition(method) = element {
            declare_parameter_properties(source, method, &mut fields)?;
        }
    }
    for element in &class_declaration.body.body {
        match element {
            ClassElement::PropertyDefinition(property)
                if property.computed
                    && property.key.as_expression().is_some()
                    && class_declaration.id.is_some() =>
            {
                convert_computed_field(source, class_declaration, property, &mut fields)?;
            }
            ClassElement::PropertyDefinition(property) => {
                convert_field(source, property, &mut fields)?;
            }
            ClassElement::MethodDefinition(method) => {
                convert_method(
                    source,
                    class_declaration,
                    method,
                    &mut methods,
                    &mut method_index,
                    &mut symbol_methods,
                )?;
            }
            ClassElement::StaticBlock(block) => {
                convert_static_block(source, block, &mut fields)?;
            }
            _ => {
                return Err(vec![
                    "OXC adapter does not support this class element yet".into()
                ])
            }
        }
    }
    // JS classes create fields by assignment: `this.name = …` in a
    // constructor declares an `any` field. In a derived class the name may be
    // a member of the base; sema, which knows the base, drops those.
    infer_constructor_fields(source, class_declaration, &mut fields, &methods);
    Ok(crate::ast::Class {
        name: Name {
            span: Span::new(id_span.start, id_span.end),
        },
        // OXC adapter erases generic type parameters (see above).
        type_params: Vec::new(),
        base,
        null_heritage,
        decorators: class_declaration
            .decorators
            .iter()
            .map(|decorator| convert_decorator(source, decorator))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| vec![error])?,
        fields,
        methods,
        symbol_methods,
        span: Span::new(class_declaration.span.start, class_declaration.span.end),
        local: false,
        scope: None,
    })
}

/// Peel parentheses and TS casts off a heritage expression.
pub(super) fn peel_heritage<'a, 'b>(mut expression: &'b Expression<'a>) -> &'b Expression<'a> {
    loop {
        match expression {
            Expression::ParenthesizedExpression(inner) => expression = &inner.expression,
            Expression::TSAsExpression(inner) => expression = &inner.expression,
            Expression::TSNonNullExpression(inner) => expression = &inner.expression,
            _ => return expression,
        }
    }
}

/// Resolve the `extends` clause to a static base class name.
///
/// A bare identifier (possibly cast) is the base. Any other expression is
/// evaluated once, at the class definition point, into a hidden temp (so side
/// effects, ordering and thrown errors are preserved); the base is then taken
/// from the `typeof Name` return annotation of a called top-level function when
/// one is declared, and the class is base-less otherwise.
fn convert_heritage(
    source: &str,
    class_declaration: &oxc_ast::ast::Class<'_>,
) -> Result<Option<Name>, Vec<String>> {
    let Some(heritage) = class_declaration.heritage.as_ref() else {
        return Ok(None);
    };
    let expression = peel_heritage(&heritage.expression);
    if matches!(expression, Expression::NullLiteral(_)) {
        return Ok(None);
    }
    let self_name = class_declaration.id.as_ref().map(|id| id.name.as_str());
    if let Expression::Identifier(identifier) = expression {
        if Some(identifier.name.as_str()) != self_name {
            return Ok(Some(Name {
                span: Span::new(identifier.span.start, identifier.span.end),
            }));
        }
    }
    // A class expression is hoisted like any other class, so it is a static
    // base under the name it is hoisted with.
    if matches!(expression, Expression::ClassExpression(_)) {
        set_new_callee_class(true);
        let hoisted = convert_expression(source, expression);
        set_new_callee_class(false);
        if let Expr::Ident(name) = hoisted.map_err(|error| vec![error])? {
            return Ok(Some(name));
        }
        return Err(vec![
            "OXC adapter: a class-expression base did not hoist to a class".into(),
        ]);
    }
    let span = Span::new(expression.span().start, expression.span().end);
    // `class C extends C {}`: the heritage is evaluated while the class
    // binding is uninitialized, so the definition throws.
    if let Expression::Identifier(identifier) = expression {
        CLASS_TRAILING.with(|cells| {
            cells.borrow_mut().push(Stmt::Throw {
                value: Expr::New {
                    class: crate::ast::synthetic_ident("ReferenceError"),
                    args: vec![Expr::String {
                        value: format!("Cannot access '{}' before initialization", identifier.name),
                        span,
                    }],
                    span,
                },
                span,
            })
        });
        return Ok(None);
    }
    let value = convert_expression(source, expression).map_err(|error| vec![error])?;
    let n = COMPUTED_FIELD_COUNTER.with(|counter| {
        let n = counter.get();
        counter.set(n + 1);
        n
    });
    CLASS_TRAILING.with(|cells| {
        cells.borrow_mut().push(Stmt::Let {
            name: crate::ast::synthetic_ident(&format!("__hb{n}")),
            ty: None,
            init: value,
            span,
        })
    });
    // `f()` where `function f(...): typeof Name` names its base statically.
    if let Expression::CallExpression(call) = expression {
        if let Expression::Identifier(callee) = &call.callee {
            if let Some((start, end)) = declared_typeof_return(source, callee.name.as_str()) {
                return Ok(Some(Name {
                    span: Span::new(start as u32, end as u32),
                }));
            }
        }
    }
    Ok(None)
}

/// Locate `function <callee>(...): typeof <Name>` in the source and return the
/// byte range of `<Name>`.
pub(super) fn declared_typeof_return(source: &str, callee: &str) -> Option<(usize, usize)> {
    let needle = format!("function {callee}(");
    let at = source.find(&needle)?;
    let rest = &source[at..];
    let close = rest.find(')')?;
    let after = rest[close + 1..].trim_start();
    let after = after.strip_prefix(':')?.trim_start();
    let after = after.strip_prefix("typeof")?;
    let trimmed = after.trim_start();
    let len = trimmed
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(trimmed.len());
    if len == 0 {
        return None;
    }
    let name_start = source.len() - trimmed.len();
    Some((name_start, name_start + len))
}

/// A field with a run-time computed key. The key is evaluated once, when the
/// class is defined (a module-level temp); every instance then defines the
/// property from a hidden initializer slot, which keeps the initialization
/// order of the fields.
fn convert_computed_field(
    source: &str,
    class_declaration: &oxc_ast::ast::Class<'_>,
    property: &oxc_ast::ast::PropertyDefinition<'_>,
    fields: &mut Vec<crate::ast::ClassField>,
) -> Result<(), Vec<String>> {
    let n = COMPUTED_FIELD_COUNTER.with(|counter| {
        let n = counter.get();
        counter.set(n + 1);
        n
    });
    let member_span = Span::new(property.span.start, property.span.end);
    let key_expression = property
        .key
        .as_expression()
        .ok_or_else(|| vec!["OXC adapter requires an expression computed field key".to_owned()])?;
    let key = convert_expression(source, key_expression).map_err(|error| vec![error])?;
    // §15.7.10 ClassFieldDefinitionEvaluation: the name goes through
    // ToPropertyKey when the class is defined, so a `toString` runs once
    // there and not again for every instance.
    let key = Expr::Call {
        callee: crate::ast::synthetic_ident("__zunPropertyKey"),
        args: vec![key],
        span: member_span,
    };
    let value = match property.value.as_ref() {
        Some(expression) => convert_expression(source, expression).map_err(|error| vec![error])?,
        None => Expr::Unary {
            op: crate::ast::UnaryOp::Void,
            operand: Box::new(Expr::Number {
                value: 0.0,
                span: member_span,
            }),
            span: member_span,
        },
    };
    let slot = |name: &str, value: Expr| {
        crate::ast::ObjectMember::Property(crate::ast::ObjectProperty {
            key: crate::ast::PropertyKey::Ident(crate::ast::synthetic_ident(name)),
            value,
            kind: crate::ast::PropertyKind::Init,
            shorthand: false,
        })
    };
    let flag = |name: &str| {
        slot(
            name,
            Expr::Bool {
                value: true,
                span: member_span,
            },
        )
    };
    let define = |target: Expr, key: Expr, value: Expr| Expr::MethodCall {
        receiver: Box::new(Expr::Ident(crate::ast::synthetic_ident("Object"))),
        method: crate::ast::synthetic_ident("defineProperty"),
        args: vec![
            target,
            key,
            Expr::ObjectLiteral {
                properties: vec![
                    slot("value", value),
                    flag("writable"),
                    flag("enumerable"),
                    flag("configurable"),
                ],
                span: member_span,
            },
        ],
        span: member_span,
    };
    let class_id = class_declaration
        .id
        .as_ref()
        .ok_or_else(|| vec!["OXC adapter requires a named class".to_owned()])?;
    // §15.7.14: every computed key is evaluated, in source order, before any
    // static field or static block runs.
    let key_temp = crate::ast::synthetic_ident(&format!("__ck{n}"));
    CLASS_TRAILING.with(|cells| {
        cells.borrow_mut().push(Stmt::Let {
            name: key_temp,
            ty: None,
            init: key,
            span: member_span,
        })
    });
    if property.r#static {
        // A static element like a `static {}` block, so that the two run
        // interleaved in source order.
        let class_ref = Expr::Ident(Name {
            span: Span::new(class_id.span.start, class_id.span.end),
        });
        fields.push(crate::ast::ClassField {
            name: crate::ast::synthetic_ident(&format!("__cf{n}")),
            decorators: Vec::new(),
            ty: crate::ast::TypeAnnotation {
                name: Name {
                    span: Span::new(property.span.start, property.span.start),
                },
                is_array: false,
                array_depth: 0,
                nullable: false,
            },
            is_static: true,
            is_private: true,
            is_optional: false,
            initializer: Some(Box::new(define(class_ref, Expr::Ident(key_temp), value))),
        });
    } else {
        fields.push(crate::ast::ClassField {
            name: crate::ast::synthetic_ident(&format!("__cf{n}")),
            decorators: Vec::new(),
            ty: crate::ast::TypeAnnotation {
                name: Name {
                    span: Span::new(property.span.start, property.span.start),
                },
                is_array: false,
                array_depth: 0,
                nullable: false,
            },
            is_static: false,
            is_private: true,
            // A computed key is defined with `Object.defineProperty`, never
            // through a typed slot, so optionality cannot apply to it.
            is_optional: false,
            initializer: Some(Box::new(define(
                Expr::Ident(crate::ast::synthetic_ident("this")),
                Expr::Ident(key_temp),
                value,
            ))),
        });
    }
    Ok(())
}

/// The name of a TypeScript parameter property (`public`, `private`,
/// `protected`, `readonly` or `override` on a constructor parameter).
pub(super) fn parameter_property_name(parameter: &oxc_ast::ast::FormalParameter<'_>) -> Option<Span> {
    if parameter.accessibility.is_none() && !parameter.readonly && !parameter.r#override {
        return None;
    }
    match &parameter.pattern {
        BindingPattern::BindingIdentifier(id) => Some(Span::new(id.span.start, id.span.end)),
        _ => None,
    }
}

/// `undefined`, for a field whose value is stored by the constructor.
fn undefined_initializer(span: Span) -> Option<Box<Expr>> {
    Some(Box::new(Expr::Unary {
        op: crate::ast::UnaryOp::Void,
        operand: Box::new(Expr::Number { value: 0.0, span }),
        span,
    }))
}

/// `this.<name> = <name>;`, the store of a parameter property.
pub(super) fn store_parameter_property(this: Expr, span: Span) -> Stmt {
    Stmt::Expr(Expr::FieldAssign {
        object: Box::new(this),
        field: Name { span },
        value: Box::new(Expr::Ident(Name { span })),
        span,
    })
}

/// Declare the fields of a constructor's parameter properties. The stores are
/// added to the constructor body by `build_method_function`.
fn declare_parameter_properties(
    source: &str,
    method: &oxc_ast::ast::MethodDefinition<'_>,
    fields: &mut Vec<crate::ast::ClassField>,
) -> Result<(), Vec<String>> {
    if method.kind != MethodDefinitionKind::Constructor || method.value.body.is_none() {
        return Ok(());
    }
    for parameter in &method.value.params.items {
        let Some(span) = parameter_property_name(parameter) else {
            continue;
        };
        let ty = convert_type_annotation(source, parameter.type_annotation.as_deref())
            .map_err(|error| vec![error])?
            .unwrap_or(crate::ast::TypeAnnotation {
                name: Name {
                    span: Span::new(span.start, span.start),
                },
                is_array: false,
                array_depth: 0,
                nullable: false,
            });
        fields.push(crate::ast::ClassField {
            name: Name { span },
            decorators: Vec::new(),
            ty,
            is_static: false,
            is_private: false,
            // `constructor(private a?: number)`: the parameter property declares
            // a field that the caller may leave absent.
            is_optional: parameter.optional,
            initializer: undefined_initializer(span),
        });
    }
    Ok(())
}

/// Where a constructor's own statements start: after its `super(...)` call, or
/// at `head` in a class with no such call.
pub(super) fn after_super_call(
    source: &str,
    body: &oxc_ast::ast::FunctionBody<'_>,
    statements: &[Stmt],
    head: usize,
) -> usize {
    let call = body.statements.iter().find_map(|statement| match statement {
        Statement::ExpressionStatement(statement) => match &statement.expression {
            Expression::CallExpression(call) if matches!(call.callee, Expression::Super(_)) => {
                Some(call.span.start)
            }
            _ => None,
        },
        _ => None,
    });
    let Some(start) = call else { return head };
    debug_assert!(source[start as usize..].starts_with("super"));
    statements
        .iter()
        .position(|statement| matches!(statement, Stmt::Expr(expr) if expr.span().start == start))
        .map_or(head, |index| index + 1)
}

/// A plain (identifier-keyed) class field.
fn convert_field(
    source: &str,
    property: &oxc_ast::ast::PropertyDefinition<'_>,
    fields: &mut Vec<crate::ast::ClassField>,
) -> Result<(), Vec<String>> {
    let (field_span, is_private) = match &property.key {
        PropertyKey::StaticIdentifier(identifier) => {
            (Span::new(identifier.span.start, identifier.span.end), false)
        }
        PropertyKey::PrivateIdentifier(identifier) => {
            (Span::new(identifier.span.start, identifier.span.end), true)
        }
        _ => {
            return Err(vec![
                "OXC adapter supports identifier class fields only".into()
            ])
        }
    };
    // A field without an explicit (or nameable) type erases
    // to `any`, encoded as a zero-width type span that sema
    // resolves to `Ty::Any` (JS/TS erasure semantics).
    let type_annotation = convert_type_annotation(source, property.type_annotation.as_deref())
        .map_err(|error| vec![error])?
        .unwrap_or(crate::ast::TypeAnnotation {
            name: Name {
                span: Span::new(field_span.start, field_span.start),
            },
            is_array: false,
            array_depth: 0,
            nullable: false,
        });
    fields.push(crate::ast::ClassField {
        name: Name { span: field_span },
        decorators: property
            .decorators
            .iter()
            .map(|decorator| convert_decorator(source, decorator))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| vec![error])?,
        ty: type_annotation,
        is_static: property.r#static,
        is_private,
        is_optional: property.optional,
        // A field without an initializer defaults to
        // `undefined` (`void 0`), so the implicit
        // constructor always has a value for every slot.
        initializer: Some(Box::new(match property.value.as_ref() {
            Some(expression) => named_value(
                convert_expression(source, expression).map_err(|error| vec![error])?,
                field_span,
            ),
            None => Expr::Unary {
                op: crate::ast::UnaryOp::Void,
                operand: Box::new(Expr::Number {
                    value: 0.0,
                    span: field_span,
                }),
                span: field_span,
            },
        })),
    });
    Ok(())
}

/// A `static { ... }` block runs once with the other static initializers: a
/// synthetic static field (named by the block's own unique source text) whose
/// initializer is an immediately invoked arrow over the block body.
fn convert_static_block(
    source: &str,
    block: &oxc_ast::ast::StaticBlock<'_>,
    fields: &mut Vec<crate::ast::ClassField>,
) -> Result<(), Vec<String>> {
    let block_span = Span::new(block.span.start, block.span.end);
    let statements =
        convert_function_statements(source, &block.body, &[]).map_err(|error| vec![error])?;
    let arrow = Expr::Function(FunctionExpr {
        written_name: None,
        params: Vec::new(),
        return_type: convert_type_annotation(source, None).map_err(|error| vec![error])?,
        body: Block {
            statements,
            span: block_span,
        },
        is_arrow: true,
        is_async: false,
        is_generator: false,
        this_class: None,
        span: block_span,
    });
    fields.push(crate::ast::ClassField {
        name: Name { span: block_span },
        decorators: Vec::new(),
        ty: crate::ast::TypeAnnotation {
            name: Name {
                span: Span::new(block_span.start, block_span.start),
            },
            is_array: false,
            array_depth: 0,
            nullable: false,
        },
        is_static: true,
        is_private: false,
        // A synthetic field for a `static { ... }` block: not a declaration.
        is_optional: false,
        initializer: Some(Box::new(Expr::ComputedCall {
            callee: Box::new(arrow),
            args: Vec::new(),
            span: block_span,
        })),
    });
    Ok(())
}

/// Whether the program's own source declares a `get` / `set` accessor called
/// `name`, or names it as the key of a `defineProperty` call.
fn is_intercepted_name(source: &str, name: &str) -> bool {
    // The prelude follows the program behind this marker.
    let own = source
        .split("\n//# zun:prelude\n")
        .next()
        .unwrap_or(source);
    let is_identifier = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let accessor = ["get ", "set "].iter().any(|keyword| {
        let spelled = format!("{keyword}{name}");
        own.match_indices(&spelled).any(|(at, _)| {
            !own[..at].chars().next_back().is_some_and(is_identifier)
                && own[at + spelled.len()..].trim_start().starts_with('(')
        })
    });
    accessor
        || own.match_indices("defineProperty(").any(|(at, call)| {
            own[at + call.len()..]
                .split_once(',')
                .is_some_and(|(_, rest)| {
                    let rest = rest.trim_start();
                    ['"', '\''].iter().any(|quote| {
                        rest.strip_prefix(*quote)
                            .and_then(|key| key.strip_prefix(name))
                            .is_some_and(|after| after.starts_with(*quote))
                    })
                })
        })
}

/// JS classes create fields by assignment: `this.name = …` in a constructor
/// declares an `any` field (sema drops the ones a base declares).
fn infer_constructor_fields(
    source: &str,
    class_declaration: &oxc_ast::ast::Class<'_>,
    fields: &mut Vec<crate::ast::ClassField>,
    methods: &[Function],
) {
    for element in &class_declaration.body.body {
        let ClassElement::MethodDefinition(method) = element else {
            continue;
        };
        if method.kind != oxc_ast::ast::MethodDefinitionKind::Constructor {
            continue;
        }
        let (start, end) = (method.span.start as usize, method.span.end as usize);
        let text = &source[start..end];
        let bytes = text.as_bytes();
        let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
        // Both `this.name =` and `this['name'] =` spellings.
        let mut candidates: Vec<(usize, usize)> = Vec::new();
        for (marker, skip) in [("this.", 5usize), ("this['", 6), ("this[\"", 6), ("(this as any).", 14)] {
            let mut from = 0;
            while let Some(found) = text[from..].find(marker) {
                let at = from + found;
                from = at + skip;
                if at > 0 && (is_word(bytes[at - 1]) || bytes[at - 1] == b'.') {
                    continue;
                }
                candidates.push((at, skip));
            }
        }
        for (at, skip) in candidates {
            let quoted = skip == 6;
            let name_start = at + skip;
            let mut name_end = name_start;
            while name_end < bytes.len() && is_word(bytes[name_end]) {
                name_end += 1;
            }
            if name_end == name_start || !is_plain_identifier(&text[name_start..name_end]) {
                continue;
            }
            let mut cursor = name_end;
            if quoted {
                // closing quote and bracket
                if bytes.get(cursor).is_none_or(|b| *b != 39u8 && *b != b'"')
                    || bytes.get(cursor + 1) != Some(&b']')
                {
                    continue;
                }
                cursor += 2;
            }
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            let assigns = cursor < bytes.len()
                && bytes[cursor] == b'='
                && !matches!(bytes.get(cursor + 1), Some(b'=') | Some(b'>'));
            if !assigns {
                continue;
            }
            let field_name = &text[name_start..name_end];
            // `(this as any).x = v` asks for an ordinary [[Set]]. Where the
            // program also gives `x` an accessor or a descriptor, a declared
            // slot would swallow the write.
            if skip == 14 && is_intercepted_name(source, field_name) {
                continue;
            }
            let known = fields.iter().any(|field: &crate::ast::ClassField| {
                source.get(field.name.span.start as usize..field.name.span.end as usize)
                    == Some(field_name)
            }) || methods.iter().any(|method: &crate::ast::Function| {
                source.get(method.name.span.start as usize..method.name.span.end as usize)
                    == Some(field_name)
            });
            if known {
                continue;
            }
            let field_span = Span::new((start + name_start) as u32, (start + name_end) as u32);
            fields.push(crate::ast::ClassField {
                name: Name { span: field_span },
                decorators: Vec::new(),
                ty: crate::ast::TypeAnnotation {
                    name: Name {
                        span: Span::new(field_span.start, field_span.start),
                    },
                    is_array: false,
                    array_depth: 0,
                    nullable: false,
                },
                is_static: false,
                is_private: false,
                // Recovered from `this.x = ...` in the constructor; there is
                // no declaration to carry a `?`.
                is_optional: false,
                initializer: Some(Box::new(Expr::Unary {
                    op: crate::ast::UnaryOp::Void,
                    operand: Box::new(Expr::Number {
                        value: 0.0,
                        span: field_span,
                    }),
                    span: field_span,
                })),
            });
        }
    }
}

/// Convert one class method, accessor or computed-key member and register it
/// on the class.
fn convert_method(
    source: &str,
    class_declaration: &oxc_ast::ast::Class<'_>,
    method: &oxc_ast::ast::MethodDefinition<'_>,
    methods: &mut Vec<Function>,
    method_index: &mut MethodIndex,
    symbol_methods: &mut Vec<crate::ast::ClassSymbolMethod>,
) -> Result<(), Vec<String>> {
    let _super_context = push_super_context(
        class_declaration.id.as_ref().map(|id| Name {
            span: Span::new(id.span.start, id.span.end),
        }),
        method.r#static,
    );
    let (name_span, computed_key) = method_name_and_key(source, method)?;
    let Some(body) = method.value.body.as_ref() else {
        // `extern m(..): T;` arrives as a bodiless method
        // signature (see `preprocess_externs`).
        if let Some(module) = extern_mark(name_span.start) {
            push_extern_method(source, method, name_span, module, methods, method_index)?;
            return Ok(());
        }
        return Err(vec!["OXC adapter requires class method bodies".into()]);
    };
    let mut function = build_method_function(source, method, body, name_span)?;
    if method.kind == MethodDefinitionKind::Constructor {
        super::runtime_class::return_constructed(
            &mut function.body.statements,
            class_declaration.heritage.is_some(),
            Span::new(method.span.start, method.span.end),
        );
    }
    if install_runtime_computed_method(source, class_declaration, method, &computed_key)? {
        return Ok(());
    }
    register_method(
        source,
        method,
        computed_key,
        function,
        methods,
        method_index,
        symbol_methods,
    );
    Ok(())
}

/// A computed key (`[Symbol.iterator]() {}`) is lowered
/// to a Symbol-keyed side-table entry; a plain name is a
/// vtable method. `name_span` carries the key span in the
/// computed case (used only for diagnostics).
/// `['name']() {}` with a plain identifier-shaped literal is a named method.
fn method_name_and_key(
    source: &str,
    method: &oxc_ast::ast::MethodDefinition<'_>,
) -> Result<(Span, Option<Expr>), Vec<String>> {
    let literal_name = match (&method.key, method.computed) {
        (PropertyKey::StringLiteral(text), true)
            if text.value.as_str().is_some_and(is_plain_identifier)
                && (text.span.end - text.span.start) as usize
                    == text.value.as_str().map_or(0, str::len) + 2 =>
        {
            Some(Span::new(text.span.start + 1, text.span.end - 1))
        }
        _ => None,
    };
    let (name_span, computed_key) = if let Some(literal) = literal_name {
        (literal, None)
    } else if method.computed {
        let key_expression = method.key.as_expression().ok_or_else(|| {
            vec!["OXC adapter requires an expression computed method key".to_owned()]
        })?;
        let key = convert_expression(source, key_expression).map_err(|error| vec![error])?;
        (key.span(), Some(key))
    } else if let PropertyKey::StaticIdentifier(identifier) = &method.key {
        (Span::new(identifier.span.start, identifier.span.end), None)
    } else if let PropertyKey::PrivateIdentifier(identifier) = &method.key {
        (Span::new(identifier.span.start, identifier.span.end), None)
    } else {
        return Err(vec![
            "OXC adapter supports identifier class method names only".into(),
        ]);
    };
    Ok((name_span, computed_key))
}

/// A bodiless `extern` method signature becomes an extern `Function`.
fn push_extern_method(
    source: &str,
    method: &oxc_ast::ast::MethodDefinition<'_>,
    name_span: Span,
    module: Option<String>,
    methods: &mut Vec<Function>,
    method_index: &mut MethodIndex,
) -> Result<(), Vec<String>> {
    let mut prologue = Vec::new();
    let mut params = Vec::new();
    for parameter in &method.value.params.items {
        params.push(
            convert_formal_param(source, parameter, &mut prologue).map_err(|error| vec![error])?,
        );
    }
    let function = Function {
        name: Name { span: name_span },
        type_params: Vec::new(),
        decorators: Vec::new(),
        params,
        return_type: convert_type_annotation(source, method.value.return_type.as_deref())
            .map_err(|error| vec![error])?,
        is_extern: true,
        is_static: method.r#static,
        accessor: None,
        external_module: module,
        is_async: false,
        is_generator: false,
        body: Block {
            statements: Vec::new(),
            span: Span::new(method.span.start, method.span.end),
        },
        span: Span::new(method.span.start, method.span.end),
    };
    // Keep the first index for a given member, matching `find`'s semantics.
    let key = (
        source[function.name.span.start as usize..function.name.span.end as usize].to_owned(),
        function.accessor,
        function.is_static,
    );
    method_index.entry(key).or_insert(methods.len());
    methods.push(function);
    Ok(())
}

fn build_method_function(
    source: &str,
    method: &oxc_ast::ast::MethodDefinition<'_>,
    body: &oxc_ast::ast::FunctionBody<'_>,
    name_span: Span,
) -> Result<Function, Vec<String>> {
    // The method body uses the unified statement converter so
    // class methods support the same statement surface as any
    // other function body.
    let _scope = enter_function(&method.value.params, Some(body), method.value.span, false, method.value.r#async);
    let mut method_prologue = Vec::new();
    let mut params = Vec::with_capacity(method.value.params.items.len());
    for parameter in &method.value.params.items {
        params.push(
            convert_formal_param(source, parameter, &mut method_prologue)
                .map_err(|error| vec![error])?,
        );
    }
    let head = method_prologue.len();
    let mut method_statements = method_prologue;
    method_statements.extend(
        convert_function_statements(source, &body.statements, &param_names(&method.value.params))
            .map_err(|error| vec![error])?,
    );
    if method.kind == MethodDefinitionKind::Constructor {
        let stores: Vec<Stmt> = method
            .value
            .params
            .items
            .iter()
            .filter_map(parameter_property_name)
            .map(|name| store_parameter_property(Expr::Ident(crate::ast::synthetic_ident("this")), name))
            .collect();
        if !stores.is_empty() {
            let at = after_super_call(source, body, &method_statements, head);
            method_statements.splice(at..at, stores);
        }
    }
    if let Some(rest) = method.value.params.rest.as_ref() {
        let BindingPattern::BindingIdentifier(identifier) = &rest.rest.argument else {
            return Err(vec![
                "OXC adapter supports identifier rest parameters only".into()
            ]);
        };
        params.push(crate::ast::Param {
            name: Name {
                span: Span::new(identifier.span.start, identifier.span.end),
            },
            ty: convert_type_annotation(source, rest.type_annotation.as_deref())
                .map_err(|error| vec![error])?,
            default_value: None,
            is_rest: true,
        });
    }
    inject_arguments_object(
        source,
        Span::new(method.span.start, method.span.end),
        &mut params,
        &mut method_statements,
    );
    let decorators = method
        .decorators
        .iter()
        .map(|decorator| convert_decorator(source, decorator))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| vec![error])?;
    let function = Function {
        name: Name { span: name_span },
        // The OXC adapter is a partial secondary path; it
        // erases generic type parameters (the hand parser
        // carries them). Generics are erased either way.
        type_params: Vec::new(),
        decorators,
        params,
        return_type: convert_type_annotation(source, method.value.return_type.as_deref())
            .map_err(|error| vec![error])?,
        is_extern: false,
        // A computed-key member is modeled as a static
        // method (no implicit `this`).
        is_static: method.r#static,
        accessor: match method.kind {
            MethodDefinitionKind::Get => Some(crate::ast::AccessorKind::Get),
            MethodDefinitionKind::Set => Some(crate::ast::AccessorKind::Set),
            _ => None,
        },
        external_module: None,
        is_async: method.value.r#async,
        is_generator: method.value.generator,
        body: Block {
            statements: generator_body(
                source,
                method.value.generator,
                method_statements,
                Span::new(body.span.start, body.span.end),
            ),
            span: Span::new(body.span.start, body.span.end),
        },
        span: Span::new(method.span.start, method.span.end),
    };
    Ok(function)
}

/// A computed key that is not a well-known `Symbol.x` is only known at run
/// time: the member is installed on the class (or its prototype) by a
/// statement emitted after the declaration. Returns whether it was installed.
fn install_runtime_computed_method(
    source: &str,
    class_declaration: &oxc_ast::ast::Class<'_>,
    method: &oxc_ast::ast::MethodDefinition<'_>,
    computed_key: &Option<Expr>,
) -> Result<bool, Vec<String>> {
    if let (Some(key), Some(class_id)) = (computed_key.as_ref(), class_declaration.id.as_ref()) {
        let well_known = matches!(key, Expr::Field { object, .. }
            if matches!(object.as_ref(), Expr::Ident(n) if source.get(n.span.start as usize..n.span.end as usize) == Some("Symbol")));
        if !well_known {
            let function_value =
                convert_oxc_function(source, &method.value).map_err(|error| vec![error])?;
            let mut function_value = function_value;
            if let (Expr::Function(function), false) = (&mut function_value, method.r#static) {
                function.this_class = Some(Name {
                    span: Span::new(class_id.span.start, class_id.span.end),
                });
            }
            let class_ref = Expr::Ident(Name {
                span: Span::new(class_id.span.start, class_id.span.end),
            });
            let target = if method.r#static {
                class_ref
            } else {
                Expr::Field {
                    object: Box::new(class_ref),
                    field: crate::ast::synthetic_ident("prototype"),
                    span: Span::new(method.span.start, method.span.end),
                }
            };
            let flag = |name: &str, value: bool| {
                crate::ast::ObjectMember::Property(crate::ast::ObjectProperty {
                    key: crate::ast::PropertyKey::Ident(crate::ast::synthetic_ident(name)),
                    value: Expr::Bool {
                        value,
                        span: Span::new(method.span.start, method.span.end),
                    },
                    kind: crate::ast::PropertyKind::Init,
                    shorthand: false,
                })
            };
            let slot = |name: &str, value: Expr| {
                crate::ast::ObjectMember::Property(crate::ast::ObjectProperty {
                    key: crate::ast::PropertyKey::Ident(crate::ast::synthetic_ident(name)),
                    value,
                    kind: crate::ast::PropertyKind::Init,
                    shorthand: false,
                })
            };
            let member_span = Span::new(method.span.start, method.span.end);
            // The key is evaluated once, as the specification evaluates it: it
            // is read by both the naming helper and the define call, and a key
            // expression with a side effect ran twice.
            let n = COMPUTED_FIELD_COUNTER.with(|counter| {
                let n = counter.get();
                counter.set(n + 1);
                n
            });
            let key_temp = crate::ast::synthetic_ident(&format!("__ck{n}"));
            CLASS_TRAILING.with(|cells| {
                cells.borrow_mut().push(Stmt::Let {
                    name: key_temp,
                    ty: None,
                    init: key.clone(),
                    span: member_span,
                })
            });
            // The specification names a computed-key member at class-definition
            // time; this desugaring makes it an anonymous function expression,
            // which reports no name, so the helper applies the name the key
            // gives it.
            let named = |kind: f64, value: Expr| Expr::Call {
                callee: crate::ast::synthetic_ident("__zunNameClassMember"),
                args: vec![
                    value,
                    Expr::Ident(key_temp),
                    Expr::Number { value: kind, span: member_span },
                ],
                span: member_span,
            };
            let members = match method.kind {
                MethodDefinitionKind::Get => {
                    vec![slot("get", named(1.0, function_value)), flag("configurable", true)]
                }
                MethodDefinitionKind::Set => {
                    vec![slot("set", named(2.0, function_value)), flag("configurable", true)]
                }
                _ => vec![
                    slot("value", named(0.0, function_value)),
                    flag("writable", true),
                    flag("configurable", true),
                ],
            };
            CLASS_TRAILING.with(|cells| {
                cells.borrow_mut().push(Stmt::Expr(Expr::MethodCall {
                    receiver: Box::new(Expr::Ident(crate::ast::synthetic_ident("Object"))),
                    method: crate::ast::synthetic_ident("defineProperty"),
                    args: vec![
                        target,
                        Expr::Ident(key_temp),
                        Expr::ObjectLiteral {
                            properties: members,
                            span: member_span,
                        },
                    ],
                    span: member_span,
                }))
            });
            return Ok(true);
        }
    }
    Ok(false)
}

fn register_method(
    source: &str,
    method: &oxc_ast::ast::MethodDefinition<'_>,
    computed_key: Option<Expr>,
    function: Function,
    methods: &mut Vec<Function>,
    method_index: &mut MethodIndex,
    symbol_methods: &mut Vec<crate::ast::ClassSymbolMethod>,
) {
    match computed_key {
        Some(key) => symbol_methods.push(crate::ast::ClassSymbolMethod {
            key,
            function,
            span: Span::new(method.span.start, method.span.end),
        }),
        None => {
            // A later declaration of the same member (same
            // name, accessor kind, staticness) replaces the
            // earlier one, as in JS.
            let key = (
                source[function.name.span.start as usize..function.name.span.end as usize]
                    .to_owned(),
                function.accessor,
                function.is_static,
            );
            if let Some(&index) = method_index.get(&key) {
                methods[index] = function;
            } else {
                method_index.insert(key, methods.len());
                methods.push(function);
            }
        }
    }
}

thread_local! {
    /// The class (and whether the method being converted is static) that a
    /// `super[key]` expression in the current method body refers to. A stack:
    /// a class declared inside a method body nests.
    static SUPER_CONTEXT: std::cell::RefCell<Vec<Option<(Name, bool)>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Pops the `super` context pushed by [`push_super_context`] when dropped.
pub(super) struct SuperContextGuard;

impl Drop for SuperContextGuard {
    fn drop(&mut self) {
        SUPER_CONTEXT.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}

pub(super) fn push_super_context(class_name: Option<Name>, is_static: bool) -> SuperContextGuard {
    SUPER_CONTEXT.with(|stack| stack.borrow_mut().push(class_name.map(|name| (name, is_static))));
    SuperContextGuard
}

/// The home object a computed `super[key]` reads from: the base class's
/// prototype (`Object.getPrototypeOf(C.prototype)`) in an instance method,
/// the base class itself (`Object.getPrototypeOf(C)`) in a static one. `None`
/// outside a class method of a named class.
pub(super) fn super_home_object(span: Span) -> Option<Expr> {
    let (class, is_static) = SUPER_CONTEXT.with(|stack| stack.borrow().last().copied().flatten())?;
    let class_ref = Expr::Ident(class);
    let subject = if is_static {
        class_ref
    } else {
        Expr::Field {
            object: Box::new(class_ref),
            field: crate::ast::synthetic_ident("prototype"),
            span,
        }
    };
    Some(Expr::MethodCall {
        receiver: Box::new(Expr::Ident(crate::ast::synthetic_ident("Object"))),
        method: crate::ast::synthetic_ident("getPrototypeOf"),
        args: vec![subject],
        span,
    })
}
