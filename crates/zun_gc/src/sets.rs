use super::{any_same_value_zero, Heap, Obj};

impl Heap {
    pub fn alloc_set(&mut self) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::Set, 0);
        self.sets
            .insert(object.addr() as usize, zun_core::OrderedMap::new());
        object
    }

    #[allow(clippy::redundant_guards)] // guard normalizes -0.0 via == ; a float pattern cannot
    pub fn set_add(&mut self, object: Obj, value: zun_core::Any) -> Option<bool> {
        let value = match value.as_float() {
            Some(f) if f == 0.0 => zun_core::Any::float(0.0),
            _ => value,
        };
        let hash = self.any_hash(value);
        let strings = &self.strings;
        let bigints = &self.bigints;
        let objects = &self.dynamic_objects;
        let set = self.sets.get_mut(&(object.addr() as usize))?;
        let existed = set
            .get(hash, |candidate| {
                any_same_value_zero(candidate, value, strings, bigints, objects)
            })
            .is_some();
        if !existed {
            set.insert(value, zun_core::Any::bool(true), hash, |candidate| {
                any_same_value_zero(candidate, value, strings, bigints, objects)
            });
            if let Some(child) = value.as_object() {
                self.write_barrier(object, child as u64);
            }
        }
        Some(!existed)
    }

    pub fn set_has(&self, object: Obj, value: zun_core::Any) -> Option<bool> {
        let hash = self.any_hash(value);
        let strings = &self.strings;
        let bigints = &self.bigints;
        let objects = &self.dynamic_objects;
        Some(
            self.sets
                .get(&(object.addr() as usize))?
                .get(hash, |candidate| {
                    any_same_value_zero(candidate, value, strings, bigints, objects)
                })
                .is_some(),
        )
    }

    pub fn set_remove(&mut self, object: Obj, value: zun_core::Any) -> Option<bool> {
        let hash = self.any_hash(value);
        let strings = &self.strings;
        let bigints = &self.bigints;
        let objects = &self.dynamic_objects;
        Some(
            self.sets
                .get_mut(&(object.addr() as usize))?
                .remove(hash, |candidate| {
                    any_same_value_zero(candidate, value, strings, bigints, objects)
                })
                .is_some(),
        )
    }

    pub fn set_len(&self, object: Obj) -> Option<usize> {
        self.sets
            .get(&(object.addr() as usize))
            .map(zun_core::OrderedMap::len)
    }

    pub fn set_clear(&mut self, object: Obj) -> Option<()> {
        self.sets.get_mut(&(object.addr() as usize))?.clear();
        Some(())
    }

    pub fn set_values(&self, object: Obj) -> Option<Vec<zun_core::Any>> {
        Some(
            self.sets
                .get(&(object.addr() as usize))?
                .iter()
                .map(|(key, _)| key)
                .collect(),
        )
    }
}
