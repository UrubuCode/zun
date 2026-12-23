//! `SetIntegrityLevel` (§7.3.15) and `TestIntegrityLevel` (§7.3.16) spelled
//! out over an object's own internal methods.
//!
//! `Object.freeze` / `seal` / `isFrozen` / `isSealed` used to answer for a
//! proxy from the proxy record itself: freezing one froze the record, and both
//! queries answered `true` for every proxy. Both are defined in terms of
//! `[[PreventExtensions]]`, `[[OwnPropertyKeys]]`, `[[GetOwnProperty]]` and
//! `[[DefineOwnProperty]]`, and the order those run in is observable through
//! the handler, so the steps here follow the specification exactly.

use crate::property_ops::{Desc, PropKey};
use crate::{Interp, RunError};

/// The two integrity levels of §7.3.15.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntegrityLevel {
    Sealed,
    Frozen,
}

impl Interp<'_> {
    /// `SetIntegrityLevel(O, level)` (§7.3.15).
    pub(crate) fn set_integrity_level(
        &mut self,
        obj: zun_gc::Obj,
        level: IntegrityLevel,
    ) -> Result<bool, RunError> {
        zun_gc::root!(obj = obj);
        if !self.op_prevent_extensions(obj.get())? {
            return Ok(false);
        }
        let keys = self.op_own_property_keys(obj.get())?;
        for key in keys {
            let descriptor = match level {
                IntegrityLevel::Sealed => self.integrity_descriptor(false)?,
                IntegrityLevel::Frozen => {
                    let Some(current) = self.op_get_own_property(obj.get(), &key)? else {
                        continue;
                    };
                    let accessor = Desc::parse(current).is_accessor();
                    self.integrity_descriptor(!accessor)?
                }
            };
            zun_gc::root!(descriptor = descriptor);
            // DefinePropertyOrThrow.
            if !self.op_define_own_property(obj.get(), &key, descriptor.get())? {
                return Err(self.proto_type_error(&format!(
                    "Cannot redefine property: {}",
                    key_label(&key)
                )));
            }
        }
        Ok(true)
    }

    /// `TestIntegrityLevel(O, level)` (§7.3.16).
    pub(crate) fn test_integrity_level(
        &mut self,
        obj: zun_gc::Obj,
        level: IntegrityLevel,
    ) -> Result<bool, RunError> {
        zun_gc::root!(obj = obj);
        if self.op_is_extensible(obj.get())? {
            return Ok(false);
        }
        let keys = self.op_own_property_keys(obj.get())?;
        for key in keys {
            let Some(current) = self.op_get_own_property(obj.get(), &key)? else {
                continue;
            };
            let shape = Desc::parse(current).shape();
            if shape.configurable {
                return Ok(false);
            }
            if level == IntegrityLevel::Frozen && shape.is_data() && shape.writable {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `{ configurable: false }`, plus `writable: false` for a frozen data
    /// property.
    fn integrity_descriptor(&mut self, lock_writable: bool) -> Result<zun_gc::Obj, RunError> {
        Ok(zun_gc::with_current_heap_mut(|heap| {
            let out = heap.alloc_dynamic();
            heap.dynamic_set(out, "configurable".to_owned(), zun_core::Any::bool(false));
            if lock_writable {
                heap.dynamic_set(out, "writable".to_owned(), zun_core::Any::bool(false));
            }
            out
        }))
    }
}

fn key_label(key: &PropKey) -> String {
    match key {
        PropKey::Str(text) => text.clone(),
        PropKey::Sym(_) => "Symbol()".to_owned(),
    }
}
