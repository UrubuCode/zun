use super::function::{lower_closure_function, lower_function};
use super::*;

/// Lower a checked program into a `.zm` module.
pub fn lower(program: &hir::Program) -> Module {
    lower_with(program, true)
}

/// [`lower`] for a module that will be `zun_module::link`ed into a live one
/// (`new Function`, indirect `eval`).
///
/// Such a module may declare no types: `link` refuses one that does, because
/// `relocate_token` only relocates a `MethodDef` and `zun_interp::eval`
/// publishes the linked module without rebuilding its `TypeSystem`, so an
/// appended TypeDef would have no descriptor. Closure environments and cells
/// therefore keep the `DynamicObject` representation here. Lifting this means
/// relocating the TypeDef/FieldDef tables *and* refreshing the interpreter's
/// type system at link time, which is a change to the eval path, not to this
/// one.
pub fn lower_linkable(program: &hir::Program) -> Module {
    lower_with(program, false)
}

/// `ZUN_NO_TYPED_ENV_KIND` turns the `Object` stamp on a typed capture environment
/// off, so one binary can be measured both ways. Read once, at the point the
/// lowering decision is made. It changes the emitted frame-signature bytes, so a
/// prelude cache written with it set holds unstamped (correct, slower) bodies.
fn typed_env_kind_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ZUN_NO_TYPED_ENV_KIND").is_none())
}

fn lower_with(program: &hir::Program, synthetic_environments: bool) -> Module {
    let mut module = Module::new();
    module.requires_codegen = !program.codegen_sites.is_empty();
    module.codegen_sites = program.codegen_sites.clone();
    let source = &program.source_map;
    if !source.text.is_empty() {
        module
            .strings
            .intern(&format!("{}{}", zun_module::SOURCE_TEXT_PREFIX, source.text));
        let closure_base = program.functions.len() as u32;
        let whole = |rid: u32, span: zun_common::Span| zun_module::SequencePoint {
            method_rid: rid,
            pc: zun_module::WHOLE_SPAN_PC,
            source_start: span.start,
            source_end: span.end,
        };
        let functions = source.functions.iter().map(|&(index, span)| whole(index + 1, span));
        let closures = source
            .closures
            .iter()
            .map(|&(index, span)| whole(closure_base + index + 1, span));
        let classes = source
            .classes
            .iter()
            .map(|&(index, span)| whole((index + 1) | zun_module::CLASS_SPAN_FLAG, span));
        module.sequence_points.extend(functions.chain(closures).chain(classes));
    }
    let functions = program.functions.iter().map(|f| (&f.defaults, f.rest_param));
    let closures = program.closures.iter().map(|c| (&c.defaults, c.rest_param));
    for (index, (defaults, rest)) in functions.chain(closures).enumerate() {
        if let Some(first) = defaults
            .iter()
            .position(|default| default.as_ref().is_some_and(|value| value.span.start != value.span.end))
         {
            let count = defaults.len() - first - usize::from(rest.is_some());
            module.sequence_points.push(zun_module::SequencePoint {
                method_rid: index as u32 + 1,
                pc: zun_module::DEFAULTED_PARAMS_PC,
                source_start: count as u32,
                source_end: count as u32,
            });
        }
    }
    let (type_tokens, field_tokens) = emit_classes(program, &mut module);
    // After the classes, so a class TypeDef RID is still its index plus one,
    // and before any body, so every `newobj <env>` token already exists.
    let (env_plans, cell) =
        crate::env_shape::emit_environment_types(program, &mut module, synthetic_environments);
    let layout = Layout {
        type_tokens,
        field_tokens,
        env_plans,
        cell,
    };

    // Reserve one MethodDef per function first so call sites can name any
    // function by token regardless of order. body_offset is patched after
    // each body is emitted.
    for f in &program.functions {
        let name = module.strings.intern(&f.name);
        // The real signature (including the rest-parameter flag) is written
        // with the body below, from the same values given to the body frame.
        let signature = BlobIndex(0);
        module.tables.add_method_def(MethodDef {
            name,
            signature,
            body_offset: u32::MAX,
            is_static: f.is_static,
        });
    }
    for closure in &program.closures {
        let name = module.strings.intern(&closure.name);
        module.tables.add_method_def(MethodDef {
            name,
            signature: BlobIndex(0),
            body_offset: u32::MAX,
            is_static: false,
        });
    }

    // Synthesize ZIL matchers for the static regexes (the `[GeneratedRegex]`
    // analog) and splice them in as extra methods *before* lowering bodies, so
    // their RIDs are allocated when call sites reference them. Patterns outside
    // the compilable subset fall back to the runtime engine (see `RegexPlan`).
    let regex_plan = splice_regex_matchers(program, &mut module);

    for (index, f) in program.functions.iter().enumerate() {
        let (code, handlers, points) = lower_function(
            f,
            &layout,
            &mut module,
            program.functions.len() as u32,
            &regex_plan,
        );
        module
            .sequence_points
            .extend(
                points
                    .into_iter()
                    .map(|(pc, span)| zun_module::SequencePoint {
                        method_rid: index as u32 + 1,
                        pc,
                        source_start: span.start,
                        source_end: span.end,
                    }),
            );
        let local_kinds: Vec<u8> = f.locals.iter().map(|t| jitkind_byte(*t)).collect();
        let signature = frame_signature(
            &mut module,
            f.param_count,
            &local_kinds,
            f.return_ty != Ty::Void,
            jitkind_byte(f.return_ty),
            f.rest_param.is_some(),
        );
        // The receiver fact is recorded from the checked function, not read
        // back out of its name: a name is text a program can influence.
        let offset = write_body_with_facts(
            &mut module.code,
            f.param_count,
            f.locals.len() as u16,
            f.return_ty != Ty::Void,
            jitkind_byte(f.return_ty),
            &local_kinds,
            &code,
            &handlers,
            false,
            Some(BodyFacts {
                declares_this: f.declares_this,
                closure_rest: false,
            }),
        );
        module.tables.method_defs[index].body_offset = offset;
        module.tables.method_defs[index].signature = signature;
    }
    let closure_base = program.functions.len();
    for (index, closure) in program.closures.iter().enumerate() {
        let (code, handlers, points) = lower_closure_function(
            closure,
            &layout,
            &mut module,
            program.functions.len() as u32,
            index as u32,
            &regex_plan,
        );
        module
            .sequence_points
            .extend(
                points
                    .into_iter()
                    .map(|(pc, span)| zun_module::SequencePoint {
                        method_rid: (closure_base + index) as u32 + 1,
                        pc,
                        source_start: span.start,
                        source_end: span.end,
                    }),
            );
        let mut local_kinds: Vec<u8> = closure.locals.iter().map(|t| jitkind_byte(*t)).collect();
        // Local 0 is the capture environment. Sema declares it `DynamicObject`
        // for every closure because it cannot know the representation: the plan
        // is chosen here, from the captures' slot kinds
        // (`env_shape::emit_environment_types`). Only a `Typed` environment is a
        // real class instance read with `ldfld`, and Tier 1 lowers `ldfld` only
        // on an `Object` receiver, so only then is the slot stamped `Object`.
        // A `Dynamic` environment (a `Function`-typed capture, or any
        // dynamically compiled module) is read with `lddyn` and must stay
        // `Other`: stamping it `Object` would hand `lddyn` a receiver the
        // compiled code treats as a class instance.
        if typed_env_kind_enabled()
            && matches!(layout.env_plans.get(index), Some(crate::env_shape::EnvPlan::Typed { .. }))
        {
            if let Some(kind) = local_kinds.first_mut() {
                *kind = zun_il::JitKind::Object.to_byte();
            }
        }
        // A closure never carries the rest flag: its rest-ness is the `@rest>` name
        // marker (readers must not consult a closure's blob for it).
        let signature = frame_signature(
            &mut module,
            closure.param_count + 1,
            &local_kinds,
            closure.return_ty != Ty::Void,
            jitkind_byte(closure.return_ty),
            false,
        );
        // A closure body's local 0 is the capture environment: `param_count`
        // counts it, and the flag tells every reader that the function value
        // supplies it, so a call site pushes `param_count - 1` arguments.
        let offset = write_body_with_facts(
            &mut module.code,
            closure.param_count + 1,
            local_kinds.len() as u16,
            closure.return_ty != Ty::Void,
            jitkind_byte(closure.return_ty),
            &local_kinds,
            &code,
            &handlers,
            true,
            Some(BodyFacts {
                declares_this: closure.declares_this,
                closure_rest: closure.rest_param.is_some(),
            }),
        );
        module.tables.method_defs[closure_base + index].body_offset = offset;
        module.tables.method_defs[closure_base + index].signature = signature;
    }

    module.entry_point = program
        .main
        .map(|index| Token::new(TableKind::MethodDef, index + 1));
    // Record the module initializer's MethodDef token so the runtime can run it
    // once before the entry point (PLAN §3.1, doc 02 area 10).
    module.module_initializer = program
        .module_init
        .map(|index| Token::new(TableKind::MethodDef, index + 1));
    module
}

/// Resolve the native ids the synthesized matcher calls. `None` only if the
/// frozen string/buffer builtins are missing (then every regex falls back).
fn matcher_natives() -> Option<MatcherNatives> {
    Some(MatcherNatives {
        length: zun_natives::resolve("string", "length")?.0,
        char_code_at: zun_natives::resolve("string", "charCodeAt")?.0,
        buffer_read_u32: zun_natives::resolve("buffer", "bufferReadU32")?.0,
        buffer_write_u32: zun_natives::resolve("buffer", "bufferWriteU32")?.0,
        buffer_new: zun_natives::resolve("buffer", "bufferNew")?.0,
    })
}

/// Compile each static regex to a ZIL matcher and splice it into `module`,
/// returning a lowering plan per matcher (parallel to `program.regex_matchers`).
fn splice_regex_matchers(program: &hir::Program, module: &mut Module) -> Vec<RegexPlan> {
    if program.regex_matchers.is_empty() {
        return Vec::new();
    }
    let nat = matcher_natives();
    let fallback = |pattern: &str, flags: &str| -> RegexPlan {
        // These natives back the ordinary (non-static) regex path, so sema has
        // already required them to exist by the time any regex is lowered.
        let regexp_new_id = zun_natives::resolve("collections", "regexpNew")
            .expect("regexpNew intrinsic")
            .0;
        let is_match_id = zun_natives::resolve("collections", "regexpIsMatch")
            .expect("regexpIsMatch intrinsic")
            .0;
        RegexPlan::Fallback {
            regexp_new_id,
            is_match_id,
            pattern: pattern.to_owned(),
            flags: flags.to_owned(),
        }
    };
    let mut plans = Vec::with_capacity(program.regex_matchers.len());
    for cr in &program.regex_matchers {
        let compiled =
            nat.and_then(|nat| zun_regex::zil::compile_is_match(&cr.pattern, &cr.flags, nat));
        match compiled {
            Some(ci) => {
                let base = splice_module(module, &ci.module);
                let is_match_rid = base + (ci.is_match_method.rid() - 1);
                plans.push(RegexPlan::Compiled { is_match_rid });
            }
            None => plans.push(fallback(&cr.pattern, &cr.flags)),
        }
    }
    plans
}

/// Copy every method of a synthesized `src` module into `dst`, returning the
/// RID that `src`'s first method (RID 1) receives in `dst`. Internal
/// `Call <MethodDef>` tokens are shifted by the same delta so the spliced
/// methods still call each other; every other reference in these bodies is a
/// `call.builtin` to a global native id, which needs no remap.
fn splice_module(dst: &mut Module, src: &Module) -> u32 {
    let base = dst.tables.method_defs.len() as u32 + 1;
    let delta = base - 1;
    for md in &src.tables.method_defs {
        let body = read_body(&src.code, md.body_offset).expect("synthesized body reads back");
        let instrs = decode_all(body.code).expect("synthesized code decodes");
        let mut code = Vec::new();
        for ins in &instrs {
            // Re-encoding is length-preserving (fixed-width operands), so
            // relative branch displacements stay valid after the token rewrite.
            let remapped = match (ins.opcode, ins.operand) {
                (Opcode::Call, Operand::Token(t)) if t.table() == Some(TableKind::MethodDef) => {
                    Instruction::new(
                        Opcode::Call,
                        Operand::Token(Token::new(TableKind::MethodDef, t.rid() + delta)),
                    )
                }
                _ => *ins,
            };
            encode(&remapped, &mut code);
        }
        // Names must be module-unique (the loader rejects duplicate exports),
        // so disambiguate every synthesized method with its splice base RID.
        // These methods are only ever reached by `Call <token>`, never by name.
        let name = dst
            .strings
            .intern(&format!("{}${}", src.strings.get(md.name), base));
        let offset = write_body_with_facts(
            &mut dst.code,
            body.param_count,
            body.local_count,
            body.returns_value,
            body.return_kind,
            body.local_kinds,
            &code,
            &[],
            false,
            Some(BodyFacts::default()),
        );
        let signature = frame_signature(
            dst,
            body.param_count,
            body.local_kinds,
            body.returns_value,
            body.return_kind,
            false,
        );
        dst.tables.add_method_def(MethodDef {
            name,
            signature,
            body_offset: offset,
            is_static: md.is_static,
        });
    }
    base
}

/// The method-body value-type code ([`zun_il::JitKind`]) for a checked type.
/// Total number of methods across all classes.
fn total_methods(program: &hir::Program) -> usize {
    program.classes.iter().map(|c| c.methods.len()).sum()
}

/// Emit TypeDef and FieldDef rows for every class and return their tokens:
/// the TypeDef token per class index, and the FieldDef tokens per class.
fn emit_classes(
    program: &hir::Program,
    module: &mut Module,
) -> (Vec<Token>, Vec<Vec<Token>>) {
    let mut type_tokens = Vec::with_capacity(program.classes.len());
    let mut field_tokens = Vec::with_capacity(program.classes.len());

    // The number of top-level functions: method MethodDef RIDs follow them.
    let top_level_fns = program.functions.len() - total_methods(program);

    for (class_idx, class) in program.classes.iter().enumerate() {
        let name = module.strings.intern(&class.name);

        // Field layout is the full inherited-first list; a FieldDef is emitted
        // per full-layout slot so ldfld/stfld tokens address the right slot.
        let mut this_class_fields = Vec::with_capacity(class.fields.len());
        let field_start = module.tables.field_defs.len() as u32 + 1; // RIDs are 1-based
        for field in &class.fields {
            let fname = module.strings.intern(&field.name);
            let tok = module.tables.add_field_def(FieldDef {
                name: fname,
                signature: BlobIndex(0),
                kind: field_kind_byte(field.ty),
                is_static: field.is_static,
                is_private: field.is_private,
            });
            this_class_fields.push(tok);
        }
        let field_end = module.tables.field_defs.len() as u32 + 1;

        // This class's own methods are a contiguous MethodDef range. Their RIDs
        // are func_index + 1, and func indices are top-level functions first,
        // then methods in class order, so the range is derived from them.
        let (method_start, method_end) = match (class.methods.first(), class.methods.last()) {
            (Some(&first), Some(&last)) => (first + 1, last + 2),
            _ => (0, 0),
        };
        let _ = top_level_fns;

        let base = match class.base {
            Some(b) => Token::new(TableKind::TypeDef, b + 1),
            None => Token::null(TableKind::TypeDef),
        };

        let tok = module.tables.add_type_def(TypeDef {
            name,
            namespace: zun_metadata::StringIndex(0),
            base,
            field_start,
            field_end,
            method_start,
            method_end,
        });
        debug_assert_eq!(tok.rid(), class_idx as u32 + 1);
        type_tokens.push(tok);
        field_tokens.push(this_class_fields);
    }

    (type_tokens, field_tokens)
}

/// Intern the signature for a method from the same values its body frame is
/// written with, so the two cannot drift (the module verifier rejects a
/// signature that disagrees with its frame).
fn frame_signature(
    module: &mut Module,
    param_count: u16,
    local_kinds: &[u8],
    returns_value: bool,
    return_kind: u8,
    rest_param: bool,
) -> BlobIndex {
    zun_il::MethodSig::from_frame(param_count, local_kinds, returns_value, return_kind, rest_param)
        .expect("a method frame's parameters are its leading local slots")
        .encode(&mut module.blobs)
}
