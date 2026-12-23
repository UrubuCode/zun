//! The string edges of the heap: every place a string-table handle can be stored.
//!
//! This is the counterpart of `trace.rs` (`children_into`), which enumerates the
//! *object* edges of one record. The string sweep needs no object marking: it
//! reads the handles out of EVERY record and side table, live or dead but not
//! yet swept, which can only over-retain.
//!
//! The walk destructures [`Heap`] with no `..` rest pattern. Adding a field to
//! `Heap` therefore fails to compile here until the new field is either walked
//! or explicitly listed as holding no handle, so a new container kind cannot be
//! added to the object tracer and forgotten by the string tracer.

use super::strings::StringTable;
use super::*;

impl Heap {
    /// Mark every string handle reachable from the heap's own tables.
    pub(crate) fn mark_heap_strings(&mut self) {
        let Heap {
            // Allocation machinery: no handles.
            chunks: _,
            cursor: _,
            nursery_chunks: _,
            nursery_active: _,
            nursery_cursor: _,
            nursery_bytes: _,
            poison_released_memory: _,
            nursery_budget: _,
            allocations: _,
            gc_interval: _,
            young_before_collection: _,
            native_young_collections: _,
            compact_backstop_multiple: _,
            promoted_since_compaction: _,
            free: _,
            free_nursery: _,
            free_records: _,
            addr_index: _,
            next_identity_hash: _,
            remembered_set: _,
            last_remembered: _,
            nursery_records: _,
            // Generation counters: plain numbers, no handles.
            young_live: _,
            old_live: _,
            // Collector scratch: record indices and addresses, no handles.
            released_dead_scratch: _,
            young_side_owners: _,
            nursery_pinned: _,
            young_outside_nursery: _,
            verify_barriers: _,
            tenured_live_bytes: _,
            allocated_since_compaction: _,
            // The table itself and its layouts.
            strings,
            reference_slots: _,
            string_slots,
            string_layout_keys: _,
            last_string_layout_key: _,
            reference_layout_key: _,
            // Symbols carry their description as a Rust string, not a handle.
            symbols: _,
            // Object records: string-kind fields.
            records,
            // Side tables whose values are `Any`, handle lists or nothing.
            dynamic_objects,
            arrays,
            any_fields,
            // Recycled storage, cleared before it is stored, so it holds no
            // `Any` and therefore no string handle. The sweep is what fills it.
            spare_any_fields: _,
            generator_frames,
            generator_states,
            maps,
            sets,
            promises,
            finalizers,
            finalization_queue,
            static_store,
            // Plain object edges (addresses), function handles, or typed
            // payloads with no `Any`: no handle can be stored here.
            weak_refs: _,
            weak_maps: _,
            finalization_registries: _,
            buffers: _,
            data_views: _,
            typed_views: _,
            array_iterators: _,
            set_iterators: _,
            map_iterators: _,
            dates: _,
            errors: _,
            weak_map_objects: _,
            node_buffers: _,
            weak_set_objects: _,
            weak_ref_objects: _,
            regexes: _,
            bigints: _,
            proxies: _,
            // Rooted objects (dynamic objects, so their values are covered
            // through `dynamic_objects`) and weak-key cells.
            global_object: _,
            module_scope: _,
            accessor_names: _,
            private_symbols: _,
            deleted_fields_key: _,
            readded_fields_key: _,
            new_target_key: _,
            collection_watch: _,
            statics: _,
            symbol_cells: _,
            function_cells: _,
        } = self;

        // Records: the string-kind slots of a typed object, or every field word
        // of a type whose layout was never published.
        for record in records.iter() {
            if !record.alive || record.addr.is_null() {
                continue;
            }
            let object = Obj(record.addr);
            match string_slots.get(&object.type_rid()) {
                Some(slots) => {
                    for &slot in slots.iter() {
                        if slot < object.field_count() {
                            strings.mark_word(object.field(slot));
                        }
                    }
                }
                None => {
                    for slot in 0..object.field_count() {
                        strings.mark_word(object.field(slot));
                    }
                }
            }
        }

        let mark_any = |strings: &mut StringTable, value: &zun_core::Any| {
            if let Some(handle) = value.as_string() {
                strings.mark(handle);
            }
        };

        for properties in dynamic_objects.values() {
            for handle in properties.string_references() {
                strings.mark(handle);
            }
        }
        for array in arrays.values() {
            for handle in array.string_references() {
                strings.mark(handle);
            }
        }
        for fields in any_fields.values() {
            for value in fields.values() {
                mark_any(strings, value);
            }
        }
        for frame in generator_frames.values() {
            for value in frame.locals.iter().chain(&frame.eval_stack) {
                mark_any(strings, value);
            }
        }
        for state in generator_states.values() {
            for value in state
                .args
                .iter()
                .chain([&state.current, &state.pending_return])
                .chain(
                    state
                        .frame
                        .iter()
                        .flat_map(|frame| frame.locals.iter().chain(&frame.eval_stack)),
                )
            {
                mark_any(strings, value);
            }
        }
        for table in maps.values().chain(sets.values()) {
            for handle in table.string_references() {
                strings.mark(handle);
            }
        }
        for promise in promises.values() {
            for value in [promise.result(), promise.reason()].into_iter().flatten() {
                mark_any(strings, &value);
            }
        }
        for entry in finalizers.iter() {
            mark_any(strings, &entry.held);
        }
        for record in finalization_queue.iter() {
            mark_any(strings, &record.held);
        }
        for handle in static_store.string_references() {
            strings.mark(handle);
        }
    }
}
