use super::*;
use crate::env_shape::EnvPlan;
use zun_il::FIELD_ANY;
use crate::function::capture_name;


impl<'a, 'b> FnLowerer<'a, 'b> {
    /// The representation of the environment the body being lowered reads from,
    /// i.e. the plan of the closure this *is*. A plain function has none: it
    /// reads no environment, only builds them.
    fn own_env(&self) -> &'a EnvPlan {
        let closure = self.self_closure.expect("capture access outside a closure");
        self.layout
            .env_plans
            .get(closure as usize)
            .expect("every closure has an environment plan")
    }

    /// Push local 0 (the environment) and read one of its slots, returning the
    /// slot kind. `None` means the environment is a `DynamicObject` and the
    /// value was read with `lddyn`.
    fn emit_env_slot_load(&mut self, environment_slot: u16) -> Option<u8> {
        self.emit(Instruction::new(Opcode::LoadLocal, Operand::Local(0)));
        let slot = self.own_env().slot(environment_slot);
        match slot {
            Some((field, kind)) => {
                self.emit(Instruction::new(Opcode::LoadField, Operand::Token(field)));
                Some(kind)
            }
            None => {
                self.emit_dynamic_load(&capture_name(environment_slot));
                None
            }
        }
    }

    /// Read the carrier out of a cell object already on the stack, without
    /// unboxing it. The default-value prologue compares it against the absent
    /// sentinels and must see exactly what the dictionary form saw.
    pub(crate) fn emit_cell_load_raw(&mut self) {
        match self.layout.cell {
            CellRep::Typed { field, .. } => {
                self.emit(Instruction::new(Opcode::LoadField, Operand::Token(field)));
            }
            CellRep::Dynamic => self.emit_dynamic_load("$value"),
        }
    }

    /// Read the value out of a cell object already on the stack.
    pub(crate) fn emit_cell_load(&mut self, ty: Option<Ty>) {
        self.emit_cell_load_raw();
        self.emit_unbox_any(ty);
    }

    /// Store the value on top of the stack into the cell beneath it, leaving
    /// the value on the stack. `stfld` and `stdyn` both pop 2 and push 1 (the
    /// master table says so), so the two spellings agree on the stack.
    pub(crate) fn emit_cell_store(&mut self) {
        match self.layout.cell {
            // An `any` slot boxes the value itself in `store_field`, so no
            // `box.any` is needed on this side.
            CellRep::Typed { field, .. } => {
                self.emit(Instruction::new(Opcode::StoreField, Operand::Token(field)));
            }
            CellRep::Dynamic => {
                self.emit(Instruction::simple(Opcode::BoxAny));
                self.emit_dynamic_store("$value");
            }
        }
    }

    /// Open a fresh cell. The dictionary form needs its object *under* the
    /// value, so it emits `new.dynamic` + `dup` here; the typed form takes its
    /// single field positionally and emits nothing until
    /// [`Self::emit_cell_end`]. Returns what to pass back to it.
    #[must_use]
    pub(crate) fn emit_cell_begin(&mut self) -> CellRep {
        if matches!(self.layout.cell, CellRep::Dynamic) {
            self.emit(Instruction::simple(Opcode::NewDynamic));
            self.emit(Instruction::simple(Opcode::Dup));
        }
        self.layout.cell
    }

    /// Close a fresh cell opened by [`Self::emit_cell_begin`], leaving the cell
    /// object on the stack with its value stored.
    pub(crate) fn emit_cell_end(&mut self, rep: CellRep) {
        match rep {
            CellRep::Typed { ty, .. } => {
                self.emit(Instruction::new(Opcode::NewObj, Operand::Token(ty)));
            }
            CellRep::Dynamic => {
                self.emit(Instruction::simple(Opcode::BoxAny));
                self.emit_dynamic_store("$value");
                self.emit(Instruction::simple(Opcode::Pop));
            }
        }
    }

    /// The MethodDef **rid** a `hir::FuncIndex` names, across both function
    /// index spaces.
    ///
    /// This is the only place the mapping is written. `zun_ilgen::program` lays
    /// the MethodDef table out as `functions` followed by `closures`, so a
    /// plain index is `index + 1` while a closure index is
    /// `closure_method_base + closure + 1`. Deriving one from the other by hand
    /// — `*func + 1` at a call site and `closure_method_base + function + 1` at
    /// a `MakeClosure` — is how a concrete type would resolve to the *wrong
    /// method*, silently, since both produce a rid that exists.
    ///
    /// Panics on a dynamic sentinel: those have no method and the caller must
    /// emit a null token instead.
    pub(crate) fn method_rid(&self, func: hir::FuncIndex) -> u32 {
        if let Some(plain) = hir::as_plain_function(func) {
            return plain + 1;
        }
        if let Some(closure) = hir::as_closure_function(func) {
            return self.closure_method_base + closure + 1;
        }
        panic!("a dynamic sentinel FuncIndex ({func}) names no method");
    }

    /// Push the enclosing closure itself as a closure value.
    pub(super) fn lower_self_closure(&mut self) {
        let function = self.self_closure.expect("SelfClosure outside a closure");
        self.emit(Instruction::new(Opcode::LoadLocal, Operand::Local(0)));
        let token = Token::new(
            TableKind::MethodDef,
            self.method_rid(hir::closure_func_index(function)),
        );
        self.emit(Instruction::new(Opcode::MakeClosure, Operand::Token(token)));
    }

    /// Load the captured cell object from the environment.
    pub(super) fn lower_capture_ref(&mut self, environment_slot: &u16) {
        // A typed environment's by-cell slot is a reference slot, so `ldfld`
        // already yields the cell object; only the dictionary hands back a
        // carrier that has to be unboxed.
        if self.emit_env_slot_load(*environment_slot).is_none() {
            self.emit_unbox_cell();
        }
    }

    /// Store a value into a closure cell, leaving it on the stack.
    pub(super) fn lower_cell_store(&mut self, slot: &hir::LocalSlot, value: &hir::Expr) {
        self.emit(Instruction::new(Opcode::LoadLocal, Operand::Local(*slot)));
        self.expr(value);
        self.emit_cell_store();
        self.emit_unbox_any(Some(value.ty));
    }

    /// Build a fresh cell holding `value` (a `for` loop's per-iteration
    /// binding).
    pub(super) fn lower_cell_new(&mut self, value: &hir::Expr) {
        let rep = self.emit_cell_begin();
        self.expr(value);
        self.emit_cell_end(rep);
    }

    /// Build the capture environment and create the closure value.
    pub(super) fn lower_closure(&mut self, function: &u32, captures: &[hir::ClosureCapture]) {
        let plan = self
            .layout
            .env_plans
            .get(*function as usize)
            .cloned()
            .unwrap_or(EnvPlan::Dynamic);
        match plan {
            // `newobj` pops its fields positionally, so creation is "push the
            // captures, `newobj`" with no `dup`/`stfld`/`pop` per capture, and
            // one allocation instead of `alloc_dynamic`'s heap object plus
            // side-table insert (~2.9 µs of the ~3.5 µs a capture-less closure
            // used to cost).
            EnvPlan::Typed { ty, .. } => {
                for (index, capture) in captures.iter().enumerate() {
                    debug_assert_eq!(capture.capture.environment_slot as usize, index);
                    // `capture.value` already names the right source in the
                    // *enclosing* frame's own representation: `CellRef` for a
                    // local cell, `CaptureRef`/`CaptureLoad` for an inherited
                    // capture, which read the parent environment as the parent
                    // represents it. An `any` slot takes the value as itself —
                    // `store_field` boxes it into the heap's side table — so no
                    // `box.any` is emitted on either kind of slot.
                    self.expr(&capture.value);
                }
                self.emit(Instruction::new(Opcode::NewObj, Operand::Token(ty)));
            }
            EnvPlan::Dynamic => self.lower_dynamic_environment(captures),
        }
        let token = Token::new(
            TableKind::MethodDef,
            self.method_rid(hir::closure_func_index(*function)),
        );
        self.emit(Instruction::new(Opcode::MakeClosure, Operand::Token(token)));
    }

    /// The `DynamicObject` environment: `new.dynamic`, then `dup` + `box.any` +
    /// `stdyn` + `pop` per capture. Reached only by a closure with a
    /// `Function`-typed by-value capture; see [`EnvPlan::Dynamic`].
    fn lower_dynamic_environment(&mut self, captures: &[hir::ClosureCapture]) {
        self.emit(Instruction::simple(Opcode::NewDynamic));
        for capture in captures {
            self.emit(Instruction::simple(Opcode::Dup));
            if capture.capture.mode == CaptureMode::ByCell {
                match capture.capture.source {
                    CaptureSource::Local(slot) => {
                        self.emit(Instruction::new(Opcode::LoadLocal, Operand::Local(slot)));
                        self.emit(Instruction::simple(Opcode::BoxAny));
                    }
                    CaptureSource::Environment {
                        environment_slot, ..
                    } => {
                        // The enclosing closure may itself have a typed
                        // environment, so this reads the parent's own
                        // representation rather than assuming a dictionary.
                        if self.emit_env_slot_load(environment_slot).is_some() {
                            self.emit(Instruction::simple(Opcode::BoxAny));
                        }
                    }
                }
            } else {
                self.expr(&capture.value);
                // A function value stays raw here and `StoreDynamic` routes it
                // to the environment's function slot. (`Value::box_any` *does*
                // carry a callable — it wraps one in a function cell that
                // `unbox_any` recovers through `Heap::function_of_cell` — so
                // this is the dictionary's own routing, not an inability to
                // box. A capture typed `(x: number) => number` or `any` takes
                // an ordinary `any` environment slot and is boxed exactly that
                // way; only the `Function` spelling reaches here.)
                if !matches!(capture.capture.ty, Ty::Function(_)) {
                    self.emit(Instruction::simple(Opcode::BoxAny));
                }
            }
            self.emit_dynamic_store(&capture_name(capture.capture.environment_slot));
            self.emit(Instruction::simple(Opcode::Pop));
        }
    }

    /// Read a captured variable from the closure environment.
    pub(super) fn lower_capture_load(
        &mut self,
        environment_slot: &u16,
        mode: &CaptureMode,
        ty: &Ty,
    ) {
        let kind = self.emit_env_slot_load(*environment_slot);
        if *mode == CaptureMode::ByCell {
            if kind.is_none() {
                self.emit_unbox_cell();
            }
            self.emit_cell_load(Some(*ty));
            return;
        }
        match kind {
            // An unboxed slot decodes straight to the static type; only an
            // `any` slot (and the dictionary) hands back a carrier. This is the
            // read the typed representation exists for.
            Some(kind) if kind != FIELD_ANY => {}
            // A by-value function capture lives in the function slot and
            // `LoadDynamic` already yields `Value::Function`: no unbox.
            _ if matches!(ty, Ty::Function(_)) => {}
            _ => self.emit_unbox_any(Some(*ty)),
        }
    }

    /// Write a captured variable in the closure environment.
    pub(super) fn lower_capture_store(
        &mut self,
        environment_slot: &u16,
        mode: &CaptureMode,
        value: &hir::Expr,
    ) {
        if *mode == CaptureMode::ByCell {
            // The cell is shared, so the write goes to the cell's own `any`
            // field; the environment slot only locates it.
            self.lower_capture_ref(environment_slot);
            self.expr(value);
            self.emit_cell_store();
            self.emit_unbox_any(Some(value.ty));
            return;
        }
        self.emit(Instruction::new(Opcode::LoadLocal, Operand::Local(0)));
        let slot = self.own_env().slot(*environment_slot);
        match slot {
            Some((field, kind)) => {
                self.expr(value);
                self.emit(Instruction::new(Opcode::StoreField, Operand::Token(field)));
                if kind == FIELD_ANY {
                    self.emit_unbox_any(Some(value.ty));
                }
            }
            None => {
                self.expr(value);
                self.emit(Instruction::simple(Opcode::BoxAny));
                self.emit_dynamic_store(&capture_name(*environment_slot));
                self.emit_unbox_any(Some(value.ty));
            }
        }
    }

    /// Read the value out of a closure cell.
    pub(super) fn lower_cell_load(&mut self, slot: &hir::LocalSlot, ty: Ty) {
        self.emit(Instruction::new(Opcode::LoadLocal, Operand::Local(*slot)));
        self.emit_cell_load(Some(ty));
    }
}
