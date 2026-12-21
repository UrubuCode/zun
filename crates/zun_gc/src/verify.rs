//! Verification of the remembered-set invariant.
//!
//! A young collection never traces an old object: it trusts that every old
//! object holding a young reference is in the remembered set. A store that
//! reaches a tenured object without passing the write barrier breaks that
//! trust silently -- the young target is swept or moved while the old object
//! still points at it. This pass checks the trust instead of assuming it: before
//! each young collection it walks every old object's strong edges (the same
//! edges the marker follows, through `Heap::children_into`) and reports each
//! one that leads to a young object without the owner being remembered.

use super::*;

/// Whether remembered-set verification runs before every young collection.
/// A newtype so `Heap` keeps `#[derive(Default)]` with the environment as the
/// default: `ZUN_GC_VERIFY=1` turns it on, `ZUN_GC_VERIFY=0` off, and unset it
/// follows `debug_assertions` (the test profile of a debug build).
#[derive(Debug, Clone, Copy)]
pub(super) struct VerifyBarriers(pub(super) bool);

impl Default for VerifyBarriers {
    fn default() -> Self {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        Self(*ON.get_or_init(|| match std::env::var("ZUN_GC_VERIFY") {
            Ok(value) => parse_stress_on(Some(&value)),
            Err(_) => cfg!(debug_assertions),
        }))
    }
}

impl Heap {
    /// Turn remembered-set verification on or off for this heap.
    pub fn set_verify_barriers(&mut self, verify: bool) {
        self.verify_barriers.0 = verify;
    }

    /// Every old object that holds a young reference without being remembered,
    /// described for a failure message. Empty when the barrier is complete.
    pub fn unremembered_old_to_young_edges(
        &self,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
    ) -> Vec<String> {
        let mut violations = Vec::new();
        let mut children = Vec::new();
        for record in &self.records {
            if !record.alive || record.generation != records::Generation::Old {
                continue;
            }
            let owner = Obj(record.addr);
            if self.remembered_set.contains(&(owner.addr() as usize)) {
                continue;
            }
            children.clear();
            self.children_into(owner, ref_slots, &mut children);
            for &child in &children {
                let young = self.addr_index.get(child).is_some_and(|idx| {
                    self.records[idx].alive
                        && self.records[idx].generation == records::Generation::Young
                });
                if young {
                    violations.push(format!(
                        "old object {:#x} (type rid {}) holds young object {:#x} \
                         without a write barrier",
                        owner.addr() as usize,
                        owner.type_rid(),
                        child
                    ));
                    break;
                }
            }
        }
        violations
    }

    /// Panic when an old object holds an unremembered young reference.
    pub(crate) fn verify_remembered_set(
        &self,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
    ) {
        let violations = self.unremembered_old_to_young_edges(ref_slots);
        assert!(
            violations.is_empty(),
            "remembered-set invariant broken, a store skipped the write barrier: {}",
            violations.join("; ")
        );
    }
}

impl Heap {
    /// Every disagreement between an object's label and the side tables.
    ///
    /// The header id (`Obj::runtime_kind`) is a direct
    /// statement of what the side tables already say by membership, so this is
    /// the check that the two agree. It asserts, for every live object:
    ///
    /// * a member of a kind-specific table carries that table's kind;
    /// * no object is a member of tables of two different kinds;
    /// * an instance of a user class or a `PlainObject` is a member of no
    ///   kind-specific table.
    ///
    /// `dynamic_objects` and `any_fields` are not kind-specific: an array or a
    /// class instance can carry an expando bag, so they say nothing about kind.
    /// `dynamic_objects` is checked only where it is conclusive: a `PlainObject`
    /// always has its bag (`alloc_dynamic` inserts it). The bag is *not*
    /// checked the other way: an "instance bag" is the expando table of any
    /// non-plain receiver, and measured on the conformance corpus it sits on
    /// arrays as well as on class instances. `weak_set_objects` and `node_buffers` are
    /// brands on `weak_map_objects` / `typed_views` members, not tables of
    /// their own, so they are checked for containment.
    ///
    /// A table address with no live record is skipped: its storage may already
    /// have been released, and reading a header there is not safe. That is a
    /// different invariant (a swept object left in a table) and is not what this
    /// gate measures.
    pub fn runtime_kind_violations(&self) -> Vec<String> {
        use zun_core::RuntimeKind as K;

        let mut violations = Vec::new();
        // Address -> (expected kind, table that said so).
        let mut claimed: HashMap<usize, (K, &'static str)> = HashMap::default();

        let mut claim = |violations: &mut Vec<String>,
                         table: &'static str,
                         expected: K,
                         addr: usize| {
            if !self.is_live_address(addr) {
                return;
            }
            let object = Obj(addr as *mut u64);
            match object.runtime_kind() {
                Some(found) if found == expected => {}
                found => violations.push(format!(
                    "object {addr:#x} is in `{table}` (expects {expected:?}) but its header \
                     says {found:?} (stored id {:#x})",
                    object.type_rid()
                )),
            }
            match claimed.get(&addr) {
                Some(&(other, other_table)) if other != expected => violations.push(format!(
                    "object {addr:#x} is in two kind-specific tables: `{other_table}` \
                     ({other:?}) and `{table}` ({expected:?})"
                )),
                Some(_) => {}
                None => {
                    claimed.insert(addr, (expected, table));
                }
            }
        };

        macro_rules! table {
            ($name:literal, $kind:expr, $map:expr) => {
                for &addr in $map.keys() {
                    claim(&mut violations, $name, $kind, addr);
                }
            };
        }
        table!("arrays", K::Array, self.arrays);
        table!("buffers", K::ArrayBuffer, self.buffers);
        table!("data_views", K::DataView, self.data_views);
        table!("typed_views", K::TypedArray, self.typed_views);
        table!("array_iterators", K::ArrayIterator, self.array_iterators);
        table!("set_iterators", K::SetIterator, self.set_iterators);
        table!("map_iterators", K::MapIterator, self.map_iterators);
        table!("generator_states", K::Generator, self.generator_states);
        table!("generator_frames", K::Generator, self.generator_frames);
        table!("dates", K::Date, self.dates);
        table!("errors", K::Error, self.errors);
        table!("maps", K::Map, self.maps);
        table!("sets", K::Set, self.sets);
        table!("weak_ref_objects", K::WeakRef, self.weak_ref_objects);
        table!("promises", K::Promise, self.promises);
        table!("regexes", K::RegExp, self.regexes);
        table!("bigints", K::BigInt, self.bigints);
        table!("proxies", K::Proxy, self.proxies);
        table!(
            "finalization_registries",
            K::FinalizationRegistry,
            self.finalization_registries
        );
        // A WeakSet is a WeakMap-table member with the brand.
        for &addr in self.weak_map_objects.keys() {
            let expected = if self.weak_set_objects.contains(&addr) {
                K::WeakSet
            } else {
                K::WeakMap
            };
            claim(&mut violations, "weak_map_objects", expected, addr);
        }
        for &addr in &self.weak_set_objects {
            if self.is_live_address(addr) && !self.weak_map_objects.contains_key(&addr) {
                violations.push(format!(
                    "object {addr:#x} is branded a WeakSet but is not in `weak_map_objects`"
                ));
            }
        }
        for &addr in &self.node_buffers {
            if self.is_live_address(addr) && !self.typed_views.contains_key(&addr) {
                violations.push(format!(
                    "object {addr:#x} is branded a Node Buffer but is not in `typed_views`"
                ));
            }
        }

        // An instance of a user class (a `TypeDef` rid, or an unlabelled id) and
        // a `PlainObject` must be in no kind-specific table; every built-in
        // label was checked above from the table side.
        for record in &self.records {
            if !record.alive || record.addr.is_null() {
                continue;
            }
            let object = Obj(record.addr);
            let addr = record.addr as usize;
            if object.runtime_kind() == Some(K::ArrayBuffer) {
                // The length word's side-table flag and the `buffers` table
                // must agree: a flagged buffer with no entry has lost its
                // bytes, an entry for an unflagged one is a stale table row.
                let word = unsafe { *record.addr.add(zun_core::ARRAY_BUFFER_LENGTH_SLOT) };
                let flagged = word & zun_core::ARRAY_BUFFER_SIDE_TABLE != 0;
                if flagged != self.buffers.contains_key(&addr) {
                    violations.push(format!(
                        "ArrayBuffer {addr:#x} says side-table={flagged} in its length word \
                         but `buffers` disagrees"
                    ));
                }
                if object.payload_slots() == 0 {
                    violations.push(format!(
                        "ArrayBuffer {addr:#x} has no length word (payload_slots == 0)"
                    ));
                }
            }
            let what = match object.runtime_kind() {
                None => "a typed instance",
                Some(K::PlainObject) => "a PlainObject",
                Some(_) => continue,
            };
            if let Some(&(expected, table)) = claimed.get(&addr) {
                violations.push(format!(
                    "object {addr:#x} (stored id {:#x}) is {what} but is in `{table}` \
                     (a {expected:?} table)",
                    object.type_rid()
                ));
            }
            if object.runtime_kind() == Some(K::PlainObject)
                && !self.dynamic_objects.contains_key(&addr)
            {
                violations.push(format!(
                    "object {addr:#x} is a PlainObject but has no entry in `dynamic_objects`"
                ));
            }
        }
        violations
    }

    /// Panic when a header label disagrees with the side tables.
    pub fn verify_runtime_kinds(&self) {
        let violations = self.runtime_kind_violations();
        assert!(
            violations.is_empty(),
            "runtime-kind labels disagree with the side tables: {}",
            violations.join("; ")
        );
    }

    fn is_live_address(&self, addr: usize) -> bool {
        self.addr_index
            .get(addr)
            .is_some_and(|idx| self.records[idx].alive && self.records[idx].addr as usize == addr)
    }
}

impl Heap {
    /// Every disagreement between where storage is and what the address-based
    /// write barrier (`Heap::address_barrier_sound`) and the two free lists
    /// assume about it.
    ///
    /// The remembered-set check above only notices a broken address test when a
    /// program happens to store an old-to-young edge while it is broken. This
    /// one checks the premise itself, on every heap a collection sees, whether
    /// or not anything was stored:
    ///
    /// * while the address barrier is taken as sound, a live record is young
    ///   exactly when its address is inside the nursery's reserved range;
    /// * `free` names dead records whose block is tenured storage;
    /// * `free_nursery` names dead records whose block is inside a current
    ///   nursery chunk, and is non-empty only while `nursery_pinned` (the
    ///   release of the nursery must have emptied it: a stale entry is a
    ///   use-after-free on the next allocation of that size).
    pub fn address_invariant_violations(&self) -> Vec<String> {
        let mut violations = Vec::new();
        let ranges = self.nursery_ranges();
        let in_chunk = |addr: *mut u64| crate::collection::address_in(&ranges, addr);
        if self.address_barrier_sound() {
            for record in self.records.iter().filter(|record| record.alive) {
                let in_range = self.nursery_chunks.in_range(record.addr as usize);
                let young = record.generation == records::Generation::Young;
                if in_range != young {
                    violations.push(format!(
                        "{:?} object {:#x} is {} the nursery range while the address barrier is on",
                        record.generation,
                        record.addr as usize,
                        if in_range { "inside" } else { "outside" }
                    ));
                }
            }
        }
        for &idx in self.free.values().flatten() {
            let record = &self.records[idx];
            if record.alive
                || record.addr.is_null()
                || self.nursery_chunks.in_range(record.addr as usize)
                || in_chunk(record.addr)
            {
                violations.push(format!(
                    "tenured free list names record {idx} at {:#x} (alive: {}), which is not a \
                     dead tenured block",
                    record.addr as usize, record.alive
                ));
            }
        }
        if !self.nursery_pinned && self.free_nursery.values().any(|list| !list.is_empty()) {
            violations.push(
                "nursery free list is not empty although the nursery was released".to_string(),
            );
        }
        for &idx in self.free_nursery.values().flatten() {
            let record = &self.records[idx];
            if record.alive || record.addr.is_null() || !in_chunk(record.addr) {
                violations.push(format!(
                    "nursery free list names record {idx} at {:#x} (alive: {}), which is not a \
                     dead block in a current nursery chunk",
                    record.addr as usize, record.alive
                ));
            }
        }
        violations
    }

    /// Panic when storage placement disagrees with the address barrier's premise.
    pub(crate) fn verify_address_invariant(&self) {
        let violations = self.address_invariant_violations();
        assert!(
            violations.is_empty(),
            "address-barrier invariant broken: {}",
            violations.join("; ")
        );
    }
}
