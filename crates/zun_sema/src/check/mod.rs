//! Name resolution and type checking.
//!
//! Two passes over the AST: first collect every function's signature (so calls
//! can be forward references), then check each body with a lexical scope stack.
//! Errors poison the offending expression with [`Ty::Error`], which suppresses
//! follow-on mismatch diagnostics instead of cascading.

use crate::hir;
use crate::hir::{IntKind, Ty};
use std::collections::{HashMap, HashSet, VecDeque};
use zun_common::{Diagnostic, Span};
use zun_syntax::ast;

#[path = "../blocks.rs"]
mod blocks;
#[path = "../boxed_locals.rs"]
mod boxed_locals;
#[path = "../capture_analysis.rs"]
mod capture_analysis;
#[path = "../class_layout.rs"]
mod class_layout;
#[path = "../classes.rs"]
mod classes;
#[path = "../unset_fields.rs"]
mod unset_fields;
#[path = "../closures.rs"]
mod closures;
#[path = "../conditions.rs"]
mod conditions;
#[path = "../default_args.rs"]
mod default_args;
#[path = "../diagnostics.rs"]
mod diagnostics;
#[path = "../forward_captures.rs"]
mod forward_captures;
#[path = "../field_init_hoist.rs"]
mod field_init_hoist;
#[path = "../inferred_fields.rs"]
mod inferred_fields;
#[path = "../source_map.rs"]
mod source_map;
#[path = "../replaced_methods.rs"]
mod replaced_methods;
#[path = "../literal_field_ty.rs"]
mod literal_field_ty;
#[path = "../function_context.rs"]
mod function_context;
#[path = "../function_reflect.rs"]
mod function_reflect;
#[path = "../module_resolution.rs"]
mod module_resolution;
#[path = "../native_types.rs"]
mod native_types;
#[path = "../numeric_literals.rs"]
mod numeric_literals;
#[path = "../poison.rs"]
mod poison;
#[path = "../type_expect.rs"]
mod type_expect;

mod arities;
mod ast_scan;
mod binary;
mod builtins;
mod class_members;
mod construct;
mod decorators;
mod dynamic_arithmetic;
mod expr;
mod function;
mod helpers;
mod literals;
mod module_init;
mod operators;
mod pattern;
mod signatures;
mod specialize;
#[path = "../typed_element_locals.rs"]
mod typed_element_locals;
mod stmt;

use arities::*;
use ast_scan::*;
use builtins::typed_array::data_view_accessor;
use class_layout::PrivateUse;
use decorators::decorator_context_entry;

/// The line `zun_prelude::with_prelude` puts between the user's source and the
/// prelude (`START_MARK` there).
const PRELUDE_MARK: &str = "\n//# zun:prelude\n";
use numeric_literals::{
    coerce_numeric_literal, narrow_js_number, unify_numeric_literal, widen_js_number,
};
#[path = "../types.rs"]
mod types;

use native_types::native_ty;

/// Check `program`, producing HIR and appending diagnostics.
pub fn check(
    source: &str,
    program: &ast::Program,
    diagnostics: &mut Vec<Diagnostic>,
) -> hir::Program {
    check_impl(source, program, diagnostics, &[], false, true, false, false)
}

/// Whether partial specialization is enabled on the compile path. Off by
/// default; turned on by the `ZUN_PARTIAL_SPEC` environment variable (any
/// non-empty value other than `0`). Mirrors the `ZUN_FEEDBACK` gate style. This
/// is the phase-3 "behind a flag, off by default until the gates pass" control.
fn partial_specialization_enabled() -> bool {
    std::env::var_os("ZUN_PARTIAL_SPEC")
        .map(|value| !value.is_empty() && value != "0")
        .unwrap_or(false)
}

/// A source-level function signature imported from another module.
#[derive(Debug, Clone)]
pub struct ExternalFunction {
    /// Module identity containing the export.
    pub module: String,
    /// Exported function name.
    pub name: String,
    /// Parameter types in declaration order.
    pub params: Vec<Ty>,
    /// Return type.
    pub return_ty: Ty,
}

/// Check a program with source-module imports supplied by the linker.
pub fn check_with_externals(
    source: &str,
    program: &ast::Program,
    diagnostics: &mut Vec<Diagnostic>,
    external_functions: &[ExternalFunction],
) -> hir::Program {
    check_impl(
        source,
        program,
        diagnostics,
        external_functions,
        true,
        true,
        true,
        partial_specialization_enabled(),
    )
}

/// Like [`check`] but with Phase 3b monomorphic specialization enabled, for the
/// IL-producing compile path. The emitted HIR carries extra specialized
/// functions and routed call sites; the generic functions stay present and
/// unchanged. Used by the compiler; `check` itself stays specialization-free so
/// the pure analysis (`zun prove`) and the unit tests observe the original HIR.
pub fn check_specialized(
    source: &str,
    program: &ast::Program,
    diagnostics: &mut Vec<Diagnostic>,
) -> hir::Program {
    check_impl(
        source,
        program,
        diagnostics,
        &[],
        false,
        true,
        true,
        partial_specialization_enabled(),
    )
}

/// Like [`check_specialized`] but forces partial specialization on, regardless
/// of the `ZUN_PARTIAL_SPEC` environment flag. Used by the phase-3 gate suite
/// (negative soundness tests, `zun prove --partial`, before/after measurement)
/// so the flip is exercised deterministically without mutating process-global
/// environment state.
pub fn check_specialized_partial(
    source: &str,
    program: &ast::Program,
    diagnostics: &mut Vec<Diagnostic>,
) -> hir::Program {
    check_impl(source, program, diagnostics, &[], false, true, true, true)
}

/// Check a program with the `zun:core` native surface **gated**: when
/// `allow_core` is false, any `import ... from "zun:core"` is a diagnostic
/// error. The driver passes `false` for untrusted libraries (those that are not
/// internal engine code or declared modules), so the sensitive native surface
/// (I/O, stdin/stdout, env, process exit, args) is reachable only by trusted
/// code — the compile-time half of the `.env` core-capability flag.
pub fn check_with_externals_core_gated(
    source: &str,
    program: &ast::Program,
    diagnostics: &mut Vec<Diagnostic>,
    external_functions: &[ExternalFunction],
    allow_core: bool,
) -> hir::Program {
    check_impl(
        source,
        program,
        diagnostics,
        external_functions,
        true,
        allow_core,
        true,
        partial_specialization_enabled(),
    )
}

/// Check the program, again when an unannotated `let` turns out to be assigned
/// a value of another type (`let data = [..]; data = data.join()`). Its type
/// was only inferred from the initializer, so the repeat declares it `any`.
#[allow(clippy::too_many_arguments)]
fn check_impl(
    source: &str,
    program: &ast::Program,
    diagnostics: &mut Vec<Diagnostic>,
    external_functions: &[ExternalFunction],
    allow_external_modules: bool,
    allow_core: bool,
    specialize: bool,
    partial: bool,
) -> hir::Program {
    let mut widened: HashSet<u32> = HashSet::new();
    loop {
        let mut attempt = Vec::new();
        let (hir, retyped) = check_once(
            source,
            program,
            &mut attempt,
            external_functions,
            allow_external_modules,
            allow_core,
            specialize,
            partial,
            &widened,
        );
        let known = widened.len();
        widened.extend(retyped);
        if widened.len() == known {
            diagnostics.append(&mut attempt);
            return hir;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_once(
    source: &str,
    program: &ast::Program,
    diagnostics: &mut Vec<Diagnostic>,
    external_functions: &[ExternalFunction],
    allow_external_modules: bool,
    allow_core: bool,
    specialize: bool,
    partial: bool,
    widened_lets: &HashSet<u32>,
) -> (hir::Program, HashSet<u32>) {
    let pruned = inferred_fields::drop_inherited(source, program);
    let program = pruned.as_ref().unwrap_or(program);
    let hoisted = field_init_hoist::hoist(source, program);
    let program = hoisted.as_ref().unwrap_or(program);
    let mut external_by_name: HashMap<String, ExternalFunction> = HashMap::new();
    let mut external_by_module_name: HashMap<(String, String), ExternalFunction> = HashMap::new();
    let mut ambiguous_externals: HashMap<String, (String, String)> = HashMap::new();
    for function in external_functions {
        external_by_module_name.insert(
            (function.module.clone(), function.name.clone()),
            function.clone(),
        );
        // Two modules may register one name: `fs.close`, `net.close`. Only a use
        // that says neither the module nor an import of it cannot be resolved.
        if let Some(previous) = external_by_name.get(&function.name) {
            if previous.module != function.module {
                let modules = (previous.module.clone(), function.module.clone());
                ambiguous_externals.entry(function.name.clone()).or_insert(modules);
                continue;
            }
        }
        external_by_name.insert(function.name.clone(), function.clone());
    }
    let mut checker = Checker {
        codegen_sites: Vec::new(),
        closure_spans: Vec::new(),
        replaced_methods: HashSet::new(),
        replaced_statics: HashSet::new(),
        widened_lets: widened_lets.clone(),
        prelude_start: source.rfind(PRELUDE_MARK).map_or(u32::MAX, |at| at as u32),
        super_calls: 0,
        hidden_prelude_functions: HashMap::new(),
        user_functions: HashMap::new(),
        retyped_lets: HashSet::new(),
        inferred_field_decls: HashMap::new(),
        member_value_reads: std::cell::RefCell::new(None),
        global_stores: HashMap::new(),
        inferred_globals: HashMap::new(),
        assigned_names: assigned_names(
            &source[..source.rfind(PRELUDE_MARK).unwrap_or(source.len())],
        ),
        deleted_names: deleted_names(
            &source[..source.rfind(PRELUDE_MARK).unwrap_or(source.len())],
        ),
        sloppy_source: source.contains("function __zun_eval(")
            && !source.contains("'use strict'")
            && !source.contains("\"use strict\""),
        relinks_prototypes: {
            let own = &source[..source.rfind(PRELUDE_MARK).unwrap_or(source.len())];
            ["setPrototypeOf", "__proto__", "inherits("].iter().any(|word| own.contains(word))
        },
        mentions_bigint: dynamic_arithmetic::mentions_bigint(
            &source[..source.rfind(PRELUDE_MARK).unwrap_or(source.len())],
        ),
        source,
        diagnostics,
        signatures: Vec::new(),
        by_name: HashMap::new(),
        classes: Vec::new(),
        classes_by_name: HashMap::new(),
        scoped_class_names: HashMap::new(),
        full_fields_cache: std::cell::RefCell::new(HashMap::new()),
        full_initializers_cache: std::cell::RefCell::new(HashMap::new()),
        field_index_cache: std::cell::RefCell::new(HashMap::new()),
        methods_by_class: Vec::new(),
        static_twins: Vec::new(),
        assigned_member_names: assigned_member_names(source),
        imports: HashMap::new(),
        namespace_imports: HashMap::new(),
        core_namespaces: HashMap::new(),
        external_functions: external_by_name,
        external_namespace_functions: external_by_module_name,
        ambiguous_externals,
        named_externals: HashMap::new(),
        type_aliases: HashMap::new(),
        closures: Vec::new(),
        realm_globals: crate::realm::registry().into_iter().collect(),
        regex_matchers: Vec::new(),
        class_symbol_methods: Vec::new(),
        class_symbol_getters: Vec::new(),
        classes_with_has_instance: HashSet::new(),
        classes_with_iterator: HashSet::new(),
        closure_param_hint: None,
        closure_takes_this: false,
        closure_is_method: false,
        closure_accessor: None,
        symbol_call_guard: false,
        static_this: HashMap::new(),
        receiver_funcs: HashSet::new(),
        this_marked: HashSet::new(),
        cur_static_class: None,
        static_init_class: None,
        closure_self_name: None,
        routed_methods: HashMap::new(),
        hooked_classes: HashSet::new(),
        type_param_names: HashSet::new(),
        enums: HashMap::new(),
        module_globals: HashSet::new(),
        module_global_types: HashMap::new(),
        module_global_consts: HashMap::new(),
        module_global_fields: HashMap::new(),
        module_field_layout: Vec::new(),
        module_field_class: program.classes.len() as hir::ClassIndex,
        globals_read_in_functions: HashSet::new(),
        pending_static_classes: VecDeque::new(),
        arguments_functions: HashSet::new(),
        fn_mutated_globals: HashSet::new(),
        reassigned_fn_names: HashSet::new(),
        meta_mutated_fn_names: HashSet::new(),
        chain_roots: Vec::new(),
    };
    checker.collect_type_param_names(program);
    checker.resolve_imports(program, allow_external_modules, allow_core);
    // Classes first so field and signature annotations can name them, then
    // function and method signatures so calls can be forward references, then
    // bodies. Methods are checked as functions with an implicit `this` param.
    checker.collect_classes(program);
    checker.collect_type_aliases(program);
    checker.collect_enums(program);
    checker.collect_replaced_methods(program);
    checker.collect_replaced_statics(program);
    let mut classes = checker.check_classes(program);
    checker.collect_signatures(program);
    checker.collect_decorator_routing(program);
    // Top-level `let`/`const` bindings are module globals, visible inside every
    // function (JS module scope). Register their names before any function body
    // is checked so a forward reference resolves through `globalGet`.
    for statement in &program.top_level {
        match statement {
            ast::Stmt::Let { name, .. } => {
                checker
                    .module_globals
                    .insert(checker.text(name).to_string());
            }
            ast::Stmt::Destructure { pattern, .. } => {
                let mut names = Vec::new();
                forward_captures::pattern_names(pattern, &mut |name| {
                    names.push(checker.text(name).to_string());
                });
                checker.module_globals.extend(names);
            }
            _ => {}
        }
    }
    // The prelude is compiled with the program but cannot name its bindings: a
    // local of a prelude function that shares a user binding's name is neither
    // a reader nor a writer of it. Counting it made a top-level loop over a
    // variable called `sum` mirror every store, and run 680x slower than the
    // same loop over a name the prelude happens not to use.
    let prelude_start = checker.prelude_start;
    let mut user_globals: HashSet<String> = HashSet::new();
    for statement in &program.top_level {
        let mut add = |name: &ast::Name| {
            if name.span.start < prelude_start {
                user_globals.insert(checker.text(name).to_string());
            }
        };
        match statement {
            ast::Stmt::Let { name, .. } => add(name),
            ast::Stmt::Destructure { pattern, .. } => {
                forward_captures::pattern_names(pattern, &mut add);
            }
            _ => {}
        }
    }
    // A binding of the program hides the prelude function of its name.
    for name in &user_globals {
        if let Some(&func) = checker.by_name.get(name) {
            if program.functions[func as usize].span.start >= prelude_start {
                checker.hidden_prelude_functions.insert(name.clone(), func);
                checker.user_functions.insert(name.clone(), None);
            }
        }
    }
    // Slice 1 of the module-JIT epic (docs/design/module-jit-osr.md): a
    // top-level binding only needs its realm-store mirror if some function /
    // arrow / method body references it. Collect, soundly and conservatively
    // from source text, every identifier that can appear in such a body:
    //   (a) each declared function / method / symbol-method body span, and
    //   (b) each top-level statement that contains any function / arrow / object
    //       or class method node (detected structurally; a reassigned top-level
    //       function lowers to a top-level `let f = function …`, and object
    //       method shorthand `{ get() {} }` stores an `Expr::Function`).
    // Dynamic code generation (`eval` / `new Function`) can read any binding by
    // name at run time, so if the module uses it, keep every mirror. Missing a
    // reader would silently corrupt a program, so this must only ever
    // over-include.
    // Hidden computed-field key temps (`__ckN`) are only referenced from
    // synthetic spans, so the source-text scan below cannot see their readers.
    let computed_key_temps: Vec<String> = checker
        .module_globals
        .iter()
        .filter(|name| name.starts_with("__ck"))
        .cloned()
        .collect();
    // `eval("K = 2")` writes a binding no static walk can see, so it refuses
    // both unannotated mechanisms below as well as the mirror elision here.
    let dynamic_code = checker.source.contains("eval(") || checker.source.contains("Function(");
    if dynamic_code {
        checker.globals_read_in_functions = checker.module_globals.clone();
    } else {
        let mut spans: Vec<Span> = Vec::new();
        for f in &program.functions {
            spans.push(f.span);
        }
        for class in &program.classes {
            for m in &class.methods {
                spans.push(m.span);
            }
            for sm in &class.symbol_methods {
                spans.push(sm.function.span);
            }
        }
        for statement in &program.top_level {
            if stmt_has_function(statement) {
                if let Some(span) = stmt_full_span(statement) {
                    spans.push(span);
                }
            }
        }
        let mut read_by_prelude: HashSet<String> = HashSet::new();
        for span in spans {
            if let Some(text) = checker.source.get(span.start as usize..span.end as usize) {
                let words = if span.start >= prelude_start {
                    &mut read_by_prelude
                } else {
                    &mut checker.globals_read_in_functions
                };
                collect_identifier_words(text, words);
            }
        }
        read_by_prelude.retain(|name| !user_globals.contains(name));
        checker.globals_read_in_functions.extend(read_by_prelude);
    }
    checker.globals_read_in_functions.extend(computed_key_temps);
    {
        let mut assigned: HashSet<String> = HashSet::new();
        let mut assigned_by_prelude: HashSet<String> = HashSet::new();
        for function in &program.functions {
            let names = if function.span.start >= prelude_start {
                &mut assigned_by_prelude
            } else {
                &mut assigned
            };
            checker.collect_assigned_outer_names(function, names);
        }
        for class in &program.classes {
            for method in &class.methods {
                let names = if method.span.start >= prelude_start {
                    &mut assigned_by_prelude
                } else {
                    &mut assigned
                };
                checker.collect_assigned_outer_names(method, names);
            }
            // `static get [Symbol.species]()` writes module bindings too.
            for symbol_method in &class.symbol_methods {
                let function = &symbol_method.function;
                let names = if function.span.start >= prelude_start {
                    &mut assigned_by_prelude
                } else {
                    &mut assigned
                };
                checker.collect_assigned_outer_names(function, names);
            }
        }
        assigned_by_prelude.retain(|name| !user_globals.contains(name));
        assigned.extend(assigned_by_prelude);
        // Function-valued module bindings (`let f = function () {}`) that any
        // top-level code reassigns are shared through the realm store as well,
        // since closures at module scope cannot write the entry's locals.
        let mut top_assigned: HashSet<String> = HashSet::new();
        checker.collect_mutated_names(&program.top_level, &mut top_assigned);
        for statement in &program.top_level {
            if let ast::Stmt::Let {
                name,
                init: ast::Expr::Function(_),
                ..
            } = statement
            {
                let text = checker.text(name).to_string();
                if top_assigned.contains(&text) {
                    assigned.insert(text);
                }
            }
        }
        // So is a binding a closure writes from *above* its declaration
        // (`const o = { f() { n++ } }; let n = 0;`): the name is not in scope
        // there, so the closure stores through the realm. A closure below the
        // declaration captures the local and needs nothing.
        let mut written_above: HashSet<String> = HashSet::new();
        for statement in &program.top_level {
            if stmt_full_span(statement).is_some_and(|span| span.start >= prelude_start) {
                continue;
            }
            if let ast::Stmt::Let { name, .. } = statement {
                let text = checker.text(name);
                if written_above.contains(text) {
                    assigned.insert(text.to_string());
                }
            }
            if stmt_has_function(statement) {
                let mut markers = HashSet::new();
                checker.collect_mutated_names(std::slice::from_ref(statement), &mut markers);
                written_above.extend(markers.iter().filter_map(|marker| {
                    marker
                        .strip_prefix(capture_analysis::CLOSURE_WRITE)
                        .map(str::to_owned)
                }));
            }
        }
        // A top-level binding with a declared value type that nothing ever
        // assigns to keeps that type when a function body reads it. Read as
        // `any` it made the local holding it `any` too, and one `any` local
        // disqualifies the whole method from Tier 1 (`eligible.rs`: every local
        // must be a JIT value type) -- and the OSR loop entry takes every local
        // as a parameter, so it disqualified the hot loop region as well. A
        // `const N: number` read by a hot loop therefore ran that loop in the
        // interpreter, measured ~36x slower than the same loop over a
        // parameter. The declared type is the program's own statement about the
        // binding; keeping it is more faithful than erasing it.
        for statement in &program.top_level {
            if let ast::Stmt::Let {
                name,
                ty: Some(annotation),
                init,
                ..
            } = statement
            {
                let text = checker.text(name).to_string();
                if assigned.contains(&text) || top_assigned.contains(&text) {
                    continue;
                }
                let declared = checker.resolve_annotation(annotation);
                if matches!(declared, Ty::F64 | Ty::Boolean) {
                    checker.module_global_types.insert(text.clone(), declared);
                }
                // A binding nothing assigns to, initialised from a literal, IS
                // that literal: every read folds to it, which costs nothing at
                // all. The read is otherwise `globalGet`, a lookup by string
                // name the typed translator cannot lower, so a loop reading the
                // binding in its own body stayed interpreted even once the
                // binding carried a type.
                match init {
                    ast::Expr::Number { value, .. } if declared == Ty::F64 => {
                        checker.module_global_consts.insert(text, Literal::Num(*value));
                    }
                    ast::Expr::Bool { value, .. } if declared == Ty::Boolean => {
                        checker.module_global_consts.insert(text, Literal::Bool(*value));
                    }
                    _ => {}
                }
            }
        }
        // The two mechanisms above, without the annotation.
        //
        // The annotation was never part of either proof: `check_expr` types
        // every number literal `f64` and every boolean literal `boolean`, and
        // `check_let_stmt` gives an unannotated binding exactly its
        // initializer's type, so the literal states the type as plainly as
        // `: number` would.
        //
        // What the two need instead is the program's assignments to the
        // binding, and `assigned` / `top_assigned` are not a complete record of
        // those -- they visit statement lists, so a write inside a parameter
        // default or a class field initializer is invisible to them. That is
        // harmless for the conservative decision they exist for (keep a realm
        // mirror) and not harmless here, so the unannotated forms read
        // `all_assignment_markers`, which walks the program's declarations.
        // Collected once, lazily, since it is a third walk.
        //
        // Three conditions beyond the markers, each refusing a binding rather
        // than admitting one whose writes cannot be enumerated:
        //
        //   - the declaration is the program's own (not the prelude's) and is
        //     the only top-level declaration of its name. Two declarations
        //     share one module binding (`var K = 1; var [K] = xs;`), so
        //     neither initializer is what a read answers, and a destructuring
        //     rebinding stores whatever the pattern yields.
        //   - the program generates no code. `eval("K = 2")` and
        //     `new Function` write a binding by name at run time, which no
        //     static walk can see; the same gate already keeps every realm
        //     mirror above.
        //   - `widened_lets` does not hold the declaration. That set is the
        //     previous pass's finding that some function stores another type
        //     into the binding, which makes this pass declare it `any`; an
        //     `f64` static would be a second, contradicting answer.
        let mut top_level_declarations: HashMap<String, usize> = HashMap::new();
        for statement in &program.top_level {
            let mut count = |name: &ast::Name| {
                *top_level_declarations
                    .entry(checker.text(name).to_string())
                    .or_insert(0) += 1;
            };
            match statement {
                ast::Stmt::Let { name, .. } => count(name),
                ast::Stmt::Destructure { pattern, .. } => {
                    forward_captures::pattern_names(pattern, &mut count);
                }
                _ => {}
            }
        }
        let literal_bindings: Vec<(String, Literal)> = if dynamic_code {
            Vec::new()
        } else {
            program
                .top_level
                .iter()
                .filter_map(|statement| {
                    let ast::Stmt::Let {
                        name,
                        ty: None,
                        init,
                        ..
                    } = statement
                    else {
                        return None;
                    };
                    if name.span.start >= prelude_start
                        || checker.widened_lets.contains(&name.span.start)
                    {
                        return None;
                    }
                    let value = match init {
                        ast::Expr::Number { value, .. } => Literal::Num(*value),
                        ast::Expr::Bool { value, .. } => Literal::Bool(*value),
                        _ => return None,
                    };
                    let text = checker.text(name).to_string();
                    (checker.module_globals.contains(&text)
                        && top_level_declarations.get(&text) == Some(&1))
                        .then_some((text, value))
                })
                .collect()
        };
        let literal_markers = (!literal_bindings.is_empty())
            .then(|| all_assignment_markers(&checker, program, &user_globals))
            .unwrap_or_default();
        // A binding nothing assigns to IS its literal, so every read folds to
        // it. A second declaration of the name is already refused above (two
        // `var`s share one binding, so neither initializer is the answer); the
        // `REDECLARED` marker refuses a name some body declares twice as well,
        // since the markers then do not say which binding an assignment
        // reached.
        for (text, value) in &literal_bindings {
            if literal_markers.contains(text)
                || literal_markers.contains(&format!("{}{text}", capture_analysis::REDECLARED))
                || checker.module_global_consts.contains_key(text)
            {
                continue;
            }
            checker
                .module_global_consts
                .insert(text.clone(), *value);
        }
        // A top-level binding with a declared value type that does not fold to
        // a literal gets a static field of a synthetic module type -- the CLR's
        // `<Module>`. Its read is `ldsfld` at a fixed slot and its write
        // `stsfld`, both of which the typed translator lowers; the realm store
        // it replaces was reached through `globalGet`/`globalSet`, a call keyed
        // by a string that the translator does not lower at all, so any loop
        // that touched the binding stayed in the interpreter. An unwritten
        // static reads as `undefined` exactly as an unset realm entry did, so
        // the move does not change what a read before the declaration answers.
        for statement in &program.top_level {
            let ast::Stmt::Let {
                name,
                ty: Some(annotation),
                ..
            } = statement
            else {
                continue;
            };
            let text = checker.text(name).to_string();
            if !checker.module_globals.contains(&text)
                || checker.module_global_consts.contains_key(&text)
                || checker.module_global_fields.contains_key(&text)
            {
                continue;
            }
            let declared = checker.resolve_annotation(annotation);
            if !matches!(declared, Ty::F64 | Ty::Boolean) {
                continue;
            }
            let slot = checker.module_field_layout.len() as u16;
            checker.module_field_layout.push(hir::ClassField {
                name: text.clone(),
                ty: declared,
                is_static: true,
                is_private: false,
            });
            checker.module_global_fields.insert(text, slot);
        }
        // The same static field without the annotation, for a binding the
        // program does assign to. The initializer states the type (a number
        // literal is `f64`), and the assignments have to be proved: every one
        // of them, anywhere in the program, must store a number, or a read
        // would take a non-number out of an `f64` slot. `numeric_source`
        // already decides that question for typed-array element locals, and
        // records its answer as the markers collected here, so this reuses that
        // judgement instead of forming a second one. The induction closes
        // because the initializer is a number and `numeric_source` admits the
        // binding's own name as a numeric operand.
        //
        // Boolean bindings get no unannotated field: `numeric_source` proves
        // numbers, so any assignment at all refuses them, and a boolean binding
        // nothing assigns to has already folded above.
        for (text, value) in &literal_bindings {
            if !matches!(value, Literal::Num(_))
                || checker.module_global_consts.contains_key(text)
                || checker.module_global_fields.contains_key(text)
                || !every_assignment_is_numeric(text, &literal_markers)
            {
                continue;
            }
            let slot = checker.module_field_layout.len() as u16;
            checker.module_field_layout.push(hir::ClassField {
                name: text.clone(),
                ty: Ty::F64,
                is_static: true,
                is_private: false,
            });
            checker.module_global_fields.insert(text.clone(), slot);
        }
        checker.fn_mutated_globals = assigned
            .into_iter()
            .filter(|name| checker.module_globals.contains(name))
            .collect();
        // The walk below is only paid for by a program that spells one of the
        // mutating operations.
        let user_source = checker
            .source
            .get(..prelude_start as usize)
            .unwrap_or(checker.source);
        if ["defineProp", "deleteProperty", "Reflect.set", "delete"]
            .iter()
            .any(|word| user_source.contains(word))
        {
            checker.meta_mutated_fn_names = all_assignment_markers(&checker, program, &user_globals)
                .iter()
                .filter_map(|marker| marker.strip_prefix(capture_analysis::META_MUTATED))
                .map(str::to_owned)
                .collect();
        }
    }

    let mut functions: Vec<hir::Function> = Vec::new();
    // Top-level functions occupy the first func indices (see collect_signatures).
    for (i, f) in program.functions.iter().enumerate() {
        functions.push(checker.check_function(i, f, None));
    }
    // Methods follow, in (class, method) order; record each class's method
    // func indices for the HIR (their MethodDef RIDs are contiguous in order).
    let mut next = program.functions.len();
    for (class_idx, class) in program.classes.iter().enumerate() {
        for m in &class.methods {
            classes[class_idx].methods.push(next as u32);
            functions.push(checker.check_function(
                next,
                m,
                (!m.is_static).then_some(class_idx as u32),
            ));
            next += 1;
        }
    }
    // Computed-symbol-key methods, in the same (class, method) order used by
    // `collect_signatures`, lowered as static functions (no implicit `this`).
    for (class_idx, class) in program.classes.iter().enumerate() {
        for sm in &class.symbol_methods {
            functions.push(checker.check_function(
                next,
                &sm.function,
                (!sm.function.is_static).then_some(class_idx as u32),
            ));
            next += 1;
        }
    }

    // Executable top-level statements (a JS/TS module body) lower into a
    // synthetic entry that becomes the program's `main`. A program that instead
    // defines a `function main()` (classic Zun style, no top-level statements)
    // keeps that as the entry. The synthetic entry is appended last so every
    // existing function/method/class-method index is unchanged.
    let top_level_main = if program.top_level.is_empty() {
        None
    } else {
        checker.enter_scope_of(0);
        let function = checker.check_top_level(&program.top_level);
        let index = functions.len() as u32;
        functions.push(function);
        Some(index)
    };
    let main = top_level_main.or_else(|| checker.by_name.get("main").copied());
    // Generate the module initializer only for an executable module (one with
    // an entry). It is appended last so every existing function, method, and
    // class-method index is unchanged.
    let module_init = main.and_then(|_| {
        checker.build_module_initializer(program).map(|function| {
            let index = functions.len() as u32;
            functions.push(function);
            index
        })
    });
    // The module's own top-level functions occupy the leading function indices,
    // in source order (see `collect_signatures`). Only those are candidates.
    let top_level_count = program.functions.len();
    // The synthetic module type goes last, so every declared class keeps the
    // index its checked code already refers to. It is emitted only when a
    // binding actually lives in it, and holds nothing but static fields.
    if !checker.module_field_layout.is_empty() {
        debug_assert_eq!(classes.len(), checker.module_field_class as usize);
        classes.push(hir::Class {
            name: "<Module>".to_string(),
            base: None,
            decorators: Vec::new(),
            // Cloned, not taken: `emit_specializations` below re-checks a
            // candidate's body, and `Checker::module_field` reads this layout
            // to type the `ldsfld`/`stsfld` of a field-backed binding. Taking
            // it left `module_global_fields` naming slots of an empty layout,
            // so the first specialized function that touched such a binding
            // panicked with an index out of bounds -- reachable since the
            // annotated form of the static (`let count: number = 0` read by a
            // function with an `any` parameter), not introduced by the
            // unannotated one.
            fields: checker.module_field_layout.clone(),
            methods: Vec::new(),
        });
    }
    let mut hir_program = hir::Program {
        functions,
        classes,
        main,
        module_init,
        closures: std::mem::take(&mut checker.closures),
        regex_matchers: std::mem::take(&mut checker.regex_matchers),
        codegen_sites: std::mem::take(&mut checker.codegen_sites),
        source_map: checker.source_map(program),
    };
    // A local bound to a typed-array element read is an `f64` slot unless a use
    // observes it (`undefined` vs `NaN`); this runs before specialization so the
    // synthesized copies see the final slot types.
    typed_element_locals::promote_typed_element_locals(&mut hir_program);
    // An object literal no use can observe as an object becomes one local per
    // property; see `scalar_literals`. Before specialization, like the pass
    // above, so the synthesized copies see the final slot types.
    crate::scalar_literals::scalarize_object_literals(&mut hir_program);
    // Phase 3b: synthesize static monomorphic specializations for the certified
    // candidates and route the agreeing intra-module call sites to them. This is
    // purely additive — the generic functions stay unchanged and present as the
    // always-safe fallback — and touches neither the `.zm` format nor the
    // verifier. The report is computed over the final HIR (specialization reuses
    // the exact same analysis that drives `zun prove`).
    if specialize {
        let report = crate::prove::prove_program_with(&hir_program, top_level_count, partial);
        checker.emit_specializations(program, &mut hir_program, &report, top_level_count);
    }
    // A virtual call on a local that provably holds one exact class names that
    // class's override directly; see `devirtualize`. Before the inliner, as in
    // RyuJIT, because the direct call is what the inliner can take.
    crate::devirtualize::devirtualize_exact_calls(&mut hir_program);
    // Tiny free-function calls are inlined before counters are promoted, so a
    // counter read inside an inlined body is wrapped like any other read.
    crate::inline::inline_tiny_calls(&mut hir_program);
    // An object literal an inlined callee returned is now a local allocation of
    // the caller; see `scalar_literals::scalarize_inlined_literals`.
    crate::scalar_literals::scalarize_inlined_literals(&mut hir_program);
    // A call through a closure variable that provably holds one closure names
    // that closure; see `concrete_closure`. Before `numeric_fold`, which then
    // sees the boxed scalar result.
    crate::concrete_closure::concretize_closure_calls(&mut hir_program);
    // `any` arithmetic over operands typed `number` is plain `f64` arithmetic;
    // see `numeric_fold`.
    crate::numeric_fold::fold_numeric_any(&mut hir_program);
    // Integral loop counters count in an i64 slot; see `loop_counters`.
    crate::loop_counters::promote_loop_counters(&mut hir_program);
    let retyped = std::mem::take(&mut checker.retyped_lets);
    (hir_program, retyped)
}

/// A collected function signature.
struct Signature {
    name: String,
    params: Vec<Ty>,
    return_ty: Ty,
    optional_count: usize,
    /// Trailing parameters with an actual default value.
    ///
    /// Distinct from `optional_count`, which also treats a trailing `any`
    /// parameter as omittable for arity purposes. `Function.prototype.length`
    /// counts parameters before the first default, and an `any` parameter
    /// still counts -- using `optional_count` for it answered
    /// `queueMicrotask.length === 0` where node says 1.
    default_count: usize,
    rest_param: Option<usize>,
    is_generator: bool,
    is_static: bool,
}

/// Scope name of the typed construction shell inside the constructor of a
/// native-backed class (a class extending `Array`, `ArrayBuffer` or a typed
/// array). The shell is the fixed-layout object `new` allocates; `this` in that
/// constructor is a separate dynamic local that `super(...)` rebinds to the
/// native value. The leading space keeps the name out of reach of user code.
const NATIVE_SHELL_LOCAL: &str = " native#shell";

/// A collected class: its base and its own (not inherited) fields.
struct ClassInfo {
    /// Byte offset where the class declaration starts.
    span_start: u32,
    /// Byte offset just past the end of the class declaration.
    span_end: u32,
    /// Written as an expression (`const C = class { ... }`).
    is_expression: bool,
    /// Such a class whose variable is annotated `any` (`const C: any = class ...`).
    bound_as_any: bool,
    /// Declared in a nested block or function body: its static initializers run
    /// at the declaration-site marker rather than in the module body.
    local: bool,
    base: Option<u32>,
    base_name: Option<String>,
    /// The `extends` value is a runtime value rather than a known class, so the
    /// class is compiled base-less and `super(...)` is a no-op.
    dynamic_base: bool,
    /// The source name of a base that is only a value at run time
    /// (`class C extends Symbol {}`). Kept because `base_name` is cleared when
    /// the class is compiled base-less, and the statics of that value are
    /// still inherited.
    dynamic_base_name: Option<String>,
    /// The `extends` value is `BigInt` or `Symbol`: a function that may be
    /// named in an `extends` clause but throws a TypeError when constructed,
    /// so `new` on such a class (through the implicit `super(...)`) throws too.
    unconstructible_base: Option<&'static str>,
    /// `class C extends null {}`: the prototype object gets a null
    /// [[Prototype]], so instances inherit nothing at all.
    null_heritage: bool,
    /// The native built-in this class derives from (`Array`, `ArrayBuffer`, a
    /// typed array, `RegExp`: `zun_natives::NATIVE_CARRIER_BASES`), when its
    /// chain ends at a `__Builtin<Name>` carrier root.
    /// An instance of such a class is the *native value itself* with the class
    /// prototype installed, so `this` is dynamic (`any`) in its methods. `None`
    /// for ordinary classes and for the carrier root.
    native_base: Option<&'static str>,
    own_fields: Vec<(String, Ty, bool, bool)>,
    own_initializers: Vec<Option<Box<ast::Expr>>>,
}

struct Checker<'a> {
    /// Where the prelude starts in `source` (`u32::MAX` without one).
    prelude_start: u32,
    /// How many `super(...)` constructor calls have been checked so far.
    super_calls: u32,
    /// Whether the program names BigInt anywhere (see `dynamic_arithmetic`).
    mentions_bigint: bool,
    /// Whether the program may change a prototype link at run time, so that an
    /// instance has members its class does not declare.
    relinks_prototypes: bool,
    /// Whether this is a body compiled from a string (`new Function`) that does
    /// not say `"use strict"`.
    sloppy_source: bool,
    /// The names the program's own text assigns to (`performance = undefined`).
    /// Read from the text, so a name may be here for a `let` or a parameter.
    assigned_names: HashSet<String>,
    /// The names of the properties the program's own text deletes
    /// (`delete o.name`): a declared field of one may be without a value.
    deleted_names: HashSet<String>,
    /// Prelude functions the program redeclares, as a function or a variable.
    /// Inside the prelude the name is still its own function.
    hidden_prelude_functions: HashMap<String, u32>,
    /// What each of those names is to the program: its function, or `None` for
    /// a variable (found through `module_globals`).
    user_functions: HashMap<String, Option<u32>>,
    /// Declarations (by name position) whose inferred type an earlier pass saw
    /// contradicted: they are `any` (see `check_impl`). Holds unannotated `let`
    /// declarations and, since `literal_field_ty`, unannotated class fields —
    /// one set, because a name position is unique in the source and the two
    /// mechanisms are the same one.
    widened_lets: HashSet<u32>,
    /// The ones this pass saw contradicted.
    retyped_lets: HashSet<u32>,
    /// Where each field that `literal_field_ty` typed from its initializer is
    /// declared, keyed by (declaring class, field name as laid out). The write
    /// sites in `check::expr::assign` look a contradicted write up here to find
    /// the declaration `retyped_lets` has to name.
    inferred_field_decls: HashMap<(u32, String), u32>,
    /// Member names the program reads without calling them, scanned once from
    /// the program's own source (`member_value_reads`).
    member_value_reads: std::cell::RefCell<Option<HashSet<String>>>,
    /// The types functions and closures store into each module binding.
    global_stores: HashMap<String, Vec<Ty>>,
    /// Module bindings typed from their initializer alone: where each is
    /// declared, and as what.
    inferred_globals: HashMap<String, (u32, Ty)>,
    codegen_sites: Vec<(u32, u32)>,
    /// Methods the program replaces by assignment (see `replaced_methods`).
    replaced_methods: HashSet<String>,
    /// Names of static methods the program assigns over; see
    /// `collect_replaced_statics`.
    replaced_statics: HashSet<String>,
    /// Source span of each entry of `closures`.
    closure_spans: Vec<Span>,
    source: &'a str,
    diagnostics: &'a mut Vec<Diagnostic>,
    signatures: Vec<Signature>,
    by_name: HashMap<String, u32>,
    classes: Vec<ClassInfo>,
    classes_by_name: HashMap<String, u32>,
    /// Class names declared more than once, each with the scope and unique key
    /// of every scoped declaration (see `ast::Class::scope`). `Checker::text`
    /// rewrites a name occurrence inside such a scope to that key.
    scoped_class_names: HashMap<String, Vec<(Span, String)>>,
    /// Memoized full field layout per class (inherited-first slot order), built
    /// lazily once the class table is final. Avoids re-walking the base chain on
    /// every `full_fields`/`field_of` call (previously O(classes * depth)).
    full_fields_cache:
        std::cell::RefCell<HashMap<u32, std::rc::Rc<Vec<(String, Ty, bool, bool)>>>>,
    /// Memoized full initializer list per class, paired with `full_fields_cache`.
    full_initializers_cache:
        std::cell::RefCell<HashMap<u32, std::rc::Rc<Vec<Option<Box<ast::Expr>>>>>>,
    /// Per class: field name -> (first slot, type), for O(1) `field_of`.
    field_index_cache:
        std::cell::RefCell<HashMap<u32, std::rc::Rc<HashMap<String, (u16, Ty)>>>>,
    /// Per class index: method name -> global func index.
    methods_by_class: Vec<HashMap<String, u32>>,
    /// A static method that shares its name with an instance method of the
    /// same class (`static json()` beside `json()`): the instance one stays in
    /// `methods_by_class`, the static one lives here. JS keeps the two on
    /// different objects (the constructor and the prototype), so they do not
    /// collide.
    static_twins: Vec<HashMap<String, u32>>,
    /// Every name the program assigns as a member (`x.name = ...`). See
    /// [`assigned_member_names`].
    assigned_member_names: std::collections::HashSet<String>,
    /// Imported intrinsic name -> (dispatch id, its native signature).
    imports: HashMap<String, (u32, &'static zun_natives::NativeFn)>,
    /// Namespace binding -> native module identity for static member calls.
    namespace_imports: HashMap<String, String>,
    /// `import { <ns> } from "zun:core"` binding -> `zun:core` namespace. Member
    /// calls on the binding resolve to the native `call.builtin` for that
    /// namespace (PLAN.md §3.4).
    core_namespaces: HashMap<String, &'static str>,
    /// Imported source-module function signatures by local name.
    external_functions: HashMap<String, ExternalFunction>,
    /// Export signatures indexed by module and name for namespace imports.
    external_namespace_functions: HashMap<(String, String), ExternalFunction>,
    /// Extension functions two modules register, with two of the modules.
    ambiguous_externals: HashMap<String, (String, String)>,
    /// `import { name as local } from "module"` of an extension: the local name
    /// to the module and the name in it.
    named_externals: HashMap<String, (String, String)>,
    /// Imported default type bindings over the frozen runtime floor.
    type_aliases: HashMap<String, Ty>,
    closures: Vec<hir::ClosureFunction>,
    /// Declarative realm globals (PLAN §3.1): base-type name -> binding. Seeded
    /// from `builtin/realm.zun`; consulted before the hardcoded base-type
    /// matches in annotation/`new`/bare-identifier resolution.
    realm_globals: HashMap<String, crate::realm::RealmBinding>,
    /// Static regexes (the `[GeneratedRegex]` analog) discovered at call sites
    /// (`/pat/.test(s)`, `new RegExp(const).test(s)`). Each is synthesized to a
    /// ZIL matcher by `zun_ilgen`; a [`hir::ExprKind::RegexMatch`] `matcher`
    /// indexes this vector.
    regex_matchers: Vec<hir::CompiledRegex>,
    /// Class computed-symbol-key methods discovered in `collect_signatures`:
    /// `(class index, well-known symbol id, global func index)`. The module
    /// initializer attaches each to the per-type symbol-method side table.
    class_symbol_methods: Vec<(u32, u64, u32)>,
    /// Non-static class computed-symbol-key *getters* (`get [Symbol.toStringTag]()`),
    /// same shape as `class_symbol_methods`. They are accessor properties of the
    /// class prototype, not methods, so the initializer installs them through
    /// `classSetSymbolGetter`.
    class_symbol_getters: Vec<(u32, u64, u32)>,
    /// Class indices that define a `[Symbol.hasInstance]` method. Such classes
    /// force the runtime `instanceof` path (the method decides membership).
    classes_with_has_instance: HashSet<u32>,
    classes_with_iterator: HashSet<u32>,
    /// Contextual typing hint for the NEXT closure literal checked (TS-style):
    /// when a closure argument sits in a known function-typed parameter
    /// position, its expected parameter types are parked here so an
    /// *unannotated* closure parameter adopts the hinted type instead of the
    /// `F64` default. Consumed (taken) once at the top of `check_closure_expr`,
    /// so it never leaks to a nested or sibling closure. `None` keeps the
    /// `F64` default — numeric callbacks (`arr.map(x => x + 1)`) are unchanged.
    closure_param_hint: Option<Vec<Ty>>,
    /// Set for the NEXT closure literal: an object-literal method that uses
    /// `this`. Such a closure takes the receiver as a hidden first parameter
    /// (named `this`) and is marked by an `@this` name suffix, which the
    /// interpreter reads to pass the receiver on a dynamic member call.
    closure_takes_this: bool,
    /// Set for the NEXT closure literal: an object-literal method shorthand
    /// (`{ m() {} }`). A method owns no `prototype` and is not constructible,
    /// so its closure name carries an `@method` marker.
    closure_is_method: bool,
    /// Set for the NEXT closure literal: an object-literal accessor, holding
    /// the `get` / `set` prefix its function name takes.
    closure_accessor: Option<&'static str>,
    /// Set while lowering the string-key arm of a `recv[key](...)` call whose
    /// key may be a Symbol, so the arm is not split again.
    symbol_call_guard: bool,
    /// Static methods whose body uses `this`/`super`: func index -> declaring
    /// class. They take the receiving class value as a hidden first parameter.
    static_this: HashMap<u32, u32>,
    /// Top-level functions declared with an explicit leading `this`
    /// parameter: their signature carries it as a hidden first parameter.
    receiver_funcs: HashSet<u32>,
    /// Every function whose emitted name carries the `@this` marker, by
    /// signature index: an explicit leading `this: T`, a static method that
    /// takes the class value, a symbol-keyed instance method. This is the
    /// structural source of `hir::Function::declares_this`; the name marker is
    /// written from the same decisions, so the two cannot disagree.
    this_marked: HashSet<u32>,
    /// Declaring class of the static method currently being checked (for `super`).
    cur_static_class: Option<u32>,
    static_init_class: Option<u32>,
    /// Name a closure being bound by `let name = <closure>` may call itself by.
    closure_self_name: Option<String>,
    /// Instance methods whose runtime decorator returns a function (method
    /// replacement): calls dispatch through the `class_named_methods` side
    /// table instead of the static vtable slot. Value: the declaring class.
    routed_methods: HashMap<u32, u32>,
    /// Classes (and subclasses of classes) with runtime-decorated instance
    /// members: `new` runs the instance-initializer and field-transform hooks.
    hooked_classes: HashSet<u32>,
    /// `enum` declarations: enum name -> (member name -> constant value). A
    /// `Enum.Member` field access folds to the member's number/string literal;
    /// the enum name resolves as a type through `type_aliases`.
    enums: HashMap<String, HashMap<String, types::EnumConst>>,
    /// Names of top-level `let`/`const` bindings (module globals). They are
    /// stored on the realm global singleton (`globalSet`/`globalGet`) so a
    /// function body can read them, matching JS module scope. All are dynamic
    /// (`any`).
    module_globals: HashSet<String>,
    /// The declared type of each top-level binding that nothing ever assigns
    /// to, for the value types a read can be unboxed to. A read then carries
    /// that type instead of `any`, which is what keeps a method that reads a
    /// module global JIT-eligible (see the population site in `check`).
    module_global_types: HashMap<String, Ty>,
    /// Top-level bindings nothing assigns to whose initializer is a literal:
    /// every read folds to the value.
    module_global_consts: HashMap<String, Literal>,
    /// Top-level bindings with a declared value type that live in a static
    /// field of a synthetic module type instead of the realm store, keyed by
    /// name and mapping to that field's slot. The CLR's `<Module>`: a read is a
    /// `ldsfld` at a fixed slot, which the typed translator lowers, where
    /// `globalGet` was a call keyed by a string the translator cannot lower at
    /// all -- so a loop reading or writing such a binding stayed interpreted.
    module_global_fields: HashMap<String, u16>,
    /// The field layout of that synthetic module type, in slot order. Empty
    /// when no binding qualifies, in which case no such type is emitted.
    module_field_layout: Vec<hir::ClassField>,
    /// The class index the synthetic module type occupies: one past the last
    /// declared class, so every declared class keeps its index.
    module_field_class: hir::ClassIndex,
    /// Module globals that some function/method/arrow body references by name
    /// (so a top-level write must be mirrored to the realm store for that
    /// reader to observe it). A sound over-approximation; names outside this set
    /// are pure `<main>` locals whose per-write realm mirror is dead, which also
    /// keeps the top-level entry closer to JIT-eligible. Over-inclusion only ever
    /// keeps an unnecessary mirror — it never drops a needed one. See
    /// `docs/design/module-jit-osr.md` (slice 1).
    globals_read_in_functions: HashSet<String>,
    /// Classes whose non-literal static initializers run in the module body at
    /// their declaration position (ascending by source offset), so they can see
    /// the module bindings declared above them.
    pending_static_classes: VecDeque<u32>,
    /// Functions whose body materializes an `arguments` object: their callers
    /// report the real argument count (see `setCallArgc`).
    arguments_functions: HashSet<u32>,
    /// Module globals assigned inside a function or method body (a superset:
    /// the name may also be a local there). `<main>` reads such a global
    /// through the realm store so it observes those writes, and mirrors its
    /// own assignments back.
    fn_mutated_globals: HashSet<String>,
    /// Names of function-valued bindings that are reassigned (dynamic callee).
    reassigned_fn_names: HashSet<String>,
    /// Identifiers whose function `name` / `length` the program may redefine or
    /// delete, both being configurable: their reads are not folded.
    ///
    /// Flow-insensitive and keyed by spelling. A mutation through an alias (an
    /// `any` parameter or binding) that is then read through the typed name is
    /// not seen, and that read still folds.
    meta_mutated_fn_names: HashSet<String>,
    /// Temps bound by enclosing `OptionalChain` guards (innermost last).
    chain_roots: Vec<ast::Name>,
    /// Every generic type-parameter name declared anywhere in the program
    /// (`function f<T>`, `class C<U>`, `method m<K>`). Zun erases generics, so a
    /// type parameter has no distinct type: `resolve_annotation` treats a name
    /// in this set as `Ty::Any`, but only as the final fallback — after every
    /// real type (class, builtin, alias) has had its chance — so it never masks
    /// a concrete type, it only rescues an otherwise-unknown generic name.
    type_param_names: HashSet<String>,
}

/// One lexical scope: name -> local slot.
type Scope = HashMap<String, hir::LocalSlot>;

/// Per-function checking state.
struct FunctionCx {
    locals: Vec<Ty>,
    scopes: Vec<Scope>,
    return_ty: Ty,
    is_generator: bool,
    loop_depth: usize,
    loop_labels: Vec<String>,
    switch_depth: usize,
    block_labels: Vec<String>,
    mutated: HashSet<hir::LocalSlot>,
    mutated_names: HashSet<String>,
    /// Parameter names still in their temporal dead zone while a default
    /// expression is being checked (later parameters and the parameter itself).
    tdz_names: HashSet<String>,
    /// Cells created at the head of a block for a binding declared further down
    /// that an earlier closure reads (see `forward_captures.rs`).
    forward_slots: HashSet<hir::LocalSlot>,
    /// Locals typed from their initializer alone, with the position of the
    /// declared name.
    inferred_lets: HashMap<hir::LocalSlot, u32>,
    /// The `forward_slots` whose declaration has not been checked yet.
    forward_pending: HashSet<hir::LocalSlot>,
    /// Captured names backed by a forward cell in an enclosing frame: a read
    /// tests for the uninitialized mark.
    forward_captures: HashSet<String>,
    /// Captured names whose variable is a top-level binding, not a local of an
    /// enclosing function that happens to share the name of one.
    module_captures: HashSet<String>,
    /// Lexical names each open block declares *later*: `(index of the block's
    /// scope in `scopes`, names its `let`/`const` statements declare)`. A name
    /// read while it is still here and not yet in that scope is in its
    /// temporal dead zone.
    pending_lexical: Vec<(usize, HashSet<String>)>,
    /// Number of leading local slots that are parameters of a top-level function
    /// (0 when unknown): an unboxed parameter is never captured by cell.
    param_slot_count: usize,
    boxed: HashSet<hir::LocalSlot>,
    captures: HashMap<String, hir::Capture>,
    this_class: Option<u32>,
    /// True while checking a class `constructor` body (where `super(...)` is legal).
    is_constructor: bool,
    /// In a derived constructor, the [`Checker::super_calls`] count at its
    /// start: while it is unchanged, `this` is in its dead zone (§10.2.2).
    this_dead_zone: Option<u32>,
    /// True while checking the synthetic top-level `<main>` body, where a
    /// `let`/`const` declaration binds a module global (stored via `globalSet`)
    /// rather than a frame local.
    is_module_scope: bool,
    /// Number of enclosing `try` statements that have a `finally` clause.
    finally_depth: usize,
    /// Locals declared `: number[]` and never reassigned: an index read of one
    /// is a `number` when it is consumed numerically (see `typed_array_read`).
    number_arrays: HashSet<hir::LocalSlot>,
    /// `for (const x of a)` bindings over a `number_arrays` local, never assigned:
    /// a read of one is typed like an element read of that array (see
    /// `type_number_array_reads`).
    number_elements: HashSet<hir::LocalSlot>,
    /// Locals initialised from a typed-array element read and never reassigned:
    /// a read of one is typed like the element read itself, so a numeric
    /// consumer narrows it (see `narrow_typed_element`) and a post-pass makes the
    /// slot an `f64` when no use observes it (see `typed_element_locals`).
    typed_elements: HashSet<hir::LocalSlot>,
}

#[derive(Default)]
struct CaptureUse {
    slots: Vec<hir::LocalSlot>,
    slot_set: HashSet<hir::LocalSlot>,
    mutated: HashSet<hir::LocalSlot>,
    inherited: Vec<hir::Capture>,
    inherited_names: HashSet<String>,
    /// Collect only names read inside a nested function, and treat every name
    /// that function declares as its own.
    nested_only: bool,
    depth: usize,
}

impl Checker<'_> {
    /// Recognize a *static* regex used as a method-call receiver: a regex
    /// literal `/pat/flags` (CASE 1) or `new RegExp(pattern, flags?)` whose
    /// arguments const-fold to string literals (CASE 2). Returns the pattern and
    /// flag text when the pattern is statically known, else `None` (a dynamic
    /// `new RegExp(variable)` or any other receiver). The `const r = /pat/;`
    /// binding (CASE 3) is intentionally not handled here (deferred).
    fn static_regex(&self, receiver: &ast::Expr) -> Option<(String, String)> {
        match receiver {
            ast::Expr::RegexLiteral { pattern, flags, .. } => {
                Some((pattern.clone(), flags.clone()))
            }
            ast::Expr::New { class, args, .. }
                if self.text(class) == "RegExp" && (args.len() == 1 || args.len() == 2) =>
            {
                let pattern = match &args[0] {
                    ast::Expr::String { value, .. } => value.clone(),
                    _ => return None,
                };
                let flags = match args.get(1) {
                    None => String::new(),
                    Some(ast::Expr::String { value, .. }) => value.clone(),
                    Some(_) => return None,
                };
                Some((pattern, flags))
            }
            _ => None,
        }
    }

    /// Build an expression that materializes the opaque class descriptor for a
    /// realm binding's `token` (PLAN §3.1). Lowers to the `realmDescriptor`
    /// intrinsic over the token, boxed as an `Any`.
    fn realm_descriptor_expr(&self, token: u32, span: Span) -> hir::Expr {
        let (id, _) = zun_natives::resolve("collections", "realmDescriptor")
            .expect("realmDescriptor intrinsic must exist");
        hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![hir::Expr {
                    kind: hir::ExprKind::Number(token as f64),
                    ty: Ty::F64,
                    span,
                }],
            },
            ty: Ty::Any,
            span,
        }
    }

    fn rewrite_boxed_lets(&self, statements: &mut [hir::Stmt], boxed: &HashSet<hir::LocalSlot>) {
        boxed_locals::rewrite_boxed_lets(statements, boxed);
    }

    fn collect_mutated_names(&self, statements: &[ast::Stmt], names: &mut HashSet<String>) {
        capture_analysis::collect_mutated_names(self, statements, names);
    }
}

#[cfg(test)]
mod tests;

/// Every assignment marker the program's expressions can produce, collected
/// from every declaration that holds one, with the prelude's own declarations
/// kept apart.
///
/// The `assigned` / `top_assigned` sets built in [`check_impl`] are deliberate
/// over-approximations feeding a conservative decision (keep a realm mirror),
/// so a site they miss only costs speed. [`every_assignment_is_numeric`] is the
/// opposite: a write it does not see would store a non-number into an `f64`
/// static field, and a later read would take it back out as a number. So it
/// needs *every* site, which is why this walks the program's declarations
/// rather than reusing those two sets.
///
/// # What the walk covers
///
/// `capture_analysis::collect_mutated_names` / `collect_mutated_expr` match
/// [`ast::Stmt`] and [`ast::Expr`] exhaustively (no wildcard arm, so a new node
/// breaks the build) and recurse into nested function expressions, including
/// their parameter defaults, into template interpolations, and into the
/// defaults and computed keys of every binding pattern. The declarations that
/// hold such expressions and are not themselves expressions are listed below:
/// top-level statements, functions and their parameter defaults and
/// decorators, class methods, computed-key method keys, field initializers and
/// field decorators. That is all of [`ast::Program`] that can hold one: its
/// other three lists are `imports` (names only), `type_aliases` (types only)
/// and `enums`, whose member initializers are [`ast::EnumValue`] literals. A
/// `static {}` block arrives as a field initializer holding an arrow, and a
/// nested function or class declaration is hoisted into `functions` /
/// `classes`, each with its own span.
///
/// # What it cannot cover, and what is refused instead
///
/// - **Generated code.** `eval("K = 2")` is a string at compile time. The
///   caller refuses every unannotated binding when the source mentions `eval(`
///   or `Function(`, so this walk is never the proof for such a program.
/// - **A binding declared more than once at module scope.** The markers are
///   keyed by name, so they do not say which declaration an assignment reached.
///   The caller refuses a name that more than one top-level statement declares,
///   a destructuring rebinding (`var [K] = xs`) included.
/// - **A write through an alias.** `globalThis.K = "text"` and
///   `Reflect.set(globalThis, "K", …)` are not assignments to the name. They do
///   not reach a field-backed binding either -- it writes no realm entry at all
///   (`zun_vm/tests/module_binding_storage.rs`) -- so they cannot put a
///   non-number in the slot; what they change is which value `globalThis.K`
///   answers, which the realm store already answered separately.
///
/// The prelude is compiled with the program and cannot name its bindings, so a
/// prelude local or parameter that shares a user binding's name is neither a
/// reader nor a writer of it. Its markers are collected separately and those
/// naming a user global are dropped, the same partition `prelude_start` draws
/// for `globals_read_in_functions` above. (A prelude *module* binding of that
/// name would be a genuine collision; it is refused by the caller's
/// one-declaration rule, which counts the prelude's top-level statements too.)
fn all_assignment_markers(
    checker: &Checker<'_>,
    program: &ast::Program,
    user_globals: &HashSet<String>,
) -> HashSet<String> {
    use capture_analysis::collect_mutated_expr;
    let prelude_start = checker.prelude_start;
    let mut markers: HashSet<String> = HashSet::new();
    let mut by_prelude: HashSet<String> = HashSet::new();
    for statement in &program.top_level {
        let of_prelude = stmt_full_span(statement).is_some_and(|span| span.start >= prelude_start);
        let into = if of_prelude {
            &mut by_prelude
        } else {
            &mut markers
        };
        checker.collect_mutated_names(std::slice::from_ref(statement), into);
    }
    // Each function carries its own span, so a class only decides where its
    // fields and decorators go.
    let mut functions: Vec<&ast::Function> = program.functions.iter().collect();
    for class in &program.classes {
        let into = if class.span.start >= prelude_start {
            &mut by_prelude
        } else {
            &mut markers
        };
        functions.extend(class.methods.iter());
        for symbol_method in &class.symbol_methods {
            functions.push(&symbol_method.function);
            collect_mutated_expr(checker, &symbol_method.key, into);
        }
        for field in &class.fields {
            if let Some(initializer) = &field.initializer {
                collect_mutated_expr(checker, initializer, into);
            }
            for decorator in &field.decorators {
                collect_decorator_markers(checker, decorator, into);
            }
        }
        for decorator in &class.decorators {
            collect_decorator_markers(checker, decorator, into);
        }
    }
    for function in functions {
        let into = if function.span.start >= prelude_start {
            &mut by_prelude
        } else {
            &mut markers
        };
        checker.collect_mutated_names(&function.body.statements, into);
        for param in &function.params {
            if let Some(default) = &param.default_value {
                collect_mutated_expr(checker, default, into);
            }
        }
        for decorator in &function.decorators {
            collect_decorator_markers(checker, decorator, into);
        }
    }
    // The prelude cannot name a user binding, so its metadata mutations are
    // never one of the program's.
    by_prelude.retain(|marker| {
        !user_globals.contains(marker_name(marker))
            && !marker.starts_with(capture_analysis::META_MUTATED)
    });
    markers.extend(by_prelude);
    markers
}

/// The binding name a `capture_analysis` marker is about: the marker without
/// its control-character prefix, cut before the next one (`ASSIGNED_FROM_READ`
/// appends a second field). A plain name has neither and is returned whole.
fn marker_name(marker: &str) -> &str {
    let body = marker.strip_prefix(char::is_control).unwrap_or(marker);
    match body.find(char::is_control) {
        Some(end) => &body[..end],
        None => body,
    }
}

/// A decorator's callee and arguments, for [`all_assignment_markers`].
fn collect_decorator_markers(
    checker: &Checker<'_>,
    decorator: &ast::Decorator,
    markers: &mut HashSet<String>,
) {
    capture_analysis::collect_mutated_expr(checker, &decorator.callee, markers);
    for argument in decorator.args.iter().flatten() {
        capture_analysis::collect_mutated_expr(checker, argument, markers);
    }
}

/// Whether every assignment to the module binding `name` provably stores a
/// number, given that its initializer is a number literal.
///
/// Reads the markers [`capture_analysis::note_assignment`] already records for
/// [`Checker::reassigned_numeric_only`]: an assignment whose value is not
/// syntactically a numeric source leaves `UNSAFE_ASSIGNMENT`, and one that
/// reads an array element leaves `ASSIGNED_FROM_READ`, which is a number only
/// if that array is a numeric typed-array view -- knowable for a local at its
/// declaration, not for a module binding written from an arbitrary function, so
/// it is refused here rather than assumed. A name declared twice at module
/// scope (`REDECLARED`) is refused too: the markers do not say which binding an
/// assignment reached.
fn every_assignment_is_numeric(name: &str, markers: &HashSet<String>) -> bool {
    use capture_analysis::{ASSIGNED_FROM_READ, REDECLARED, UNSAFE_ASSIGNMENT};
    if markers.contains(&format!("{UNSAFE_ASSIGNMENT}{name}"))
        || markers.contains(&format!("{REDECLARED}{name}"))
    {
        return false;
    }
    let prefix = format!("{ASSIGNED_FROM_READ}{name}{ASSIGNED_FROM_READ}");
    !markers.iter().any(|marker| marker.starts_with(&prefix))
}

/// The full source span of a top-level statement (start..end), for the mirror
/// elision scan. Mirrors [`Checker::stmt_start`]'s variant coverage.
fn stmt_full_span(statement: &ast::Stmt) -> Option<Span> {
    use ast::Stmt::*;
    match statement {
        Let { span, .. }
        | Destructure { span, .. }
        | If { span, .. }
        | While { span, .. }
        | DoWhile { span, .. }
        | For { span, .. }
        | ForOf { span, .. }
        | ForIn { span, .. }
        | Switch { span, .. }
        | Labeled { span, .. }
        | Break { span, .. }
        | Continue { span, .. }
        | Return { span, .. }
        | Throw { span, .. }
        | Try { span, .. } => Some(*span),
        Expr(expr) => Some(expr.span()),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

/// Whether a top-level statement contains any function / arrow / object- or
/// class-method node anywhere (all are `Expr::Function`). Exhaustive matches
/// (no wildcard arm) make the compiler enforce that no AST shape is missed,
/// which is what keeps the mirror-elision sound.
fn stmt_has_function(statement: &ast::Stmt) -> bool {
    use ast::Stmt::*;
    let block = |b: &ast::Block| b.statements.iter().any(stmt_has_function);
    match statement {
        Let { init, .. } | Destructure { init, .. } => expr_has_function(init),
        Expr(expr) => expr_has_function(expr),
        If {
            cond,
            then_block,
            else_block,
            ..
        } => {
            expr_has_function(cond)
                || block(then_block)
                || else_block.as_ref().is_some_and(block)
        }
        While { cond, body, .. } | DoWhile { body, cond, .. } => {
            expr_has_function(cond) || block(body)
        }
        For {
            init,
            extra_init,
            cond,
            update,
            body,
            ..
        } => {
            init.as_ref().is_some_and(|s| stmt_has_function(s))
                || extra_init.iter().any(stmt_has_function)
                || cond.as_ref().is_some_and(expr_has_function)
                || update.as_ref().is_some_and(expr_has_function)
                || block(body)
        }
        ForOf { iterable, body, .. } => expr_has_function(iterable) || block(body),
        ForIn { object, body, .. } => expr_has_function(object) || block(body),
        Switch {
            discriminant,
            cases,
            ..
        } => {
            expr_has_function(discriminant)
                || cases.iter().any(|case| {
                    case.test.as_ref().is_some_and(expr_has_function) || block(&case.body)
                })
        }
        Labeled { statement, .. } => stmt_has_function(statement),
        Return { value, .. } => value.as_ref().is_some_and(expr_has_function),
        Throw { value, .. } => expr_has_function(value),
        Try {
            body,
            catches,
            finally,
            ..
        } => {
            block(body)
                || catches.iter().any(|clause| block(&clause.body))
                || finally.as_ref().is_some_and(block)
        }
        Break { .. } | Continue { .. } => false,
    }
}

/// Whether an expression contains a function / arrow / method node anywhere.
fn expr_has_function(expr: &ast::Expr) -> bool {
    use ast::Expr::*;
    let any = |es: &[ast::Expr]| es.iter().any(expr_has_function);
    match expr {
        Function(_) => true,
        ObjectLiteral { properties, .. } => properties.iter().any(|member| match member {
            ast::ObjectMember::Property(property) => expr_has_function(&property.value),
            ast::ObjectMember::Spread { expr, .. } => expr_has_function(expr),
        }),
        ArrayLiteral { elements, .. } => elements.iter().any(|element| match element {
            ast::ArrayElement::Expr(e) | ast::ArrayElement::Spread(e) => expr_has_function(e),
            ast::ArrayElement::Hole => false,
        }),
        Template { parts, .. } => parts.iter().any(|part| match part {
            ast::TemplatePart::Expr(e) => expr_has_function(e),
            ast::TemplatePart::Text(_) => false,
        }),
        TaggedTemplate { tag, exprs, .. } => {
            expr_has_function(tag) || exprs.iter().any(|e| expr_has_function(e))
        }
        StaticMethodCall { args, .. } | Call { args, .. } | New { args, .. } => any(args),
        Assign { value, .. }
        | Await { operand: value, .. }
        | Yield { value, .. }
        | Unary { operand: value, .. }
        | Cast { expr: value, .. }
        | Spread { expr: value, .. } => expr_has_function(value),
        ImportCall { specifier, .. } => expr_has_function(specifier),
        Binary { lhs, rhs, .. } => expr_has_function(lhs) || expr_has_function(rhs),
        Conditional {
            condition,
            when_true,
            when_false,
            ..
        } => {
            expr_has_function(condition)
                || expr_has_function(when_true)
                || expr_has_function(when_false)
        }
        ComputedCall { callee, args, .. }
        | OptionalCall { callee, args, .. }
        | NewDynamic { callee, args, .. } => expr_has_function(callee) || any(args),
        MethodCall { receiver, args, .. } => expr_has_function(receiver) || any(args),
        OptionalMethodCall { object, args, .. } => expr_has_function(object) || any(args),
        OptionalField { object, .. }
        | OptionalIndex { object, .. }
        | Field { object, .. }
        | PrivateField { object, .. } => expr_has_function(object),
        OptionalChain { object, body, .. } | TempBind { value: object, body, .. } => {
            expr_has_function(object) || expr_has_function(body)
        }
        FieldAssign { object, value, .. } | PrivateFieldAssign { object, value, .. } => {
            expr_has_function(object) || expr_has_function(value)
        }
        Index { object, index, .. } => expr_has_function(object) || expr_has_function(index),
        IndexAssign {
            object,
            index,
            value,
            ..
        } => {
            expr_has_function(object) || expr_has_function(index) || expr_has_function(value)
        }
        Number { .. }
        | BigInt { .. }
        | String { .. }
        | RegexLiteral { .. }
        | Bool { .. }
        | Null { .. }
        | Ident(_)
        | StaticField { .. }
        | ChainRoot { .. } => false,
    }
}

/// Collect every maximal identifier word in `text` into `names`. Used as a
/// sound over-approximation of the names a function body references; string and
/// comment contents are swept in too, which only ever keeps an extra (harmless)
/// realm-store mirror.
fn collect_identifier_words(text: &str, names: &mut HashSet<String>) {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let mut start: Option<usize> = None;
    for (index, ch) in text.char_indices() {
        if is_ident(ch) {
            start.get_or_insert(index);
        } else if let Some(from) = start.take() {
            names.insert(text[from..index].to_string());
        }
    }
    if let Some(from) = start {
        names.insert(text[from..].to_string());
    }
}

/// Where a runtime decorator applies, for the typed-context lowering.
#[derive(Clone, Copy)]
struct DecoratorTarget {
    /// The decorated element's declaring class.
    class_idx: u32,
    /// Instance field slot of a field decorator, else `-1`.
    slot: i32,
    /// A returned function replaces the (routed) instance method.
    replaces_method: bool,
    /// A returned function is the field's initializer transform.
    transforms_field: bool,
}

/// Every identifier the source assigns as a member: `<expr>.name = value`.
///
/// A lexical over-approximation, on purpose. Its one consumer asks "could an
/// own property named like this method exist at run time?", and a wrong *yes*
/// (the pattern inside a comment or a string, or an assignment to an
/// unrelated object) only sends that method's calls through by-name dispatch.
/// A wrong *no* is what must not happen for a written name, and a plain scan
/// for `.name =` cannot miss one. Computed keys (`x[k] = f`) are not seen, and
/// such a shadow is still not honoured by a typed call.
fn assigned_member_names(source: &str) -> std::collections::HashSet<String> {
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
        if bytes.get(after) == Some(&b'=')
            && !matches!(bytes.get(after + 1), Some(b'=') | Some(b'>'))
        {
            names.insert(source[start..end].to_string());
        }
        i = end;
    }
    names
}

/// The value of a module binding that folds at its use sites.
#[derive(Clone, Copy, Debug)]
pub(in crate::check) enum Literal {
    Num(f64),
    Bool(bool),
}

/// The last name of each `delete a.b.name` in `source` (see [`Checker::deleted_names`]).
fn deleted_names(source: &str) -> HashSet<String> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    source
        .match_indices("delete ")
        .filter_map(|(at, word)| {
            let operand = &source[at + word.len()..];
            let end = operand.find([';', '\n', ',', '&', '|', '=', '?', '}']).unwrap_or(operand.len());
            let name = operand[..end].trim_end_matches(|c: char| !is_word(c)).rsplit(|c| !is_word(c)).next()?;
            (!name.is_empty()).then(|| name.to_owned())
        })
        .collect()
}

/// The identifiers `source` seems to assign to with a plain `=` (see [`Checker::assigned_names`]).
fn assigned_names(source: &str) -> HashSet<String> {
    let is_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$';
    let bytes = source.as_bytes();
    let mut names = HashSet::new();
    for (at, _) in source.match_indices('=') {
        if matches!(bytes.get(at + 1), Some(b'=' | b'>')) {
            continue;
        }
        let mut head = source[..at].trim_end();
        // `(name as any) = value`
        if let Some(cast) = head.strip_suffix(')').and_then(|head| head.rsplit_once('(')) {
            if let Some((name, _)) = cast.1.split_once(" as ") {
                head = &source[..cast.0.len() + 1 + name.trim_end().len()];
            }
        }
        let head = head.as_bytes();
        let start = head.iter().rposition(|&byte| !is_word(byte)).map_or(0, |last| last + 1);
        // What comes before tells an assignment from a declaration
        // (`let name =`), a type (`let x: name =`) and a member.
        let gap = head[..start].iter().rposition(|byte| !byte.is_ascii_whitespace());
        let starts_expression = gap.map_or(true, |last| {
            matches!(head[last], b';' | b'{' | b'}' | b'(' | b')' | b',' | b'=' | b'>' | b'/')
                || head[last + 1..start].contains(&b'\n')
        });
        if start < head.len() && starts_expression && !head[start].is_ascii_digit() {
            names.insert(source[start..head.len()].to_string());
        }
    }
    names
}
