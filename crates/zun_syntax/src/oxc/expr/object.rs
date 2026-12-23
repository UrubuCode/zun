use super::*;

/// Whether the text of a method uses `super`: the word followed by a member
/// access or a call. A false positive (in a string or a comment) only costs
/// the wrapping of [`home_object_literal`].
fn mentions_super(text: &str) -> bool {
    text.match_indices("super").any(|(at, word)| {
        let before = text[..at].chars().next_back();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
            && text[at + word.len()..]
                .trim_start()
                .starts_with(['.', '[', '?', '('])
    })
}

/// `(() => { const cell: any = [undefined]; cell[0] = literal; return cell[0]; })()`:
/// an object literal whose methods reach it through `cell` for `super`, fresh
/// for each evaluation.
fn home_object_literal(cell: Name, literal: Expr, whole: Span) -> Result<Expr, String> {
    let slot = || Box::new(Expr::Number { value: 0.0, span: whole });
    let statements = vec![
        Stmt::Let {
            name: cell,
            ty: Some(crate::ast::TypeAnnotation {
                name: crate::ast::synthetic_ident("any"),
                is_array: false,
                array_depth: 0,
                nullable: false,
            }),
            init: Expr::ArrayLiteral {
                elements: vec![crate::ast::ArrayElement::Expr(Expr::Unary {
                    op: crate::ast::UnaryOp::Void,
                    operand: slot(),
                    span: whole,
                })],
                span: whole,
            },
            span: whole,
        },
        Stmt::Expr(Expr::IndexAssign {
            object: Box::new(Expr::Ident(cell)),
            index: slot(),
            value: Box::new(literal),
            span: whole,
        }),
        Stmt::Return {
            value: Some(Expr::Index {
                object: Box::new(Expr::Ident(cell)),
                index: slot(),
                span: whole,
            }),
            span: whole,
        },
    ];
    let iife = Expr::Function(FunctionExpr {
        written_name: None,
        params: Vec::new(),
        return_type: convert_type_annotation("", None)?,
        body: Block {
            statements,
            span: whole,
        },
        is_arrow: true,
        is_async: false,
        is_generator: false,
        this_class: None,
        span: whole,
    });
    Ok(Expr::ComputedCall {
        callee: Box::new(iife),
        args: Vec::new(),
        span: whole,
    })
}

pub(super) fn convert_object_literal(
    source: &str,
    object: &oxc_ast::ast::ObjectExpression<'_>,
) -> Result<Expr, String> {
    let span = |span: oxc_span::Span| Span::new(span.start, span.end);
    let home_cell = crate::ast::synthetic_ident(&format!("__ho{}", object.span.start));
    let mut needs_home = false;
    let mut properties = Vec::with_capacity(object.properties.len());
    for property in &object.properties {
        let property = match property {
            ObjectPropertyKind::ObjectProperty(property) => property,
            ObjectPropertyKind::SpreadProperty(spread) => {
                properties.push(crate::ast::ObjectMember::Spread {
                    expr: convert_expression(source, &spread.argument)?,
                    span: span(spread.span),
                });
                continue;
            }
        };
        // Method shorthand and accessors carry a function value; a plain
        // data property is `PropertyKind::Init` and not a method.
        let member_kind = if property.method {
            crate::ast::PropertyKind::Method
        } else {
            match property.kind {
                PropertyKind::Init => crate::ast::PropertyKind::Init,
                PropertyKind::Get => crate::ast::PropertyKind::Get,
                PropertyKind::Set => crate::ast::PropertyKind::Set,
            }
        };
        let key = if property.computed {
            let Some(key_expression) = property.key.as_expression() else {
                return Err("OXC adapter requires an expression computed key".into());
            };
            crate::ast::PropertyKey::Computed(Box::new(convert_expression(source, key_expression)?))
        } else {
            match &property.key {
                PropertyKey::StaticIdentifier(identifier) => crate::ast::PropertyKey::Ident(Name {
                    span: span(identifier.span),
                }),
                PropertyKey::StringLiteral(string) => {
                    let value = js_str_to_string(string.value);
                    crate::ast::PropertyKey::String {
                        value: value.to_owned(),
                        span: span(string.span),
                    }
                }
                PropertyKey::NumericLiteral(number) => crate::ast::PropertyKey::Number {
                    value: number.value,
                    span: span(number.span),
                },
                _ => {
                    return Err(
                        "OXC adapter supports identifier, string, and numeric property keys only"
                            .into(),
                    )
                }
            }
        };
        let value = match member_kind {
            crate::ast::PropertyKind::Init => {
                // NamedEvaluation of an anonymous class takes the key too. A
                // key holding `#` would be cut at it (see the class key).
                let anonymous_class = matches!(
                    property.value.without_parentheses(),
                    Expression::ClassExpression(class) if class.id.is_none()
                );
                if anonymous_class && !property.computed {
                    let name = match &property.key {
                        PropertyKey::StaticIdentifier(identifier) => {
                            Some(identifier.name.to_string())
                        }
                        PropertyKey::StringLiteral(string) => {
                            Some(js_str_to_string(string.value).to_owned())
                        }
                        _ => None,
                    };
                    let name = name.filter(|name| name != "__proto__" && !name.contains('#'));
                    CLASS_KEY_NAME.with(|cell| *cell.borrow_mut() = name);
                }
                let value = convert_expression(source, &property.value);
                CLASS_KEY_NAME.with(|cell| *cell.borrow_mut() = None);
                value?
            }
            // Method / getter / setter: the value is a function.
            _ => {
                let Expression::FunctionExpression(function) = &property.value else {
                    return Err(
                        "OXC adapter expected a function value for an object method or accessor"
                            .into(),
                    );
                };
                let uses_super = source
                    .get(function.span.start as usize..function.span.end as usize)
                    .is_some_and(mentions_super);
                if uses_super {
                    needs_home = true;
                    let home = super::super::runtime_class::RuntimeSuper::object_literal(home_cell);
                    super::super::runtime_class::with_member_home(home, || {
                        convert_oxc_function(source, function)
                    })?
                } else {
                    convert_oxc_function(source, function)?
                }
            }
        };
        // NamedEvaluation: a function value a property holds takes the key as
        // its `name` -- a method shorthand, an accessor, and an anonymous
        // function or arrow assigned to the property alike. Only an identifier
        // key: a string or numeric key's span includes its quotes or digits,
        // and the name travels as a source span.
        let mut value = value;
        if let (crate::ast::PropertyKey::Ident(name), crate::ast::Expr::Function(function)) =
            (&key, &mut value)
        {
            if function.written_name.is_none() {
                function.written_name = Some(*name);
            }
        }
        properties.push(crate::ast::ObjectMember::Property(
            crate::ast::ObjectProperty {
                key,
                value,
                kind: member_kind,
                shorthand: property.shorthand,
            },
        ));
    }
    let literal = Expr::ObjectLiteral {
        properties,
        span: span(object.span),
    };
    if needs_home {
        return home_object_literal(home_cell, literal, span(object.span));
    }
    Ok(literal)
}

pub(super) fn convert_array_literal(
    source: &str,
    array: &oxc_ast::ast::ArrayExpression<'_>,
) -> Result<Expr, String> {
    let span = |span: oxc_span::Span| Span::new(span.start, span.end);
    let mut elements = Vec::with_capacity(array.elements.len());
    for element in &array.elements {
        match element {
            ArrayExpressionElement::Elision(_) => {
                elements.push(crate::ast::ArrayElement::Hole);
            }
            ArrayExpressionElement::SpreadElement(spread) => {
                elements.push(crate::ast::ArrayElement::Spread(convert_expression(
                    source,
                    &spread.argument,
                )?));
            }
            other => {
                let Some(expression) = other.as_expression() else {
                    return Err("OXC adapter expected an array element expression".into());
                };
                elements.push(crate::ast::ArrayElement::Expr(convert_expression(
                    source, expression,
                )?));
            }
        }
    }
    Ok(Expr::ArrayLiteral {
        elements,
        span: span(array.span),
    })
}
