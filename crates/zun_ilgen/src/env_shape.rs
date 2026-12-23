//! Typed, shape-shared capture environments.
//!
//! A closure's capture environment used to be a string-keyed `DynamicObject`:
//! `new.dynamic`, then `dup` + `box.any` + `stdyn $captureN` + `pop` per
//! capture, and `lddyn` per read. Measured on the build VM, that representation
//! costs ~3.5 µs to create a closure with **zero** captures plus ~0.9 µs per
//! capture, of which `alloc_dynamic` (a heap allocation plus an insert into the
//! heap's `dynamic_objects` side table) is ~2.9 µs. The dictionary *read* is
//! only ~17% of the arrow gap; the allocation is the bulk, and a capture-less
//! arrow paid almost all of it. A Tier 0 `newobj` costs ~0.6 µs by comparison.
//!
//! So an environment becomes a plain typed instance. Creation is "push the
//! captures, `newobj`" — `newobj` pops its fields positionally — and a read is
//! `ldfld`.
//!
//! ## One class per capture *shape*, not per closure
//!
//! A TypeDef per capturing closure is the wrong shape:
//! `zun_types::TypeSystem::from_module` resizes *every* type's vtable to the
//! number of distinct method names in the module, and every closure already has
//! a unique name, so one type per closure makes that product types × names — on
//! the order of megabytes for the 430-closure file in `tests/`. Keying on the
//! ordered slot-kind vector instead bounds a module to a few dozen environment
//! types, because the capture arity is at most 4 in practice. The 54% of
//! closures that capture nothing all share the zero-field `<env0>`.
//!
//! An Array-backed environment was measured and is worse: array allocation is
//! ~1.2 µs even compiled.
//!
//! ## Cells
//!
//! A by-cell capture's slot holds a reference to the cell, so both capture modes
//! fit one environment object — the mode only decides the slot kind. The cell
//! itself is a one-field typed instance too, replacing the per-cell
//! `DynamicObject` with a `$value` key.
//!
//! There is exactly one cell class, with an `any` field, rather than one per
//! value kind. A cell outlives the frame that made it and is read by closures
//! that only ever see it through an environment slot, so its field kind would
//! have to be agreed by every frame that touches it; and `emit_param_cells`
//! builds a captured parameter's cell *before* the default-value prologue runs,
//! where a typed parameter the caller omitted still holds the `null` sentinel —
//! an unboxed slot would throw there. The allocation, which is the measured
//! cost, is removed either way.
//!
//! ## Unspellable names
//!
//! `zun_interp::metadata::type_rid_of` is a last-wins name map, so these types
//! are named `<env:…>` / `<cell>`, which no source identifier can collide with.

use super::*;
use crate::function::capture_name;
use zun_il::FIELD_ANY;


/// How one closure's capture environment is represented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EnvPlan {
    /// A string-keyed `DynamicObject`, the representation above.
    ///
    /// Kept, all-or-nothing per closure, for a closure with a capture whose
    /// checked type is `Ty::Function`: a `Function` field decodes to `Void`
    /// (`zun_interp::value`), and `newobj` is refused if *any* field of the
    /// type fails. Each body knows its own representation and a nested creation
    /// reads the parent in the parent's representation, so the two coexist in
    /// one module.
    ///
    /// Only the `Function` spelling lands here. A capture annotated
    /// `(x: number) => number`, or `any`, is not `Ty::Function` and takes an
    /// ordinary `any` slot, which carries a callable correctly:
    /// `Value::box_any` wraps a function value in a function cell and
    /// `unbox_any` recovers it through `Heap::function_of_cell`.
    Dynamic,
    /// A typed instance of a shape-shared class.
    Typed {
        /// The TypeDef token to `newobj`.
        ty: Token,
        /// One FieldDef token per capture, in `environment_slot` order.
        fields: Vec<Token>,
        /// The slot kind byte per capture, parallel to `fields`.
        kinds: Vec<u8>,
    },
}

impl EnvPlan {
    /// The field token and slot kind of one environment slot, when the
    /// environment is typed.
    pub(crate) fn slot(&self, environment_slot: u16) -> Option<(Token, u8)> {
        match self {
            EnvPlan::Dynamic => None,
            EnvPlan::Typed { fields, kinds, .. } => {
                let index = environment_slot as usize;
                Some((*fields.get(index)?, *kinds.get(index)?))
            }
        }
    }
}

/// How a shared closure cell is represented.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CellRep {
    /// A `DynamicObject` with a `$value` key, the representation above.
    Dynamic,
    /// An instance of the shared one-field `<cell>` class.
    Typed {
        /// TypeDef token to `newobj`.
        ty: Token,
        /// The single `any` field holding the cell's value.
        field: Token,
    },
}

/// The slot kind byte for one capture, or `None` when the capture cannot live
/// in a field at all and its whole closure must stay [`EnvPlan::Dynamic`].
///
/// `zun_codegen::eligible::field_jit_ok` admits only Num, Bool, Object and
/// String, so a typed environment alone does not make a closure-creating method
/// Tier 1 eligible; that is gated elsewhere and is not what this chooses for.
/// What it chooses for is correctness in both tiers: an unboxed slot has no
/// encoding for `undefined` and keeps the kind's own coercion instead (NaN for
/// a float), which a typed `ldfld` is then committed to, where the dictionary
/// stored the `undefined` itself.
fn slot_kind(capture: &hir::Capture) -> Option<u8> {
    // A by-cell slot holds a reference to the cell object, whatever the
    // binding's own type is. `null`/`undefined` is the zero address in a
    // reference slot, so this never misfits.
    if capture.mode == CaptureMode::ByCell {
        return Some(zun_il::JitKind::Object.to_byte());
    }
    if matches!(capture.ty, Ty::Function(_)) {
        return None;
    }
    let kind = field_kind_byte(capture.ty);
    if kind == FIELD_ANY {
        return Some(FIELD_ANY);
    }
    Some(
        match zun_il::JitKind::from_byte(kind) {
            // A reference slot takes the absent sentinel as the zero address,
            // so definite assignment does not constrain it.
            zun_il::JitKind::Object | zun_il::JitKind::Array => kind,
            // Num, Bool and String slots answer `NoRepresentation` for
            // `null`/`undefined` and keep a coercion of it. Only a binding sema
            // proved assigned may have one.
            _ if !capture.may_be_absent => kind,
            _ => FIELD_ANY,
        },
    )
}

/// The ordered slot-kind vector that keys a closure's environment class, or
/// `None` when the closure must stay [`EnvPlan::Dynamic`].
fn shape_of(captures: &[hir::Capture]) -> Option<Vec<u8>> {
    // The creation site pushes captures in `environment_slot` order and
    // `newobj` assigns them to slots positionally, so the two must be the same
    // order. Sema numbers them that way; this is the check that says so.
    for (index, capture) in captures.iter().enumerate() {
        if capture.environment_slot as usize != index {
            return None;
        }
    }
    captures.iter().map(slot_kind).collect()
}

/// A shape's unspellable class name, e.g. `<env0>` or `<env:2.14>`.
fn shape_name(shape: &[u8]) -> String {
    if shape.is_empty() {
        return "<env0>".to_string();
    }
    let kinds: Vec<String> = shape.iter().map(|k| k.to_string()).collect();
    format!("<env:{}>", kinds.join("."))
}

/// Emit the cell class and one environment class per distinct capture shape,
/// returning a plan per closure index (parallel to `Program::closures`).
///
/// Call after `emit_classes`, so class TypeDef RIDs still equal their class
/// index plus one, and before any body is lowered, so every `newobj` token
/// exists. Environment types declare no methods (`method_start == method_end`),
/// which keeps them out of every vtable but the resize above.
///
/// `synthetic` false keeps the `DynamicObject` representation throughout and
/// emits no metadata at all. Dynamically compiled code (`new Function`,
/// indirect `eval`) needs that: `zun_module::link` refuses an ephemeral module
/// that declares a type, because `relocate_token` can only relocate a
/// `MethodDef` and `zun_interp::eval` publishes the linked module *without*
/// rebuilding its `TypeSystem`, so an appended TypeDef would have no
/// descriptor. Emitting a `<cell>` unconditionally made every `new Function`
/// body fail to link with "dynamically compiled code may not declare or
/// reference types" — caught by `tests/fn-meta/sloppy-this-in-new-function.ts`,
/// `tests/object-meta/module-scope-and-global-object.ts` and
/// `tests/syntax/scoping-functions-and-calls.ts`.
pub(crate) fn emit_environment_types(
    program: &hir::Program,
    module: &mut Module,
    synthetic: bool,
) -> (Vec<EnvPlan>, CellRep) {
    // A closure is what creates a cell — `cx.boxed` is filled by capture
    // analysis and by the forward-capture pass, both of which need one — so a
    // program with no closures needs no synthetic metadata, and an ordinary
    // module's type and string tables are then unchanged by this stage.
    if !synthetic || program.closures.is_empty() {
        return (
            vec![EnvPlan::Dynamic; program.closures.len()],
            CellRep::Dynamic,
        );
    }
    let cell = {
        let name = module.strings.intern("<cell>");
        let value = module.strings.intern("$value");
        let field_start = module.tables.field_defs.len() as u32 + 1;
        let field = module.tables.add_field_def(FieldDef {
            name: value,
            signature: BlobIndex(0),
            kind: FIELD_ANY,
            is_static: false,
            is_private: false,
        });
        let ty = module.tables.add_type_def(TypeDef {
            name,
            namespace: zun_metadata::StringIndex(0),
            base: Token::null(TableKind::TypeDef),
            field_start,
            field_end: module.tables.field_defs.len() as u32 + 1,
            method_start: 0,
            method_end: 0,
        });
        CellRep::Typed { ty, field }
    };

    let mut by_shape: std::collections::HashMap<Vec<u8>, (Token, Vec<Token>)> =
        std::collections::HashMap::new();
    let mut plans = Vec::with_capacity(program.closures.len());
    for closure in &program.closures {
        let Some(shape) = shape_of(&closure.captures) else {
            plans.push(EnvPlan::Dynamic);
            continue;
        };
        let (ty, fields) = by_shape
            .entry(shape.clone())
            .or_insert_with(|| {
                let name = module.strings.intern(&shape_name(&shape));
                let field_start = module.tables.field_defs.len() as u32 + 1;
                let fields: Vec<Token> = shape
                    .iter()
                    .enumerate()
                    .map(|(index, &kind)| {
                        let fname = module.strings.intern(&capture_name(index as u16));
                        module.tables.add_field_def(FieldDef {
                            name: fname,
                            signature: BlobIndex(0),
                            kind,
                            is_static: false,
                            is_private: false,
                        })
                    })
                    .collect();
                let ty = module.tables.add_type_def(TypeDef {
                    name,
                    namespace: zun_metadata::StringIndex(0),
                    base: Token::null(TableKind::TypeDef),
                    field_start,
                    field_end: module.tables.field_defs.len() as u32 + 1,
                    method_start: 0,
                    method_end: 0,
                });
                (ty, fields)
            })
            .clone();
        plans.push(EnvPlan::Typed {
            ty,
            fields,
            kinds: shape,
        });
    }
    (plans, cell)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zun_il::JitKind;

    fn capture(ty: Ty, mode: CaptureMode, may_be_absent: bool, slot: u16) -> hir::Capture {
        hir::Capture {
            name: format!("c{slot}"),
            outer_slot: slot,
            environment_slot: slot,
            ty,
            mode,
            source: hir::CaptureSource::Local(slot),
            may_be_absent,
        }
    }

    #[test]
    fn a_by_cell_capture_is_a_reference_slot_whatever_its_type() {
        for ty in [Ty::F64, Ty::String, Ty::Any, Ty::Array] {
            let c = capture(ty, CaptureMode::ByCell, true, 0);
            assert_eq!(slot_kind(&c), Some(JitKind::Object.to_byte()));
        }
    }

    #[test]
    fn a_definitely_assigned_number_capture_gets_an_unboxed_slot() {
        let c = capture(Ty::F64, CaptureMode::ByValue, false, 0);
        assert_eq!(slot_kind(&c), Some(field_kind_byte(Ty::F64)));
    }

    #[test]
    fn a_capture_that_may_be_absent_gets_an_any_slot_not_an_unboxed_one() {
        // The whole point of the definite-assignment flag: `newobj` throws on
        // `undefined` into an unboxed slot, where the dictionary stored it.
        for ty in [Ty::F64, Ty::Boolean, Ty::String] {
            let c = capture(ty, CaptureMode::ByValue, true, 0);
            assert_eq!(slot_kind(&c), Some(FIELD_ANY), "{ty:?}");
        }
    }

    #[test]
    fn a_reference_capture_keeps_its_slot_even_when_it_may_be_absent() {
        // `null`/`undefined` is the zero address, so absence costs nothing here.
        let c = capture(Ty::Array, CaptureMode::ByValue, true, 0);
        assert_eq!(slot_kind(&c), Some(JitKind::Array.to_byte()));
    }

    #[test]
    fn a_function_typed_by_value_capture_refuses_a_field() {
        let c = capture(
            Ty::Function(hir::DYNAMIC_FUNCTION),
            CaptureMode::ByValue,
            false,
            0,
        );
        assert_eq!(slot_kind(&c), None);
        assert_eq!(shape_of(std::slice::from_ref(&c)), None);
    }

    #[test]
    fn captures_of_the_same_kinds_in_the_same_order_share_a_shape() {
        let a = vec![
            capture(Ty::F64, CaptureMode::ByValue, false, 0),
            capture(Ty::Any, CaptureMode::ByValue, true, 1),
        ];
        let b = vec![
            capture(Ty::Float(hir::FloatKind::F64), CaptureMode::ByValue, false, 0),
            capture(Ty::String, CaptureMode::ByValue, true, 1),
        ];
        assert_eq!(shape_of(&a), shape_of(&b));
        // And a different order is a different shape.
        let c = vec![
            capture(Ty::Any, CaptureMode::ByValue, true, 0),
            capture(Ty::F64, CaptureMode::ByValue, false, 1),
        ];
        assert_ne!(shape_of(&a), shape_of(&c));
    }

    #[test]
    fn no_captures_is_the_shared_zero_field_shape() {
        assert_eq!(shape_of(&[]), Some(Vec::new()));
        assert_eq!(shape_name(&[]), "<env0>");
    }

    #[test]
    fn shape_names_are_unspellable_and_shape_unique() {
        // `type_rid_of` is a last-wins name map, so a name a user could write
        // would silently steal a class.
        let a = shape_name(&[2, 14]);
        let b = shape_name(&[14, 2]);
        assert_ne!(a, b);
        for name in [&a, &b, &shape_name(&[]), &"<cell>".to_string()] {
            assert!(name.starts_with('<') && name.ends_with('>'), "{name}");
        }
    }
}
