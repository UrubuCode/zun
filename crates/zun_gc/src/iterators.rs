use super::{Heap, Obj};

impl Heap {
    /// One step of an array iterator. The source is an array or a typed array
    /// (§23.1.5.1 CreateArrayIterator); either is re-read on every step.
    pub fn array_iterator_next(&mut self, iterator: Obj) -> Option<zun_core::Any> {
        let key = iterator.addr() as usize;
        let (source, state) = self.array_iterators.get_mut(&key)?;
        let source = *source;
        let mode = state.mode();
        let (index, value) = match self.arrays.get(&(source.addr() as usize)) {
            Some(array) => state.advance(array)?,
            None => {
                // Out of bounds reads as length 0, so it ends the walk here. Tier
                // 0 has already thrown by then; the Tier 1 thunks cannot throw.
                let len = self.typed_array_len(source)?;
                let index = self.array_iterators.get_mut(&key)?.1.advance_within(len)?;
                let value = if mode == 1 {
                    zun_core::Any::void()
                } else {
                    self.typed_iterator_element(source, index)?
                };
                (index, value)
            }
        };
        match mode {
            1 => Some(zun_core::Any::float(index as f64)),
            2 => {
                let pair = self.alloc_array(2);
                self.array_set(pair, 0, zun_core::Any::float(index as f64));
                self.array_set(pair, 1, value);
                Some(zun_core::Any::object(pair.addr() as usize))
            }
            _ => Some(value),
        }
    }
    /// The iteration mode of an array iterator (0 values, 1 keys, 2 entries,
    /// 3 string iterator).
    pub fn array_iterator_mode(&self, iterator: Obj) -> Option<u8> {
        let (_, state) = self.array_iterators.get(&(iterator.addr() as usize))?;
        Some(state.mode())
    }
    pub fn array_iterator_done(&self, iterator: Obj) -> Option<bool> {
        let (source, state) = self.array_iterators.get(&(iterator.addr() as usize))?;
        match self.arrays.get(&(source.addr() as usize)) {
            Some(array) => Some(state.is_done(array)),
            None => Some(state.is_done_within(self.typed_array_len(*source)?)),
        }
    }

    /// Whether `iterator` walks a typed array that is now detached or out of
    /// bounds, which makes the next step a TypeError. A completed iterator
    /// never looks at its source again.
    pub fn array_iterator_out_of_bounds(&self, iterator: Obj) -> bool {
        self.array_iterators
            .get(&(iterator.addr() as usize))
            .is_some_and(|(source, state)| {
                !state.completed() && self.typed_array_out_of_bounds(*source) == Some(true)
            })
    }

    /// Latch a typed-array iterator that has reported completion. Array sources
    /// are left as they were.
    pub fn array_iterator_complete(&mut self, iterator: Obj) {
        if let Some((source, state)) = self.array_iterators.get_mut(&(iterator.addr() as usize)) {
            if !self.arrays.contains_key(&(source.addr() as usize)) {
                state.complete();
            }
        }
    }

    /// The element a typed-array iterator yields: a number, or a BigInt for the
    /// 64-bit kinds.
    fn typed_iterator_element(&mut self, view: Obj, index: usize) -> Option<zun_core::Any> {
        let big = match self.typed_array_element(view)? {
            zun_core::TypedElement::I64 => {
                zun_core::BigInt::from_i64(self.i64_array_get(view, index)?)
            }
            zun_core::TypedElement::U64 => {
                zun_core::BigInt::from_u64(self.u64_array_get(view, index)?)
            }
            _ => return self.typed_array_get_any(view, index),
        };
        Some(zun_core::Any::object(self.alloc_bigint(big).addr() as usize))
    }
    pub fn set_iterator_next(&mut self, iterator: Obj) -> Option<zun_core::Any> {
        let (set, state) = self.set_iterators.get_mut(&(iterator.addr() as usize))?;
        state.next(self.sets.get(&(set.addr() as usize))?)
    }
    pub fn set_iterator_done(&self, iterator: Obj) -> Option<bool> {
        let (set, state) = self.set_iterators.get(&(iterator.addr() as usize))?;
        Some(state.is_done(self.sets.get(&(set.addr() as usize))?))
    }
    pub fn map_iterator_next(&mut self, iterator: Obj) -> Option<Obj> {
        let (map, state) = self.map_iterators.get_mut(&(iterator.addr() as usize))?;
        let (key, value) = state.next(self.maps.get(&(map.addr() as usize))?)?;
        let pair = self.alloc_array(2);
        self.array_set(pair, 0, key);
        self.array_set(pair, 1, value);
        Some(pair)
    }
    /// One step of a `Map` cursor in its own mode: the `[key, value]` pair, the
    /// key, or the value.
    pub fn map_iterator_step(&mut self, iterator: Obj) -> Option<zun_core::Any> {
        let (map, state) = self.map_iterators.get_mut(&(iterator.addr() as usize))?;
        let mode = state.mode();
        let (key, value) = state.next(self.maps.get(&(map.addr() as usize))?)?;
        Some(match mode {
            1 => key,
            2 => value,
            _ => {
                let pair = self.alloc_array(2);
                self.array_set(pair, 0, key);
                self.array_set(pair, 1, value);
                zun_core::Any::object(pair.addr() as usize)
            }
        })
    }
    pub fn map_iterator_done(&self, iterator: Obj) -> Option<bool> {
        let (map, state) = self.map_iterators.get(&(iterator.addr() as usize))?;
        Some(state.is_done(self.maps.get(&(map.addr() as usize))?))
    }
}

impl Heap {
    /// Whether a `Map` cursor is exhausted, latching the answer: once it has
    /// reported completion it stays complete even if the map grows.
    pub fn map_iterator_done_latching(&mut self, iterator: Obj) -> Option<bool> {
        let (map, state) = self.map_iterators.get_mut(&(iterator.addr() as usize))?;
        let done = state.is_done(self.maps.get(&(map.addr() as usize))?);
        if done {
            state.latch_done();
        }
        Some(done)
    }

    /// The `Set` twin of [`Self::map_iterator_done_latching`].
    pub fn set_iterator_done_latching(&mut self, iterator: Obj) -> Option<bool> {
        let (set, state) = self.set_iterators.get_mut(&(iterator.addr() as usize))?;
        let done = state.is_done(self.sets.get(&(set.addr() as usize))?);
        if done {
            state.latch_done();
        }
        Some(done)
    }
}
