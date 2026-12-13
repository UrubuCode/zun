use super::value_ops::hash_bytes;
use super::{Heap, Obj};

impl Heap {
    pub(super) fn any_hash(&self, value: zun_core::Any) -> u64 {
        match value.tag() {
            zun_core::AnyTag::Int => value.as_int().unwrap() as u64 ^ 0x11,
            zun_core::AnyTag::Float => {
                // SameValueZero: every NaN is one key and -0 equals +0, so the
                // hash must not depend on the NaN payload or the zero's sign.
                let number = value.as_float().unwrap();
                let canonical = if number.is_nan() {
                    f64::NAN
                } else if number == 0.0 {
                    0.0
                } else {
                    number
                };
                spread(canonical.to_bits() ^ 0x22)
            }
            zun_core::AnyTag::Bool => value.as_bool().unwrap() as u64 ^ 0x33,
            zun_core::AnyTag::Object => {
                // A BigInt hashes by value, so that equal BigInts -- always
                // distinct allocations -- land in one bucket.
                let address = value.as_object().unwrap();
                if !self.bigints.is_empty() {
                    if let Some(big) = self.bigints.get(&address) {
                        return hash_bytes(big.to_string().as_bytes()) ^ 0x77;
                    }
                }
                let identity =
                    |address: usize| unsafe { Obj::from_addr(address as *mut u64) }.identity_hash();
                // A function hashes as itself, not as the box around it. The
                // handle holds the address of its environment, which moves.
                let function = self.dynamic_objects.get(&address).and_then(crate::dynamic::boxed_function);
                if let Some(function) = function {
                    let environment = function
                        .environment()
                        .filter(|_| function.builtin_method().is_none())
                        .map_or(0, identity);
                    return spread((u64::from(function.method_rid()) << 32) ^ environment ^ 0xaa);
                }
                identity(address) ^ 0x44
            }
            zun_core::AnyTag::String => {
                self.try_string(value.as_string().unwrap())
                    .map_or(0, |s| hash_bytes(s.as_bytes()))
                    ^ 0x55
            }
            zun_core::AnyTag::Null => 0x66,
            zun_core::AnyTag::Void => 0x77,
            zun_core::AnyTag::ClassDescriptor => value.as_class_descriptor().unwrap() as u64 ^ 0x88,
            zun_core::AnyTag::Symbol => value.as_symbol().unwrap().get() ^ 0x99,
        }
    }
}

/// Carry the high bits of `bits` into the low ones, the only ones a table
/// looks at. A whole number as a double has nothing but zeros there, so every
/// number of a `Set` fell in one bucket.
fn spread(bits: u64) -> u64 {
    let mixed = bits.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    mixed ^ (mixed >> 32)
}
