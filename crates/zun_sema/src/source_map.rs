//! The source text behind `Function.prototype.toString`.

use super::Checker;
use crate::hir;
use zun_common::Span;
use zun_syntax::ast;

impl Checker<'_> {
    /// Spans of the program's own functions, closures and classes. Functions
    /// and methods take the indices the checker gave them: the declared
    /// functions, then each class's methods, then their symbol methods.
    pub(super) fn source_map(&mut self, program: &ast::Program) -> hir::SourceMap {
        let end = self.prelude_start;
        if end == u32::MAX {
            return hir::SourceMap::default();
        }
        let own = |spans: &mut dyn Iterator<Item = Span>| -> Vec<(u32, Span)> {
            spans
                .enumerate()
                .filter(|(_, span)| span.end <= end && span.start < span.end)
                .map(|(index, span)| (index as u32, span))
                .collect()
        };
        let methods = program.classes.iter().flat_map(|class| &class.methods).map(|m| m.span);
        let symbol_methods = program
            .classes
            .iter()
            .flat_map(|class| &class.symbol_methods)
            .map(|method| method.function.span);
        hir::SourceMap {
            text: self.source[..end as usize].to_string(),
            functions: own(
                &mut program.functions.iter().map(|f| f.span).chain(methods).chain(symbol_methods),
            ),
            closures: own(&mut self.closure_spans.iter().copied()),
            classes: own(&mut program.classes.iter().map(|class| class.span)),
        }
    }

    /// The span of a function expression as written. The parser gives a method
    /// of an object literal the span of its parameters and body; its name, and
    /// the `async`, `*`, `get` or `set` before it, are found in the text.
    pub(super) fn written_function_span(&self, function: &ast::FunctionExpr) -> Span {
        let span = function.span;
        let text = self.source;
        if function.is_arrow || text.as_bytes().get(span.start as usize) != Some(&b'(') {
            return span;
        }
        let mut head = text[..span.start as usize].trim_end();
        let key_start = match head.as_bytes().last() {
            Some(b']') => matching_open_bracket(head),
            Some(&quote @ (b'\'' | b'"')) => head[..head.len() - 1].rfind(quote as char),
            _ => {
                let name = head.trim_end_matches(is_name_char);
                (name.len() < head.len()).then_some(name.len())
            }
        };
        let Some(mut start) = key_start else {
            return span;
        };
        head = text[..start].trim_end();
        if let Some(before) = head.strip_suffix('*') {
            start = before.len();
            head = before.trim_end();
        }
        for word in ["async", "get", "set"] {
            if let Some(before) = head.strip_suffix(word) {
                if !before.ends_with(|c| is_name_char(c) || c == '.') {
                    start = before.len();
                }
            }
        }
        Span::new(start as u32, span.end)
    }
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$' || c == '#'
}

/// The offset of the `[` the final `]` of `text` closes.
fn matching_open_bracket(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, byte) in text.bytes().enumerate().rev() {
        match byte {
            b']' => depth += 1,
            b'[' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}
