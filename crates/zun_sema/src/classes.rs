use super::{literal_field_ty, unset_fields, Checker, ClassInfo};
use crate::hir;
use crate::hir::Ty;
use std::collections::HashMap;
use zun_common::Span;
use zun_syntax::ast;

/// Built-ins whose subclasses are native-backed: `class X extends <Name>` derives
/// from the prelude's `__Builtin<Name>` carrier root, and an instance is the
/// native value itself carrying `X.prototype` (see `ClassInfo::native_base`).
use zun_natives::NATIVE_CARRIER_BASES as NATIVE_CARRIERS;

/// Built-ins the checker lowers by name, before it looks for a class. A program
/// class of one of these names is refused instead of being half the program's
/// and half the runtime's. `Array` is the exception: a program's `class Array`
/// replaces the prelude's, which is how Zun source adds methods to arrays.
const LOWERED_BY_NAME: &[&str] = &[
    "Array", "Atomics", "BigInt", "FinalizationRegistry", "JSON", "Map", "RegExp", "Set",
    "WeakMap", "WeakRef", "WeakSet", "crypto",
];

impl<'a> Checker<'a> {
    /// Whether `name` denotes a run-time value (a builtin global constructor or
    /// a binding declared in the source) rather than a misspelled class.
    fn is_runtime_value_name(&self, name: &str) -> bool {
        const GLOBALS: &[&str] = &[
            "Iterator", "BigInt", "Symbol", "Object", "Function", "Array", "String", "Number",
            "Boolean", "Error", "Proxy", "Reflect", "Date", "RegExp", "Map", "Set", "WeakMap",
            "WeakSet", "Promise",
        ];
        if GLOBALS.contains(&name) {
            return true;
        }
        ["const", "let", "var", "function"].iter().any(|keyword| {
            let needle = format!("{keyword} {name}");
            self.source.match_indices(&needle).any(|(at, _)| {
                self.source[at + needle.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '$'))
            })
        })
    }

    /// First pass over classes: register names (so annotations resolve) and
    /// remember each base's name for later resolution.
    pub(super) fn collect_classes(&mut self, program: &ast::Program) {
        // Names declared by more than one class: each scoped declaration gets
        // a unique key (`Name#<index>`), which `text` substitutes for the name
        // inside that declaration's scope. An unscoped duplicate is still an
        // error below.
        let mut declared: HashMap<String, u32> = HashMap::new();
        // Resolve every name BEFORE the loop below mutates `scoped_class_names`:
        // `text` consults that map, so handling the first `K` made the second
        // `K` resolve to `K#0` -- a key `declared` never had -- and indexing a
        // `HashMap` panicked. `function f() { class K {} function g() { class K {} } }`
        // aborted the compiler with "no entry found for key".
        let raw_names: Vec<String> = program
            .classes
            .iter()
            .map(|c| self.text(&c.name).to_string())
            .collect();
        for raw in &raw_names {
            *declared.entry(raw.clone()).or_insert(0) += 1;
        }
        let redeclared: std::collections::HashSet<String> = program
            .classes
            .iter()
            .zip(&raw_names)
            .filter(|(c, raw)| {
                c.scope.is_none()
                    && c.span.start < self.prelude_start
                    && !LOWERED_BY_NAME.contains(&raw.as_str())
            })
            .map(|(_, raw)| raw.clone())
            .collect();
        for (index, c) in program.classes.iter().enumerate() {
            let raw = raw_names[index].clone();
            if declared.get(&raw).copied().unwrap_or(0) > 1 {
                // A prelude class a program redeclares at its top level keeps
                // its name within the prelude's own text.
                let prelude = (c.span.start >= self.prelude_start && redeclared.contains(&raw))
                    .then(|| Span::new(self.prelude_start, self.source.len() as u32));
                if let Some(scope) = c.scope.or(prelude) {
                    self.scoped_class_names
                        .entry(raw.clone())
                        .or_default()
                        .push((scope, format!("{raw}#{index}")));
                }
            }
        }
        let own_source = &self.source[..self.source.len().min(self.prelude_start as usize)];
        let over_intrinsics = own_source.contains("from \"zun:core\"");
        for c in &program.classes {
            let name = self.text(&c.name).to_string();
            let index = self.classes.len() as u32;
            let built_in = LOWERED_BY_NAME.contains(&name.as_str());
            // The standard library's own modules declare these names over the
            // intrinsics they import.
            let of_prelude = c.span.start >= self.prelude_start || over_intrinsics;
            if built_in && name != "Array" && c.scope.is_none() && !of_prelude && self.prelude_start != u32::MAX {
                self.error(
                    c.name.span,
                    format!("a class named `{name}` is not supported: the name is the built-in's"),
                );
            }
            let duplicate = self.classes_by_name.insert(name, index).is_some();
            // The prelude's own class of a name refused above is not a second
            // mistake of the program.
            if duplicate && !(built_in && of_prelude) {
                self.error(c.name.span, "duplicate class");
            }
            let base_name = c.base.as_ref().map(|b| self.text(b).to_string());
            // An anonymous class expression is named by the variable before it; a
            // named one is in scope only within itself.
            let after_variable = c.name.span.start < c.span.start;
            let is_expression = after_variable || c.scope == Some(c.span);
            let bound_as_any = after_variable
                && self
                    .source
                    .get(c.name.span.end as usize..c.span.start as usize)
                    .and_then(|between| between.trim().strip_prefix(':')?.strip_suffix('='))
                    .is_some_and(|annotation| annotation.trim() == "any");
            self.classes.push(ClassInfo {
                span_start: c.span.start,
                span_end: c.span.end,
                is_expression,
                bound_as_any,
                local: c.local,
                base: None,
                base_name,
                dynamic_base: false,
                unconstructible_base: None,
                dynamic_base_name: None,
                null_heritage: c.null_heritage,
                native_base: None,
                own_fields: Vec::new(),
                own_initializers: Vec::new(),
            });
        }
        // Resolve base names to indices now that all classes are known.
        for (i, c) in program.classes.iter().enumerate() {
            if let Some(base_name) = self.classes[i].base_name.clone() {
                // `extends Promise` (and the other built-in value types) derive
                // from the prelude's `__Builtin<Name>` wrapper class, which owns
                // the native value and forwards the built-in's methods to it.
                let wrapper = format!("__Builtin{base_name}");
                let base_name = if !self.classes_by_name.contains_key(&base_name)
                    && self.classes_by_name.contains_key(&wrapper)
                {
                    self.classes[i].base_name = Some(wrapper.clone());
                    wrapper
                } else {
                    base_name
                };
                match self.classes_by_name.get(&base_name) {
                    Some(&b) if b != i as u32 => self.classes[i].base = Some(b),
                    Some(_) => {
                        if let Some(b) = &c.base {
                            self.error(b.span, "a class cannot extend itself");
                        }
                    }
                    None => {
                        // A base that is not a known class is a runtime value
                        // (a builtin constructor, a mixin result): the class
                        // is compiled base-less.
                        if self.is_runtime_value_name(&base_name) {
                            self.classes[i].dynamic_base = true;
                            self.classes[i].dynamic_base_name = Some(base_name.clone());
                            self.classes[i].unconstructible_base = match base_name.as_str() {
                                "BigInt" => Some("BigInt"),
                                "Symbol" => Some("Symbol"),
                                _ => None,
                            };
                            self.classes[i].base_name = None;
                        } else if let Some(b) = &c.base {
                            self.error(b.span, format!("unknown base class `{base_name}`"));
                        }
                    }
                }
            }
        }
        // §15.7.14: with `extends null` the constructor's [[Prototype]] is
        // %Function.prototype%, so the implicit `super(...)` of a class with no
        // constructor of its own throws a TypeError (§13.3.7.1 step 5).
        for (i, c) in program.classes.iter().enumerate() {
            if c.null_heritage {
                self.classes[i].unconstructible_base = Some("Super constructor null");
            }
        }
        // A class whose chain ends at a native carrier root (`__BuiltinArray`,
        // `__BuiltinArrayBuffer`, a typed array root) is native-backed.
        for (i, c) in program.classes.iter().enumerate() {
            let mut walk = self.classes[i].base;
            let mut hops = 0;
            while let Some(current) = walk {
                let ancestor = self.text(&program.classes[current as usize].name);
                if let Some(native) = ancestor
                    .strip_prefix("__Builtin")
                    .and_then(|name| NATIVE_CARRIERS.iter().copied().find(|carrier| *carrier == name))
                {
                    self.classes[i].native_base = Some(native);
                    break;
                }
                hops += 1;
                if hops > program.classes.len() {
                    break;
                }
                walk = self.classes[current as usize].base;
            }
            if self.classes[i].native_base.is_some()
                && (c.fields.iter().any(|field| field.is_private && !field.is_static)
                    || c.methods.iter().any(|method| {
                        !method.is_static && self.text(&method.name).starts_with('#')
                    }))
            {
                self.error(
                    c.name.span,
                    "private instance members are not supported in a class extending a native built-in",
                );
            }
        }
    }

    /// The native built-in a class is backed by, if it derives from a carrier root.
    pub(super) fn native_base_of(&self, class: u32) -> Option<&'static str> {
        self.classes.get(class as usize).and_then(|info| info.native_base)
    }

    /// Second pass: resolve each class's own field types, then build the HIR
    /// classes with the full (inherited-first) field layout.
    pub(super) fn check_classes(&mut self, program: &ast::Program) -> Vec<hir::Class> {
        for (index, c) in program.classes.iter().enumerate() {
            let mut own = Vec::new();
            for f in &c.fields {
                let fname = if f.is_private {
                    format!("#{}#{}", self.text(&c.name), self.text(&f.name))
                } else {
                    self.text(&f.name).to_string()
                };
                let mut ty = self.resolve_annotation(&f.ty);
                // `a?: number` must hold `undefined`; the `?` is the whole
                // declaration of that, so it is answered here rather than left
                // to `may_be_unset` to guess from the assignments.
                if f.is_optional {
                    ty = Self::widen_for_absent(ty);
                }
                // `x = 1` means `x: number = 1`, unless an earlier pass of the
                // fixpoint saw an assignment store another type into it, or one
                // of the refusals in `literal_field_ty` applies. Without this,
                // an unannotated field is `Ty::Any`, whose slot kind byte (14,
                // `FIELD_ANY`) is the one `zun_codegen`'s `field_jit_ok`
                // refuses, so every loop reading one stayed on Tier 0.
                if ty == Ty::Any && !self.widened_lets.contains(&f.name.span.start) {
                    if let Some(inferred) = literal_field_ty::literal_field_ty(self, program, index, f)
                    {
                        ty = inferred;
                        self.inferred_field_decls
                            .insert((index as u32, fname.clone()), f.name.span.start);
                    }
                }
                // (`int` and its kin are not JavaScript: they start at zero.)
                if !matches!(ty, Ty::Any | Ty::Int(_))
                    && !ty.is_error()
                    && (unset_fields::may_be_unset(self, program, index, f)
                        || unset_fields::may_be_deleted(self, index, f))
                {
                    ty = Ty::Any;
                }
                own.push((fname, ty, f.is_static, f.is_private));
            }
            self.classes[index].own_fields = own;
            self.classes[index].own_initializers = c
                .fields
                .iter()
                .map(|field| field.initializer.clone())
                .collect();
        }

        let mut out = Vec::with_capacity(program.classes.len());
        for (index, c) in program.classes.iter().enumerate() {
            let fields = self
                .full_fields(index as u32)
                .into_iter()
                .map(|(name, ty, is_static, is_private)| hir::ClassField {
                    name,
                    ty,
                    is_static,
                    is_private,
                })
                .collect();
            out.push(hir::Class {
                // Strip the uniqueness key (`Name#<n>`) down to the display name.
                name: {
                    let key = self.text(&c.name);
                    key.split('#').next().unwrap_or(key).to_string()
                },
                base: self.classes[index].base,
                decorators: c
                    .decorators
                    .iter()
                    .map(|d| self.lower_decorator(d))
                    .collect(),
                fields,
                methods: Vec::new(), // filled after signatures assign indices
            });
        }
        out
    }

    /// Lower an AST decorator to its inert HIR carry (source text only). The
    /// callee and argument spans are sliced from the original source so the
    /// HIR owns its strings and does not reference the AST.
    fn lower_decorator(&self, decorator: &ast::Decorator) -> hir::Decorator {
        let slice = |span: Span| self.source[span.start as usize..span.end as usize].to_string();
        hir::Decorator {
            callee: slice(decorator.callee.span()),
            args: decorator
                .args
                .as_ref()
                .map(|args| args.iter().map(|arg| slice(arg.span())).collect()),
        }
    }
}
