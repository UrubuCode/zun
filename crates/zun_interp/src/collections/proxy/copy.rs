//! Copies of a proxy's own properties: `Object.assign`, object spread and
//! object rest (§7.3.25 CopyDataProperties, §20.1.2.1, §14.3.3.1) and
//! `Object.getOwnPropertyDescriptors` (§20.1.2.9).
//!
//! All of them ask `[[OwnPropertyKeys]]` **once** and then handle the keys one at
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
        self.proxy_copy_data_properties(source.get(), &|_| false, |interp, key, value| {
            // One property on a fresh object, so that the write to the target
            // is the ordinary native's, whatever kind of object the target is.
            // The holder is no proxy, so this does not come back here.
            let holder = zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic());
            zun_gc::root!(holder = holder);
            define_data_property(holder.get(), key, value);
            interp.call_managed_collection(name, &[target.get(), Value::Object(holder.get())])?;
            Ok(())
        })?;
        Ok(target.get())
    }

    /// §7.3.25 CopyDataProperties from a proxy: `[[OwnPropertyKeys]]` once,
    /// then per key not excluded `[[GetOwnProperty]]` and, if enumerable,
    /// `[[Get]]`, handing each value to `write` before the next key is asked.
    fn proxy_copy_data_properties(
        &mut self,
        proxy: zun_gc::Obj,
        excluded: &dyn Fn(&PropKey) -> bool,
        mut write: impl FnMut(&mut Self, &PropKey, Value) -> Result<(), RunError>,
    ) -> Result<(), RunError> {
        zun_gc::root!(proxy = proxy);
        // The key list is fixed here; each key is then described, read and
        // written before the next one is looked at.
        for key in self.proxy_own_property_keys(proxy.get())? {
            if excluded(&key) {
                continue;
            }
            let Some(descriptor) = self.proxy_get_own_property(proxy.get(), &key)? else {
                continue;
            };
            if Desc::parse(descriptor).enumerable != Some(true) {
                continue;
            }
            let value = self.proxy_get(proxy.get(), &key, Value::Object(proxy.get()))?;
            let value = RootedValue::new(unbox_arg(&value).unwrap_or(value));
            write(self, &key, value.get())?;
        }
        Ok(())
    }

    /// §14.3.3.1 RestBindingInitialization over a proxy: a fresh ordinary
    /// object taking every enumerable own property the pattern did not name.
    pub(crate) fn proxy_object_rest(
        &mut self,
        proxy: zun_gc::Obj,
        excluded: &dyn Fn(&PropKey) -> bool,
    ) -> Result<Value, RunError> {
        zun_gc::root!(proxy = proxy);
        let out = zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic());
        zun_gc::root!(out = out);
        self.proxy_copy_data_properties(proxy.get(), excluded, |_, key, value| {
            define_data_property(out.get(), key, value);
            Ok(())
        })?;
        Ok(Value::Object(out.get()))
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

/// A writable, enumerable, configurable data property on a fresh object.
fn define_data_property(object: zun_gc::Obj, key: &PropKey, value: Value) {
    zun_gc::root!(object = object);
    match value {
        Value::Function(function) => zun_gc::with_current_heap_mut(|heap| match key {
            PropKey::Str(text) => {
                heap.dynamic_set_function(object.get(), text.clone(), function);
            }
            PropKey::Sym(symbol) => {
                heap.dynamic_set_symbol_function(object.get(), *symbol, function);
            }
        }),
        other => {
            let boxed = zun_gc::with_current_heap_mut(|heap| other.box_any(heap))
                .unwrap_or_else(zun_core::Any::void);
            zun_gc::with_current_heap_mut(|heap| match key {
                PropKey::Str(text) => {
                    heap.dynamic_set(object.get(), text.clone(), boxed);
                }
                PropKey::Sym(symbol) => {
                    heap.dynamic_set_symbol(object.get(), *symbol, boxed);
                }
            });
        }
    }
}
