//! The check that an object has the layout typed code is about to use.
//!
//! The static type of a receiver is what the program declared, and an `any` can
//! carry anything into it: an instance of another class, or a plain object.
//! Fields are read and written by position and methods called by vtable slot, so
//! an object of another kind must not get that far. A receiver of exactly the
//! declared class costs one compare; one of a derived class also reads its own
//! table, which lists its ancestors (`virtual_tables` in `Jit::new`); anything
//! else takes a cold path that has the interpreter do the access by name.
//!
//! Without a bridge (AOT, the codegen-only tests) there is no interpreter to
//! fall back to and no table address to embed, and the access is unchecked.

use super::*;

/// The class `type_rid` and its ancestors, from the root down.
pub(crate) fn lineage(zm: &ZmModule, type_rid: u32) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut current = type_rid;
    while current != 0 && chain.len() < 64 {
        let Some(def) = zm.tables.type_defs.get(current as usize - 1) else {
            break;
        };
        chain.push(current);
        let derived = def.base.table() == Some(zun_metadata::TableKind::TypeDef);
        current = if derived { def.base.rid() } else { 0 };
    }
    chain.reverse();
    chain
}

impl Translator<'_> {
    /// The class whose field range holds `field_rid`.
    pub(crate) fn field_owner(&self, field_rid: u32) -> Option<u32> {
        let owns = |def: &zun_metadata::TypeDef| (def.field_start..def.field_end).contains(&field_rid);
        self.zm.tables.type_defs.iter().position(owns).map(|index| index as u32 + 1)
    }

    /// The class that declares the method `method_rid`.
    pub(crate) fn method_owner(&self, method_rid: u32) -> Option<u32> {
        let owns =
            |def: &zun_metadata::TypeDef| (def.method_start..def.method_end).contains(&method_rid);
        self.zm.tables.type_defs.iter().position(owns).map(|index| index as u32 + 1)
    }

    /// Whether the method being compiled has its receiver in local 0.
    pub(crate) fn is_instance_method(&self) -> bool {
        let method = self.zm.tables.method_defs.get((self.method_rid as usize).wrapping_sub(1));
        method.is_some_and(|method| !method.is_static) && self.method_owner(self.method_rid).is_some()
    }

    /// Branch on whether `object` (not null) is an instance of `owner`. Returns
    /// the blocks for yes and no, neither started.
    pub(crate) fn branch_on_layout(&mut self, object: Value, owner: u32) -> (Block, Block) {
        let depth = lineage(self.zm, owner).len() - 1;
        let typed = self.builder.create_block();
        let other = self.builder.create_block();
        let derived = self.builder.create_block();
        let foreign = self.builder.create_block();
        self.builder.set_cold_block(foreign);
        let type_rid = self.builder.ins().load(types::I32, MemFlags::trusted(), object, 0);
        let exact = self.builder.ins().icmp_imm(IntCC::Equal, type_rid, i64::from(owner));
        self.builder.ins().brif(exact, typed, &[], other, &[]);

        // A built-in's id is far above every `TypeDef` rid and has no table.
        self.builder.switch_to_block(other);
        let count = self.types.len() as i64;
        let has_table = self.builder.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, type_rid, count);
        self.builder.ins().brif(has_table, derived, &[], foreign, &[]);

        self.builder.switch_to_block(derived);
        let index = self.builder.ins().uextend(types::I64, type_rid);
        let offset = self.builder.ins().imul_imm(index, 8);
        let tables = self.builder.ins().iconst(types::I64, self.virtual_table_ptrs as i64);
        let entry = self.builder.ins().iadd(tables, offset);
        let table = self.builder.ins().load(types::I64, MemFlags::trusted(), entry, 0);
        let word = self.types.virtual_slot_count() * 2 + depth;
        // Type id 0 (an unlabelled object) has a null table.
        let probe = self.builder.create_block();
        self.builder.ins().brif(table, probe, &[], foreign, &[]);
        self.builder.switch_to_block(probe);
        let ancestor =
            self.builder.ins().load(types::I64, MemFlags::trusted(), table, (word * 8) as i32);
        let is_owner = self.builder.ins().icmp_imm(IntCC::Equal, ancestor, i64::from(owner));
        self.builder.ins().brif(is_owner, typed, &[], foreign, &[]);
        (typed, foreign)
    }

    /// The by-name access of the cold path: `operands` (the object first) go
    /// packed to the host, whose answer comes back packed for `result`. A throw
    /// is left pending for the caller to route.
    pub(crate) fn emit_foreign_access(
        &mut self,
        op: i64,
        rid: u32,
        operands: &[Slot],
        result: Option<JitKind>,
    ) -> Result<Vec<Value>, String> {
        let (buffer, words) = self.pack_bridge_args(operands, result)?;
        let host = self.import("zun_jit_foreign_access", &[types::I64; 6], &[types::I64]);
        let op = self.builder.ins().iconst(types::I64, op);
        let rid = self.builder.ins().iconst(types::I64, i64::from(rid));
        let count = self.builder.ins().iconst(types::I64, words as i64);
        let caller_sp = self.builder.ins().get_stack_pointer(types::I64);
        let caller_fp = self.builder.ins().get_frame_pointer(types::I64);
        let call =
            self.builder.ins().call(host, &[op, rid, buffer, count, caller_sp, caller_fp]);
        let packed = self.builder.inst_results(call)[0];
        Ok(match result {
            None => Vec::new(),
            Some(JitKind::Other) => {
                let at = (words * 8) as i32;
                let tag = self.builder.ins().load(types::I64, MemFlags::trusted(), buffer, at);
                let payload =
                    self.builder.ins().load(types::I64, MemFlags::trusted(), buffer, at + 8);
                vec![tag, payload]
            }
            Some(kind) => vec![crate::shim::unpack_arg(&mut self.builder, packed, kind)],
        })
    }
}
