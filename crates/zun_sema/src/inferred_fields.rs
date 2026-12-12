//! Fields a constructor creates by assignment, in a derived class.
//!
//! The adapter declares a field for every `this.name = ...` of a constructor.
//! When an ancestor already has a member of that name the assignment writes
//! that member (a field, a setter, a method being replaced), so the inferred
//! declaration must go: it would start the inherited slot over at `undefined`.

use std::collections::{HashMap, HashSet};
use zun_syntax::ast;

/// Whether a field was inferred from `this.name = ...` rather than declared:
/// its name is the one written in that assignment.
fn is_inferred(source: &str, field: &ast::ClassField) -> bool {
    matches!(
        field.initializer.as_deref(),
        Some(ast::Expr::Unary { op: ast::UnaryOp::Void, .. })
    ) && source
        .get(..field.name.span.start as usize)
        .is_some_and(|before| before.ends_with(['.', '\'', '"']))
}

/// `program` without the inferred fields its ancestors declare, or `None` when
/// there is nothing to drop.
pub(crate) fn drop_inherited(source: &str, program: &ast::Program) -> Option<ast::Program> {
    let text = |name: &ast::Name| source.get(name.span.start as usize..name.span.end as usize);
    // Several classes may share a name (scopes, the prelude); the closest
    // earlier declaration is the likeliest base, then any later one.
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, class) in program.classes.iter().enumerate() {
        if let Some(name) = text(&class.name) {
            by_name.entry(name).or_default().push(index);
        }
    }
    let base_of = |class: &ast::Class| -> Option<usize> {
        let candidates = by_name.get(text(class.base.as_ref()?)?)?;
        candidates
            .iter()
            .copied()
            .filter(|&c| program.classes[c].span.start < class.span.start)
            .max_by_key(|&c| program.classes[c].span.start)
            .or_else(|| candidates.first().copied())
    };
    let mut dropped: HashMap<usize, HashSet<u32>> = HashMap::new();
    for (index, class) in program.classes.iter().enumerate() {
        let inferred: Vec<&ast::ClassField> =
            class.fields.iter().filter(|field| is_inferred(source, field)).collect();
        if inferred.is_empty() {
            continue;
        }
        let mut inherited: HashSet<&str> = HashSet::new();
        let mut current = base_of(class);
        let mut seen = HashSet::from([index]);
        while let Some(ancestor) = current.filter(|&a| seen.insert(a)) {
            let ancestor = &program.classes[ancestor];
            inherited.extend(
                ancestor.fields.iter().filter(|f| !f.is_static).filter_map(|f| text(&f.name)),
            );
            inherited.extend(
                ancestor.methods.iter().filter(|m| !m.is_static).filter_map(|m| text(&m.name)),
            );
            current = base_of(ancestor);
        }
        for field in inferred {
            if text(&field.name).is_some_and(|name| inherited.contains(name)) {
                dropped.entry(index).or_default().insert(field.name.span.start);
            }
        }
    }
    if dropped.is_empty() {
        return None;
    }
    let mut out = program.clone();
    for (index, names) in dropped {
        out.classes[index]
            .fields
            .retain(|field| !names.contains(&field.name.span.start));
    }
    Some(out)
}
