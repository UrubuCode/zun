//! Reified runtime type information derived from a loaded Zun module.
//!
//! `TypeSystem` is the shared metadata view for the interpreter, JIT and GC.
//! It owns no executable code and does not alter the `.zm` format: all slots
//! are derived from the stable TypeDef/FieldDef/MethodDef tables.

use std::rc::Rc;

use zun_il::JitKind;
use zun_metadata::Token;
use zun_module::Module;

/// A field's resolved object-layout information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldLayout {
    /// Field definition RID.
    pub field_rid: u32,
    /// Zero-based slot in the object.
    pub slot: usize,
    /// Encoded field value kind.
    pub kind: u8,
}

/// A runtime type descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeDescriptor {
    /// Type definition RID.
    pub type_rid: u32,
    /// Base type token, or null for a root type.
    pub base: Token,
    /// Fields in their physical object-layout order.
    pub fields: Vec<FieldLayout>,
    /// Method RID -> implementation RID for virtual dispatch.
    pub vtable: Vec<u32>,
}

/// Errors found while materializing runtime type information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeError {
    /// A metadata range points outside its table.
    BadMetadata,
    /// A base type token does not identify a local TypeDef.
    BadBase,
}

impl core::fmt::Display for TypeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadMetadata => write!(f, "invalid type metadata range"),
            Self::BadBase => write!(f, "invalid local base type token"),
        }
    }
}

impl std::error::Error for TypeError {}

/// Hands out [`TypeSystem::id`]. Monotonic and never reused for the life of the
/// process, which is the whole point: see the field's documentation.
static NEXT_TYPE_SYSTEM_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Reified types for one loaded module.
#[derive(Debug, Clone, Eq)]
pub struct TypeSystem {
    /// A process-unique identity for this type system, taken from
    /// [`NEXT_TYPE_SYSTEM_ID`] when it is built.
    ///
    /// Publications of this module's layouts to the GC are keyed on it. The key
    /// used to be the `TypeSystem`'s **address** mixed with its type count,
    /// which has an ABA hazard: one type system dropped and another allocated
    /// at the same address with the same count, against a heap that outlived
    /// the first, looks to the heap like layouts it already holds. It would
    /// keep the stale ones — a wrong sweep for string layouts, and for
    /// reference layouts the collector tracing the previous module's slot
    /// offsets, which is heap corruption rather than a wrong answer. An id that
    /// is never reused removes the hazard instead of arguing about whether the
    /// collision is reachable.
    id: u64,
    types: Vec<TypeDescriptor>,
    fields: Vec<Option<FieldLayout>>,
    method_slots: Vec<Option<usize>>,
    /// Per type (0-based by type index): the object slots that hold references
    /// and must be traced, precomputed once. The GC's per-object mark callback
    /// returns a cheap `Rc` clone of this instead of rebuilding the list.
    reference_slots_by_type: Vec<Rc<[usize]>>,
    /// Slots holding an interned-string handle, per type (the string sweep's
    /// counterpart of `reference_slots_by_type`).
    string_slots_by_type: Vec<Rc<[usize]>>,
}

/// Immutable load-time binding for the types supplied by `zun:core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreTypes {
    type_rids: [Option<u32>; 7],
}

impl CoreTypes {
    /// Bind the conventional core type names once while loading the core module.
    /// Runtime lookups thereafter use the positional [`zun_core::CoreTypeId`].
    pub fn from_module(module: &Module, types: &TypeSystem) -> Self {
        let mut type_rids = [None; 7];
        for (index, type_def) in module.tables.type_defs.iter().enumerate() {
            let id = match module.strings.get(type_def.name) {
                "Object" => zun_core::CoreTypeId::Object,
                "String" => zun_core::CoreTypeId::String,
                "Number" => zun_core::CoreTypeId::Number,
                "Boolean" => zun_core::CoreTypeId::Boolean,
                "Array" => zun_core::CoreTypeId::Array,
                "Function" => zun_core::CoreTypeId::Function,
                "Promise" => zun_core::CoreTypeId::Promise,
                _ => continue,
            };
            if types.get(index as u32 + 1).is_some() {
                type_rids[id.get() as usize] = Some(index as u32 + 1);
            }
        }
        Self { type_rids }
    }

    /// Return the local TypeDef RID bound to a core type.
    pub fn get(&self, id: zun_core::CoreTypeId) -> Option<u32> {
        self.type_rids[id.get() as usize]
    }
}

/// Two type systems are equal when they reify the same types. `id` is identity,
/// not content, so it is deliberately excluded — a derived `PartialEq` would
/// make `from_module(m) == from_module(m)` false, which is not what the trait
/// meant here before `id` existed.
impl PartialEq for TypeSystem {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            id: _,
            types,
            fields,
            method_slots,
            reference_slots_by_type,
            string_slots_by_type,
        } = self;
        *types == other.types
            && *fields == other.fields
            && *method_slots == other.method_slots
            && *reference_slots_by_type == other.reference_slots_by_type
            && *string_slots_by_type == other.string_slots_by_type
    }
}

impl TypeSystem {
    /// Build descriptors and virtual dispatch tables from module metadata.
    pub fn from_module(module: &Module) -> Result<Self, TypeError> {
        let method_count = module.tables.method_defs.len();
        let mut method_slots = vec![None; method_count + 1];
        let mut slot_names = Vec::new();
        let mut slot_by_name: std::collections::HashMap<_, usize> =
            std::collections::HashMap::new();
        for (index, method) in module.tables.method_defs.iter().enumerate() {
            let slot = *slot_by_name.entry(method.name).or_insert_with(|| {
                slot_names.push(method.name);
                slot_names.len() - 1
            });
            method_slots[index + 1] = Some(slot);
        }
        let mut types: Vec<TypeDescriptor> = Vec::with_capacity(module.tables.type_defs.len());
        let mut field_index = vec![None; module.tables.field_defs.len() + 1];
        for (index, ty) in module.tables.type_defs.iter().enumerate() {
            let type_rid = index as u32 + 1;
            let mut type_fields = Vec::new();
            for field_rid in ty.field_start..ty.field_end {
                let field = module
                    .tables
                    .field_defs
                    .get(field_rid as usize - 1)
                    .ok_or(TypeError::BadMetadata)?;
                let layout = FieldLayout {
                    field_rid,
                    slot: (field_rid - ty.field_start) as usize,
                    kind: field.kind,
                };
                field_index[field_rid as usize] = Some(layout);
                type_fields.push(layout);
            }

            types.push(TypeDescriptor {
                type_rid,
                base: ty.base,
                fields: type_fields,
                vtable: Vec::new(),
            });
        }
        // Vtables inherit from the base, which may be defined later in the table
        // (prelude classes follow the user's), so resolve them base-first.
        let count = types.len();
        let mut resolved = vec![false; count];
        for start in 0..count {
            let mut chain = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let mut cursor = start;
            while !resolved[cursor] {
                if !seen.insert(cursor) {
                    return Err(TypeError::BadBase);
                }
                chain.push(cursor);
                let base = types[cursor].base;
                if base.is_null() {
                    break;
                }
                if base.table() != Some(zun_metadata::TableKind::TypeDef) {
                    return Err(TypeError::BadBase);
                }
                let base_index = (base.rid() as usize)
                    .checked_sub(1)
                    .ok_or(TypeError::BadBase)?;
                if base_index >= count {
                    return Err(TypeError::BadBase);
                }
                cursor = base_index;
            }
            for &index in chain.iter().rev() {
                let ty = &module.tables.type_defs[index];
                let mut vtable = if ty.base.is_null() {
                    Vec::new()
                } else {
                    types[ty.base.rid() as usize - 1].vtable.clone()
                };
                if vtable.len() < slot_names.len() {
                    vtable.resize(slot_names.len(), 0);
                }
                for rid in ty.method_start..ty.method_end {
                    let slot = method_slots[rid as usize].ok_or(TypeError::BadMetadata)?;
                    vtable[slot] = rid;
                }
                types[index].vtable = vtable;
                resolved[index] = true;
            }
        }
        let reference_slots_by_type = types
            .iter()
            .map(|descriptor| {
                // `Array` belongs here beside `Object`: both field kinds hold a
                // managed address in the slot, and this list is what the
                // collector traces and rewrites. Leaving arrays out meant an
                // array-typed field was never reached from its owner, so the
                // array behind `class Heap { items: Item[] }` was freed by the
                // first collection that did not reach it some other way.
                // `String` is an index into the interned table, `Function` is a
                // rid the compiler keeps off the inline path, and the `Any`
                // carrier lives in the `any_fields` side table - none of those
                // is an address in the slot.
                let slots: Vec<usize> = descriptor
                    .fields
                    .iter()
                    .filter(|field| {
                        matches!(
                            JitKind::from_byte(field.kind),
                            JitKind::Object | JitKind::Array
                        )
                    })
                    .map(|field| field.slot)
                    .collect();
                Rc::from(slots)
            })
            .collect();
        let string_slots_by_type = types
            .iter()
            .map(|descriptor| {
                let slots: Vec<usize> = descriptor
                    .fields
                    .iter()
                    .filter(|field| matches!(JitKind::from_byte(field.kind), JitKind::String))
                    .map(|field| field.slot)
                    .collect();
                Rc::from(slots)
            })
            .collect();
        Ok(Self {
            id: NEXT_TYPE_SYSTEM_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            types,
            fields: field_index,
            method_slots,
            reference_slots_by_type,
            string_slots_by_type,
        })
    }

    /// This type system's process-unique id; see the [`TypeSystem::id`] field.
    ///
    /// Use it, not an address, as the key under which this module's layouts are
    /// published to the GC.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Resolve a local type RID to its descriptor.
    pub fn get(&self, type_rid: u32) -> Option<&TypeDescriptor> {
        type_rid
            .checked_sub(1)
            .and_then(|rid| self.types.get(rid as usize))
    }

    /// Resolve a field RID to its physical slot and encoded value kind.
    pub fn get_field(&self, field_rid: u32) -> Option<FieldLayout> {
        self.fields.get(field_rid as usize).copied().flatten()
    }

    /// Return object slots whose values are references and must be traced. The
    /// list is precomputed per type, so this is a cheap `Rc` clone rather than a
    /// fresh allocation on every call (it is invoked per object during GC).
    pub fn reference_slots(&self, type_rid: u32) -> Rc<[usize]> {
        type_rid
            .checked_sub(1)
            .and_then(|rid| self.reference_slots_by_type.get(rid as usize))
            .cloned()
            .unwrap_or_else(|| Rc::from(Vec::new()))
    }

    /// Object slots whose values are string-table handles. A handle is an
    /// index, not an address, so these are never traced or rewritten; the string
    /// sweep reads them to keep the strings alive.
    pub fn string_slots(&self, type_rid: u32) -> Rc<[usize]> {
        type_rid
            .checked_sub(1)
            .and_then(|rid| self.string_slots_by_type.get(rid as usize))
            .cloned()
            .unwrap_or_else(|| Rc::from(Vec::new()))
    }

    /// Resolve a virtual method token for a runtime type in O(1).
    pub fn resolve_virtual(&self, type_rid: u32, method_rid: u32) -> Option<u32> {
        let slot = self
            .method_slots
            .get(method_rid as usize)
            .copied()
            .flatten()?;
        self.get(type_rid)?
            .vtable
            .get(slot)
            .copied()
            .filter(|&rid| rid != 0)
    }

    /// Resolve a method RID to its compact virtual slot.
    pub fn virtual_slot(&self, method_rid: u32) -> Option<usize> {
        self.method_slots
            .get(method_rid as usize)
            .copied()
            .flatten()
    }

    /// Number of virtual slots materialized in each type vtable.
    pub fn virtual_slot_count(&self) -> usize {
        self.method_slots
            .iter()
            .filter_map(|slot| *slot)
            .max()
            .map_or(0, |slot| slot + 1)
    }

    /// Number of local type descriptors.
    pub fn len(&self) -> usize {
        self.types.len()
    }

    /// Whether no local types were defined.
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    /// Whether a runtime type is the target type or derives from it.
    pub fn is_assignable(&self, runtime_type: u32, target_type: u32) -> bool {
        let mut current = Some(runtime_type);
        while let Some(type_rid) = current {
            if type_rid == target_type {
                return true;
            }
            current = self.get(type_rid).and_then(|descriptor| {
                if descriptor.base.is_null() {
                    None
                } else {
                    Some(descriptor.base.rid())
                }
            });
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two type systems built from the same module are two publishers, so they
    /// must not share a layout key even though their content is identical. The
    /// old key was derived from the object's address, which this test would not
    /// have caught; the point of the id is that it holds whatever the allocator
    /// does.
    #[test]
    fn two_type_systems_from_one_module_have_different_ids() {
        let module = zun_compiler::compile("function main(): int { return 0; }").expect("compile");
        let first = TypeSystem::from_module(&module).expect("types");
        let second = TypeSystem::from_module(&module).expect("types");
        assert_ne!(first.id(), second.id());
        // Identity differs, content does not.
        assert_eq!(first, second);
    }

    #[test]
    fn vtable_resolves_an_override_for_a_derived_type() {
        let module = zun_compiler::compile(
            "class Base { speak(): int { return 1; } }\n\
             class Derived extends Base { speak(): int { return 2; } }\n\
             function main(): int { return 0; }",
        )
        .expect("compile");
        let types = TypeSystem::from_module(&module).expect("types");
        let base_method = module
            .tables
            .method_defs
            .iter()
            .position(|method| module.strings.get(method.name) == "speak")
            .map(|index| index as u32 + 1)
            .expect("base method");
        let derived_method = types
            .resolve_virtual(2, base_method)
            .expect("derived implementation");
        assert_ne!(base_method, derived_method);
    }

    #[test]
    fn vtable_uses_virtual_slots_instead_of_method_rids() {
        let module = zun_compiler::compile(
            "class Base { speak(): int { return 1; } }
             class Derived extends Base { speak(): int { return 2; } }
             function helper(): int { return 3; }
             function main(): int { return 0; }",
        )
        .expect("compile");
        let types = TypeSystem::from_module(&module).expect("types");
        let speak = module
            .tables
            .method_defs
            .iter()
            .position(|method| module.strings.get(method.name) == "speak")
            .map(|index| index as u32 + 1)
            .expect("speak method");
        let slots = types.virtual_slot_count();
        assert!(slots <= module.tables.method_defs.len());
        let slot = types.virtual_slot(speak).expect("speak slot");
        assert!(slot < slots);
        assert_eq!(types.get(2).expect("derived type").vtable.len(), slots);
    }

    #[test]
    fn core_types_bind_the_managed_promise_anchor() {
        let module = zun_compiler::compile(
            "class Promise { state: int; }\n\
             function main(): int { return 0; }",
        )
        .expect("compile");
        let types = TypeSystem::from_module(&module).expect("types");
        let core = CoreTypes::from_module(&module, &types);
        assert!(core.get(zun_core::CoreTypeId::Promise).is_some());
    }

    #[test]
    fn layout_exposes_reference_field_slots() {
        let module = zun_compiler::compile(
            "class Child { value: int; }\n\
             class Parent { child: Child; count: int; }\n\
             function main(): int { return 0; }",
        )
        .expect("compile");
        let types = TypeSystem::from_module(&module).expect("types");
        assert_eq!(types.reference_slots(2).to_vec(), vec![0]);
    }

    #[test]
    fn an_array_typed_field_is_a_reference_slot() {
        // The collector traces and rewrites exactly this list. An array field
        // left out of it is never reached from its owner, so the array behind
        // `class Heap { items: Item[] }` is freed by the first collection that
        // does not reach it some other way.
        let module = zun_compiler::compile(
            "class Item { value: int; }\n\
             class Holder { items: Item[]; names: string[]; count: int; owner: Item; }\n\
             function main(): int { return 0; }",
        )
        .expect("compile");
        let types = TypeSystem::from_module(&module).expect("types");
        assert_eq!(
            types.reference_slots(2).to_vec(),
            vec![0, 1, 3],
            "both array fields and the object field are references; the int is not"
        );
    }
}
