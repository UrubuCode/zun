//! Copies of a proxy's own properties: `Object.assign` and object spread
//! (§7.3.25 CopyDataProperties, §20.1.2.1) and
//! `Object.getOwnPropertyDescriptors` (§20.1.2.9).
//!
//! All three ask `[[OwnPropertyKeys]]` **once** and then handle the keys one at
//! a time, strings and symbols alike, because every one of those calls is
//! observable through a trap.

use super::object_ops::key_value;
use super::trap::RootedValue;
use crate::collections::{object, unbox_arg};
use crate::property_ops::{Desc, PropKey};
use crate::value::Value;
use crate::{Interp, RunError};

impl Interp<'_> {
    /// `objectAssign(target, source)`. Anything but a proxy source is the
    /// ordinary native's business.
    pub(crate) fn col_object_assign(
        &mut self,
        name: &str,
        args: &[Value],
    ) -> Result<Value, RunError> {
        let source = args.get(1).and_then(object).filter(|found| {
            zun_gc::with_current_heap(|heap| {
                heap.proxy_target(*found).is_some() || heap.proxy_is_revoked(*found)
            })
        });
        let Some(source) = source else {
            return self.col_object_core(name, args);
        };
        zun_gc::root!(source = source);
        // §20.1.2.1 step 1: `ToObject(target)` comes first. Assigning nothing
        // makes the ordinary native do exactly that and answer the target.
        let first = args.first().ok_or(RunError::BadToken)?.clone();
        let target = self.col_object_core(name, &[first, Value::Void])?;
        let target = RootedValue::new(target);
        // The key list is fixed here; each key is then described, read and
        // written before the next one is looked at.
        for key in self.proxy_own_property_keys(source.get())? {
            let Some(descriptor) = self.proxy_get_own_property(source.get(), &key)? else {
                continue;
            };
            if Desc::parse(descriptor).enumerable != Some(true) {
                continue;
            }
            let value = self.proxy_get(source.get(), &key, Value::Object(source.get()))?;
            let value = RootedValue::new(unbox_arg(&value).unwrap_or(value));
            // One property on a fresh object, so that the write to the target
            // is the ordinary native's, whatever kind of object the target is.
            // The holder is no proxy, so this does not come back here.
            let holder = zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic());
            zun_gc::root!(holder = holder);
            match value.get() {
                Value::Function(function) => zun_gc::with_current_heap_mut(|heap| match &key {
                    PropKey::Str(text) => {
                        heap.dynamic_set_function(holder.get(), text.clone(), function);
                    }
                    PropKey::Sym(symbol) => {
                        heap.dynamic_set_symbol_function(holder.get(), *symbol, function);
                    }
                }),
                other => {
                    let boxed = zun_gc::with_current_heap_mut(|heap| other.box_any(heap))
                        .unwrap_or_else(zun_core::Any::void);
                    zun_gc::with_current_heap_mut(|heap| match &key {
                        PropKey::Str(text) => {
                            heap.dynamic_set(holder.get(), text.clone(), boxed);
                        }
                        PropKey::Sym(symbol) => {
                            heap.dynamic_set_symbol(holder.get(), *symbol, boxed);
                        }
                    });
                }
            }
            self.call_managed_collection(name, &[target.get(), Value::Object(holder.get())])?;
        }
        Ok(target.get())
    }

    /// `Object.getOwnPropertyDescriptors(proxy)` (§20.1.2.9): no value is ever
    /// read, only `ownKeys` and then one `getOwnPropertyDescriptor` per key.
    pub(crate) fn proxy_own_descriptors(
        &mut self,
        proxy: zun_gc::Obj,
    ) -> Result<Value, RunError> {
        zun_gc::root!(proxy = proxy);
        let keys = self.proxy_own_property_keys(proxy.get())?;
        let out = zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic());
        zun_gc::root!(out = out);
        for key in keys {
            let found = self.call_managed_collection(
                "objectGetOwnPropertyDescriptor",
                &[Value::Object(proxy.get()), key_value(&key)],
            )?;
            let Some(descriptor) = object(&found) else {
                continue;
            };
            let boxed = zun_core::Any::object(descriptor.addr() as usize);
            zun_gc::with_current_heap_mut(|heap| match &key {
                PropKey::Str(text) => {
                    heap.dynamic_set(out.get(), text.clone(), boxed);
                }
                PropKey::Sym(symbol) => {
                    heap.dynamic_set_symbol(out.get(), *symbol, boxed);
                }
            });
        }
        Ok(Value::Object(out.get()))
    }
}
