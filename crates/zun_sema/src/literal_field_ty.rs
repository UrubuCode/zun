//! The declared type of a class field written `x = 1` instead of
//! `x: number = 1`.
//!
//! A field's type is a *representation* commitment: `zun_ilgen::field_kind_byte`
//! turns it into the slot's kind byte, and that byte decides whether the slot is
//! eight raw bytes of `f64` or an entry in the heap's `any_fields` side table.
//! Only the former has a machine type, so `zun_codegen::eligible::field_jit_ok`
//! accepts `Num`/`Bool`/`Object`/`String` and refuses `Other` -- which is what
//! byte 14 (`FIELD_ANY`) decodes to. An unannotated field resolved to `Ty::Any`,
//! so every loop that read one stayed on Tier 0.
//!
//! The annotation was never part of a proof. `check_expr` types every number
//! literal `f64`, and [`crate::check`]'s unannotated `let` has had exactly this
//! treatment since before this module existed: `let x = 1` is an `f64` slot, and
//! `check_impl`'s fixpoint re-runs the whole check with the declaration widened
//! to `any` when some assignment turns out to store another type
//! (`retyped_lets`). This module is the same rule for a class field, and it
//! feeds the same fixpoint.
//!
//! # What the inference commits to, and what it refuses
//!
//! The commitment is the one the annotated spelling already makes: a value of
//! another type reaching the slot through a path sema cannot type is *coerced*
//! to the slot's kind, not stored. Measured on `decb80c8` with the annotated
//! spelling, and identical for `let`:
//!
//! ```text
//! class P { x: number = 1 }  (o as any).x = "text"  ->  o.x is NaN, node says "text"
//! let x = 1;                 x = (v as any)         ->  x  is NaN, node says "text"
//! ```
//!
//! So the inference does not open a new class of wrong answer; it puts class
//! fields on the footing module bindings and locals have always been on. What it
//! must not do is commit where the *annotated* spelling would behave
//! differently, or where the slot is shared with a declaration of another type.
//! Those are the refusals below, and each one leaves today's `FIELD_ANY` slot in
//! place:
//!
//! - **Not a number literal.** `x = "s"` could be `Ty::String` and `x = true`
//!   `Ty::Boolean`, and both are kinds `field_jit_ok` accepts. They are refused
//!   anyway: `zun_interp::value::encode_field` collapses every non-boolean to
//!   `false` for a `Bool` slot and every non-string to the interned handle `0`
//!   for a `String` slot, which is a worse answer than a numeric coercion, and
//!   no measurement asks for them. `x = -1` is `Unary { Neg, .. }`, not a
//!   literal, and is refused with them.
//! - **An annotation that is written.** `x: any = 1` is a request for the
//!   dynamic slot, and `resolve_annotation` cannot tell it from an absent
//!   annotation (both are `Ty::Any`), so emptiness is read off the span.
//! - **A `#private` field.** A private slot has no name to fall back to, so a
//!   method of the class running on a foreign receiver reads the raw bytes of
//!   whatever that receiver keeps in the slot. Measured with the **annotated**
//!   spelling, which this module never reconsiders, so the defect is older than
//!   it:
//!
//!   ```text
//!   class S { #v: number = 8; read(): number { return this.#v } }
//!   const e = new S().read; const xs: any[] = [{}];
//!   e.call(xs[0])   ->  1.060997897e-314      (a pointer read as an f64)
//!   e.call(xs[0])   ->  TypeError             with `#v: any`
//!   ```
//!
//!   Two separate defects are behind that: a receiver reaching `ldfld` without
//!   having been boxed, and `private_field_brand_ok` therefore not seeing a
//!   dynamic object. Both predate this module and both live inside the receiver
//!   gate; the dynamic slot was masking them, so the inference is refused for
//!   private fields rather than un-masking them. Recorded in
//!   `docs/refactor-findings.md`.
//! - **A class of the prelude.** The prelude is where the borrowed-receiver
//!   machinery lives (`Function.prototype.call`, `__thisString`), so a foreign
//!   `this` is ordinary there rather than a lie, and nothing measured asks for
//!   its fields.
//! - **A class whose methods can be borrowed.** `C.prototype` mentioned
//!   anywhere, or any instance-method name of the chain read without being
//!   called, means a method may run with a `this` that is not a `C`. Then
//!   `this.<field>` is the receiver's property of that name in JS, while a
//!   typed slot is eight bytes at a fixed offset. Measured again with the
//!   annotated spelling, and confirmed older than this module by the
//!   conformance baseline, where `fn-meta/call-apply-bind-semantics` passes on
//!   the unannotated one:
//!
//!   ```text
//!   class Counter { n: number = 0; bump(by: number): number { this.n += by; return this.n } }
//!   const bump: any = Function.prototype.call.bind(Counter.prototype.bump);
//!   bump({ n: 10 } as any, 5)   ->  NaN   (node and `n: any` both say 15)
//!   ```
//! - **A static field.** Static storage is the shared `Any` statics slot with
//!   a by-name fallback along the base chain (`static_field_of`,
//!   `retag_static_numeric`), a second representation question with no
//!   measurement behind it.
//! - **A class whose instances are not plain typed objects**: a dynamic base
//!   (`extends someValue`) or a native carrier base (`extends Array`), where
//!   `this` is the native value and fields are not slots at all.
//! - **A name another class in the same chain declares.** `full_fields_rc`
//!   gives a redeclared field the *inherited* slot, while each class keeps its
//!   own `FieldDef` and therefore its own kind byte. A base typed `f64` and a
//!   derived typed `any` would then read one slot two ways. Refusing on the
//!   name, in either direction (ancestor or descendant), is what keeps one slot
//!   to one kind.
//! - **A name the class or its chain declares as a method or accessor.** A
//!   `get x()` beside a field `x` is two members of one name, and the write path
//!   picks between slot and setter by name.
//! - **A program that generates code.** `eval("o.x = 'text'")` is a string at
//!   compile time, so no pass can see the write that the fixpoint below relies
//!   on seeing.
//!
//! # What the fixpoint handles instead of this module
//!
//! Every write sema can *see* is caught by [`Checker::widen_inferred_field`]
//! and its by-name siblings, which record the declaration and make
//! `check_impl` run the whole check again with it widened to `any`. That is
//! why this module only has to answer the questions a single pass over the
//! class table can answer. The writes that record a refusal are:
//!
//! - a write at a typed site of a value of another type, and of a literal
//!   `null` / `undefined` ([`Checker::write_contradicts_slot`]);
//! - a write at a typed site whose value is `any`
//!   (`constructor(v: any) { this.x = v }`, which needs no cast and is
//!   ordinary code);
//! - `alias.x = <not provably a number>` on an `any` / dynamic receiver, and
//!   the computed form `alias[k] = …`;
//! - `delete alias.x`, and `Reflect.deleteProperty(o, "x")`;
//! - `Object.assign` / `Object.defineProperty` / `Object.defineProperties` /
//!   `Reflect.set` / `Reflect.defineProperty` whose target is not a fresh
//!   object literal.
//!
//! A refusal by *name* refuses every inferred field of that name in the
//! program, and one whose key is not a literal refuses every inferred field:
//! sema has no receiver to narrow by, and over-refusing only costs the
//! optimisation. All of them read the **program's own** source span, never the
//! prelude's: the prelude cannot name a user class, and its own `delete`s and
//! `Object.assign`s would otherwise refuse every inferred field of every
//! program.
//!
//! # The residual holes, named rather than hidden
//!
//! - **A member reached by a computed key.** `(o as any)["read"]` followed by a
//!   call with a foreign receiver is a borrowing the `.name` scan cannot see.
//!   It needs an `as any`, a key that spells a method name, and a `.call` with
//!   a foreign `this`; the public slot it would reach falls back to the
//!   property of that name, so the answer is wrong rather than raw bytes --
//!   which is why the private refusal above is unconditional and this one is
//!   recorded instead.
//! - **A write sema cannot see at all**: another module, a native, a host
//!   callback. The representation is then still the slot's, and the dynamic
//!   boundary coerces (`f64`), collapses (`bool`), throws (`string`, `null`
//!   into any unboxed slot) or **aborts the engine** (an integer or reference
//!   slot given a string, through `encode_field`'s `as_int` / `as_object`).
//!   That is the same hole an annotated field has had all along, and it is
//!   `Ty::Any`'s one advantage; closing it is a representation decision for
//!   the runtime, not something this module can decide.

use super::Checker;
use crate::hir::Ty;
use zun_syntax::ast;

/// Where a reflective write's property names come from, for
/// [`Checker::widen_inferred_fields_for_reflective_write`].
pub(crate) enum ReflectiveNames<'a> {
    /// One key argument: `Object.defineProperty(o, "x", d)`,
    /// `Reflect.set(o, "x", v)`, `Reflect.deleteProperty(o, "x")`.
    Key(&'a ast::Expr),
    /// The source objects whose own keys are written: `Object.assign(o, src)`,
    /// `Object.defineProperties(o, descriptors)`.
    Sources(&'a [ast::Expr]),
}

/// The type a field declaration implies on its own, or `None` to leave it
/// `Ty::Any`. Called only for a field whose annotation resolved to `Ty::Any`,
/// so an annotation that names a type is never reconsidered.
///
/// `class_index` indexes `checker.classes`, whose `base` links are resolved by
/// the time `check_classes` runs; `program` supplies the member *names* of the
/// related classes, which `methods_by_class` does not hold yet at this point of
/// the check.
pub(crate) fn literal_field_ty(
    checker: &Checker<'_>,
    program: &ast::Program,
    class_index: usize,
    field: &ast::ClassField,
) -> Option<Ty> {
    if field.is_static || field.is_private {
        return None;
    }
    let info = checker.classes.get(class_index)?;
    if info.dynamic_base || info.native_base.is_some() {
        return None;
    }
    // The prelude's own classes keep the dynamic slot. The prelude is where
    // `Function.prototype.call`, `__thisString` and the other borrowed-receiver
    // machinery lives, so a foreign `this` is ordinary there rather than a
    // lie, and nothing measured asks for its fields.
    if info.span_start >= checker.prelude_start {
        return None;
    }
    // `eval("o.x = 'text'")` and `new Function` write a field this pass cannot
    // see, so the fixpoint's record of the writes is not a record at all. The
    // same gate refuses the unannotated module-binding storage in `check_once`;
    // this one reads the program's own source only, since the prelude cannot
    // name a user class and generates no code about one.
    let user_source = checker.user_source();
    if user_source.contains("eval(") || user_source.contains("Function(") {
        return None;
    }
    // An annotation that is written stays the user's: `x: any = 1` asks for the
    // dynamic slot and resolves to the same `Ty::Any` an absent one does.
    let annotation = &field.ty;
    if annotation.is_array
        || annotation.nullable
        || annotation.name.span.start != annotation.name.span.end
    {
        return None;
    }
    // A number literal, and nothing else (see the module docs).
    if !matches!(field.initializer.as_deref(), Some(ast::Expr::Number { .. })) {
        return None;
    }
    let name = checker.text(&field.name).to_string();
    let getter = format!("get_{name}");
    let setter = format!("set_{name}");
    let bases: Vec<Option<u32>> = checker.classes.iter().map(|info| info.base).collect();
    // Every class whose layout shares this slot: the class itself, its
    // ancestors, and its descendants.
    let related: Vec<usize> = (0..bases.len())
        .filter(|&other| {
            other == class_index
                || descends_from(&bases, class_index, other)
                || descends_from(&bases, other, class_index)
        })
        .collect();
    for &other in &related {
        let class = program.classes.get(other)?;
        // `C.prototype` is how a method of `C` is borrowed onto a receiver
        // that is not a `C`: `Function.prototype.call.bind(C.prototype.m)`,
        // `Object.create(C.prototype)`, `Object.setPrototypeOf(plain, …)`.
        // Then `this.<field>` in that method addresses a slot the receiver
        // does not have, and a typed slot answers from its raw bytes where the
        // dynamic one falls back to the property of that name.
        if checker.mentions_prototype_of(checker.text(&class.name)) {
            return None;
        }
        // The same borrowing without naming the prototype: a method read as a
        // *value* (`const read = o.read`, `xs.map(o.m)`) can be called with any
        // receiver. Only an immediate call keeps the receiver the one sema
        // typed, so a mention of an instance-method name that is not a call
        // refuses every inferred field of the chain.
        if class.methods.iter().any(|method| {
            !method.is_static && checker.member_is_read_as_a_value(checker.text(&method.name))
        }) {
            return None;
        }
        // A field of the same name in another class of the chain shares this
        // slot; a method or accessor of the same name is a second member of the
        // name. Either way the field must keep the dynamic slot.
        let redeclared = class.fields.iter().any(|sibling| {
            !sibling.is_static
                && sibling.name.span.start != field.name.span.start
                && sibling.is_private == field.is_private
                && checker.text(&sibling.name) == name
        });
        let shadowed = class.methods.iter().any(|method| {
            let method_name = checker.text(&method.name);
            method_name == name || method_name == getter || method_name == setter
        });
        if redeclared || shadowed {
            return None;
        }
    }
    Some(Ty::F64)
}

impl Checker<'_> {
    /// The program's own source, without the prelude appended after it. The
    /// prelude cannot name a user class or its members, so its text is not
    /// evidence about either, and reading it in would refuse a user class for
    /// a name collision -- the dependence `decb80c8` removed from the
    /// unannotated module bindings.
    fn user_source(&self) -> &str {
        let end = (self.prelude_start as usize).min(self.source.len());
        &self.source[..end]
    }

    /// Whether the program mentions `<class_name>.prototype`, the spelling
    /// every way of borrowing a method onto a foreign receiver goes through.
    /// The class's layout key (`Name#2` for a redeclared name) is cut back to
    /// the written name first, so all of a name's scoped declarations share one
    /// answer -- conservative in the refusing direction.
    pub(crate) fn mentions_prototype_of(&self, class_name: &str) -> bool {
        let written = class_name.split('#').next().unwrap_or(class_name);
        if written.is_empty() {
            return false;
        }
        let source = self.user_source();
        let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
        let mut from = 0;
        while let Some(found) = source[from..].find(written) {
            let start = from + found;
            let end = start + written.len();
            from = end;
            let bytes = source.as_bytes();
            if start > 0 && is_ident(bytes[start - 1]) {
                continue;
            }
            let mut after = end;
            while bytes.get(after).is_some_and(|b| *b == b' ' || *b == b'\t') {
                after += 1;
            }
            if source[after..].starts_with(".prototype") {
                return true;
            }
        }
        false
    }

    /// Whether `.name` occurs in the program somewhere other than as the callee
    /// of an immediate call, which is the only position that keeps the receiver
    /// the one sema typed.
    ///
    /// A source scan rather than an AST walk, the same technique (and the same
    /// `.name` cursor) as `assigned_member_names` in `check`: it over-reports,
    /// because `.name` on an unrelated receiver counts too, and over-reporting
    /// only refuses an inference. It does **not** see a member reached by a
    /// computed key (`o[k]`), which is recorded with the other residual holes
    /// in the module docs.
    pub(crate) fn member_is_read_as_a_value(&self, name: &str) -> bool {
        if self.member_value_reads.borrow().is_none() {
            let scanned = member_value_reads(self.user_source());
            *self.member_value_reads.borrow_mut() = Some(scanned);
        }
        self.member_value_reads
            .borrow()
            .as_ref()
            .is_some_and(|names| names.contains(name))
    }

    /// Record that a write stores a value of another type into field `name` of
    /// (an instance of) `class`, so the next pass of `check_impl`'s fixpoint
    /// leaves the declaration `Ty::Any` — today's behaviour for it.
    ///
    /// Called from the two instance-field write sites in `check::expr::assign`
    /// wherever they report "cannot assign ... to field of type ...", and for a
    /// nullish store, which `is_assignable` admits into a value slot but which
    /// an `f64` slot would turn into `0`.
    ///
    /// The declaration is the *declaring* class's, not the receiver's: a field
    /// reached through a subclass is the base's one slot. `literal_field_ty`
    /// refuses any name that more than one class of the chain declares, so the
    /// first class up the chain that declares it is the only one that can.
    pub(crate) fn widen_inferred_field(&mut self, class: u32, name: &str) {
        if self.inferred_field_decls.is_empty() {
            return;
        }
        let mut current = Some(class);
        while let Some(index) = current {
            if let Some(&at) = self.inferred_field_decls.get(&(index, name.to_string())) {
                self.retyped_lets.insert(at);
                return;
            }
            current = self.classes[index as usize].base;
        }
    }

    /// Refuse every inferred field called `name`, whatever class declares it.
    ///
    /// The by-name routes into a slot (`alias.x = v`, `delete alias.x`,
    /// `Object.defineProperty(o, "x", …)`) carry a property name and a value,
    /// and no receiver sema can narrow to a class: the alias is `any` exactly
    /// because its class was lost. Refusing every declaration of the name is
    /// the sound reading, and it costs only the optimisation.
    pub(crate) fn widen_inferred_fields_named(&mut self, name: &str) {
        if self.inferred_field_decls.is_empty() {
            return;
        }
        let refused: Vec<u32> = self
            .inferred_field_decls
            .iter()
            .filter(|((_, field), _)| field == name)
            .map(|(_, &at)| at)
            .collect();
        self.retyped_lets.extend(refused);
    }

    /// Refuse every inferred field in the program: a write by a key sema cannot
    /// read (`o[k] = v`, `Object.assign(o, src)`) could reach any of them.
    pub(crate) fn widen_every_inferred_field(&mut self) {
        let refused: Vec<u32> = self.inferred_field_decls.values().copied().collect();
        self.retyped_lets.extend(refused);
    }

    /// Refuse the inferred fields a reflective write could reach:
    /// `Object.assign`, `Object.defineProperty`, `Object.defineProperties`,
    /// `Reflect.set`, `Reflect.defineProperty`, `Reflect.deleteProperty`.
    ///
    /// `target` is the call's first argument and `names` the arguments that can
    /// name what it writes -- a key for `defineProperty` and `Reflect.set`, the
    /// sources for `assign` and `defineProperties`. Each is read as AST, before
    /// checking, because what matters is the *shape* written: a key sema can
    /// read refuses one name, and a key of any other shape refuses every
    /// inferred field.
    ///
    /// A target that is a fresh object literal inside the call itself
    /// (`Object.assign({}, o)`, the shape of the idiomatic copy and of the
    /// `prop Object.assign 4` benchmark row) cannot be an instance of a user
    /// class, so it refuses nothing.
    pub(crate) fn widen_inferred_fields_for_reflective_write(
        &mut self,
        target: &ast::Expr,
        names: ReflectiveNames<'_>,
        span: zun_common::Span,
    ) {
        if self.inferred_field_decls.is_empty() || !self.span_is_user_code(span) {
            return;
        }
        if matches!(Self::peel_casts(target), ast::Expr::ObjectLiteral { .. }) {
            return;
        }
        match names {
            ReflectiveNames::Key(key) => match Self::peel_casts(key) {
                ast::Expr::String { value, .. } => {
                    let name = value.clone();
                    self.widen_inferred_fields_named(&name);
                }
                _ => self.widen_every_inferred_field(),
            },
            ReflectiveNames::Sources(sources) => {
                for source in sources {
                    let ast::Expr::ObjectLiteral { properties, .. } = Self::peel_casts(source)
                    else {
                        self.widen_every_inferred_field();
                        return;
                    };
                    for member in properties {
                        let ast::ObjectMember::Property(property) = member else {
                            // A spread (`{ ...other }`) carries the other
                            // object's names, which this pass does not know.
                            self.widen_every_inferred_field();
                            return;
                        };
                        match &property.key {
                            ast::PropertyKey::Ident(name) => {
                                let name = self.text(name).to_string();
                                self.widen_inferred_fields_named(&name);
                            }
                            ast::PropertyKey::String { value, .. } => {
                                let name = value.clone();
                                self.widen_inferred_fields_named(&name);
                            }
                            ast::PropertyKey::Number { .. }
                            | ast::PropertyKey::Computed(_) => {
                                self.widen_every_inferred_field();
                                return;
                            }
                        }
                    }
                }
            }
        }
    }

    /// An expression without its `as T` / `<T>` wrappers: a cast changes what
    /// sema knows about a value, never which value it is.
    fn peel_casts(expr: &ast::Expr) -> &ast::Expr {
        let mut current = expr;
        loop {
            match current {
                ast::Expr::Cast { expr: inner, .. } => current = inner,
                other => return other,
            }
        }
    }

    /// Whether `span` is in the program's own source rather than in the prelude
    /// appended after it.
    ///
    /// Every by-name refusal is gated on this. The prelude cannot name a user
    /// class, so its own dynamic stores and `delete`s are not evidence about
    /// one; counting them would refuse every inferred field of every program,
    /// the same dependence on prelude text that `decb80c8` removed from the
    /// unannotated module bindings.
    pub(crate) fn span_is_user_code(&self, span: zun_common::Span) -> bool {
        span.start < self.prelude_start
    }

    /// Whether a checked value is of a type the slot of an inferred numeric
    /// field can hold without coercing it. `Ty::Any` is **not** one: that is
    /// the whole point of [`Checker::write_contradicts_slot`].
    pub(crate) fn value_is_provably_number(ty: Ty) -> bool {
        matches!(ty, Ty::Int(_) | Ty::Float(_))
    }

    /// Whether storing `value` into a slot of type `ty` contradicts the type an
    /// initializer implied, and so refuses the inference.
    ///
    /// Three cases, and the third is the one that distinguishes this predicate
    /// from `is_assignable`:
    ///
    /// - another type outright (`this.x = "s"`);
    /// - a `null` / `undefined` that an unboxed slot has no representation for
    ///   and would turn into `0` / `false` / the empty handle;
    /// - a value typed `Ty::Any`. `is_assignable` admits it, because a dynamic
    ///   value *is* assignable to a typed slot -- it is unboxed, or coerced at
    ///   run time. For an **annotated** field that is the user's own request
    ///   and nothing here changes it. For an inferred one it is a write whose
    ///   type nothing in the program states, and taking it as a number was
    ///   wrong in ordinary code: `constructor(v: any) { this.x = v }` with
    ///   `new P("text")` answered `NaN` where node answers `text`, with no
    ///   cast anywhere in the program.
    ///
    /// Only inferred fields are affected: every caller routes through
    /// [`Checker::widen_inferred_field`] or a by-name sibling, which look the
    /// declaration up in `inferred_field_decls` and do nothing for a field
    /// whose type the user wrote.
    pub(crate) fn write_contradicts_slot(&self, value: &crate::hir::Expr, ty: Ty) -> bool {
        if ty.is_error() || value.ty.is_error() {
            return false;
        }
        let unboxed_slot = matches!(ty, Ty::F64 | Ty::Boolean | Ty::String | Ty::Int(_));
        !self.is_assignable(value.ty, ty)
            || (unboxed_slot && (Self::is_nullish_value(value) || value.ty == Ty::Any))
    }

    /// Whether a checked value is a literal `null` / `undefined`, in the four
    /// shapes `check_assign` already recognises for an inferred `let`.
    pub(crate) fn is_nullish_value(value: &crate::hir::Expr) -> bool {
        use crate::hir::{ExprKind, UnaryOp};
        match &value.kind {
            ExprKind::Null => true,
            ExprKind::Unary { op: UnaryOp::Void, .. } => true,
            ExprKind::BoxAny { value } => matches!(
                value.kind,
                ExprKind::Null | ExprKind::Unary { op: UnaryOp::Void, .. }
            ),
            _ => false,
        }
    }
}

/// Every member name that `source` reads without calling it: the names after a
/// `.` that are not immediately followed by `(`. A `?.` chain counts as a read
/// of the name, and so does a write (`o.m = f`), both conservatively.
fn member_value_reads(source: &str) -> std::collections::HashSet<String> {
    let bytes = source.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut names = std::collections::HashSet::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'.' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && is_ident(bytes[end]) {
            end += 1;
        }
        if end == start || bytes[start].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut after = end;
        while after < bytes.len() && (bytes[after] == b' ' || bytes[after] == b'\t') {
            after += 1;
        }
        if bytes.get(after) != Some(&b'(') {
            names.insert(source[start..end].to_string());
        }
        i = end;
    }
    names
}

/// Whether class `sub` reaches `sup` through its resolved base links. A cycle
/// (which the class pass reports separately) answers `false` after at most one
/// pass over the table.
fn descends_from(bases: &[Option<u32>], sub: usize, sup: usize) -> bool {
    let mut walk = bases.get(sub).copied().flatten();
    for _ in 0..=bases.len() {
        match walk {
            Some(current) if current as usize == sup => return true,
            Some(current) => walk = bases[current as usize],
            None => return false,
        }
    }
    false
}
