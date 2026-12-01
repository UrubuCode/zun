//! The tiering bridge: a [`CallHook`] that routes hot calls to the JIT.
//!
//! The hook counts how often each method is called. While a method is cold it
//! returns `None`, so the interpreter runs it. Once its count crosses the
//! threshold it is compiled on demand (together with its eligible-callee
//! closure) and every later call goes to native code. Methods outside the
//! typed Cranelift subset retain the interpreter fallback; selected managed
//! object, array, string, and collection paths are eligible when their ABI
//! and safepoint contract is available.
//!
//! Marshalling: argument [`Value`]s are packed into the shim's `u64` buffer and
//! the packed result is unpacked by the method's return kind.

use std::cell::RefCell;
use std::collections::HashMap;

/// The loop and call counters are keyed by small integers the engine chose, and
/// read on every interpreted back-edge, so they use the heap's cheap hasher
/// rather than SipHash.
type FastMap<K, V> = zun_gc::fast_hash::HashMap<K, V>;

use zun_codegen::{Jit, JitAnyAbi, JitKind, NumKind};
use zun_interp::value::Value;
use zun_interp::CallHook;
use zun_module::Module;

/// How many interpreted calls a method takes before it is JIT-compiled.
pub const DEFAULT_THRESHOLD: u32 = 2;

/// A hot loop boundary ready for a future on-stack replacement transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsrRequest {
    /// Method containing the active Tier 0 frame.
    pub method_rid: u32,
    /// IL program counter identifying the loop target.
    pub target_pc: usize,
}

/// Tier 0 state captured at a hot loop boundary for a future OSR transfer.
#[derive(Debug, Clone)]
pub struct OsrSnapshot {
    pub method_rid: u32,
    pub target_pc: usize,
    pub pc: usize,
    pub stack: Vec<Value>,
    pub locals: Vec<Value>,
}

/// Bridges the interpreter to a lazily-compiled [`Jit`].
pub struct JitHook<'a> {
    jit: RefCell<Jit>,
    module: &'a Module,
    counts: RefCell<FastMap<u32, u32>>,
    loop_counts: RefCell<FastMap<(u32, usize), u64>>,
    osr_requests: RefCell<Vec<OsrRequest>>,
    osr_snapshots: RefCell<Vec<OsrSnapshot>>,
    /// Hotness counters for live loop OSR, separate from `loop_counts`.
    osr_counts: RefCell<FastMap<(u32, usize), u64>>,
    /// Per-loop OSR state: a ready entry or a cached "no OSR here" verdict.
    osr_loops: RefCell<FastMap<(u32, usize), OsrLoop>>,
    osr_transfers: std::cell::Cell<u64>,
    threshold: u32,
    /// `ZUN_JIT_TRACE` set: report hot methods that are not eligible (read once;
    /// `try_call` is on the call path). `None` when tracing is off.
    method_trace: Option<MethodTrace>,
}

/// State for explaining whole-method ineligibility under `ZUN_JIT_TRACE`.
struct MethodTrace {
    /// `zun_codegen::method_rejections`, computed lazily with the runtime config.
    reasons: RefCell<Option<HashMap<u32, String>>>,
    reported: RefCell<std::collections::HashSet<u32>>,
}

/// Cached result of the loop-OSR gate for one `(method, header)`.
enum OsrLoop {
    Ready(zun_codegen::OsrEntryId, Vec<JitKind>),
    Rejected,
}

impl core::fmt::Debug for JitHook<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("JitHook")
            .field("threshold", &self.threshold)
            .finish()
    }
}

impl<'a> JitHook<'a> {
    /// Wrap a JIT with the default hotness threshold.
    pub fn new(jit: Jit, module: &'a Module) -> Self {
        Self::with_threshold(jit, module, DEFAULT_THRESHOLD)
    }

    /// Whether the given method has been JIT-compiled so far (observability).
    pub fn jit_is_defined(&self, method_rid: u32) -> bool {
        self.jit.borrow().is_defined(method_rid)
    }

    /// Wrap a JIT with a custom threshold (0 compiles on the first call).
    pub fn with_threshold(jit: Jit, module: &'a Module, threshold: u32) -> Self {
        let mut jit = jit;
        // Pre-OSR tiering: compile eligible loop-containing methods at their
        // normal entry point before execution. No suspended Tier 0 frame is
        // transferred; ineligible methods retain the interpreter fallback.
        let loop_methods: Vec<u32> = (1..=module.tables.method_defs.len() as u32)
            .filter(|&rid| jit.is_compiled(rid) && method_contains_backedge(module, rid))
            .collect();
        for rid in loop_methods {
            let _ = jit.ensure_compiled(module, rid);
        }
        Self {
            jit: RefCell::new(jit),
            module,
            counts: RefCell::new(FastMap::default()),
            loop_counts: RefCell::new(FastMap::default()),
            osr_requests: RefCell::new(Vec::new()),
            osr_snapshots: RefCell::new(Vec::new()),
            osr_counts: RefCell::new(FastMap::default()),
            osr_loops: RefCell::new(FastMap::default()),
            osr_transfers: std::cell::Cell::new(0),
            threshold,
            method_trace: std::env::var_os("ZUN_JIT_TRACE")
                .filter(|v| !v.is_empty() && v != "0")
                .map(|_| MethodTrace {
                    reasons: RefCell::new(None),
                    reported: RefCell::new(Default::default()),
                }),
        }
    }

    /// Number of live loop-OSR transfers that completed successfully.
    pub fn osr_transfers(&self) -> u64 {
        self.osr_transfers.get()
    }

    /// Return the number of interpreted backedges observed at a loop header.
    pub fn loop_count(&self, method_rid: u32, target_pc: usize) -> u64 {
        self.loop_counts
            .borrow()
            .get(&(method_rid, target_pc))
            .copied()
            .unwrap_or(0)
    }

    /// Return all observed backedges for one method, summed across headers.
    pub fn total_loop_backedges(&self, method_rid: u32) -> u64 {
        self.loop_counts
            .borrow()
            .iter()
            .filter(|((rid, _), _)| *rid == method_rid)
            .map(|(_, count)| *count)
            .sum()
    }

    /// Whether a loop header has crossed the same hotness threshold used for
    /// lazy method compilation. This is the decision point an OSR backend can
    /// consume without reaching into the hook's counters.
    pub fn is_loop_hot(&self, method_rid: u32, target_pc: usize) -> bool {
        self.loop_count(method_rid, target_pc) >= u64::from(self.threshold.max(1))
    }

    /// Return the observed loop headers that are currently hot for a method.
    pub fn hot_loop_headers(&self, method_rid: u32) -> Vec<usize> {
        self.loop_counts
            .borrow()
            .iter()
            .filter_map(|(&(rid, target), &count)| {
                (rid == method_rid && count >= u64::from(self.threshold.max(1))).then_some(target)
            })
            .collect()
    }

    /// Drain unique loop-boundary requests that crossed the OSR threshold.
    /// The active frame continues in Tier 0 until frame transfer is available.
    pub fn take_osr_requests(&self) -> Vec<OsrRequest> {
        self.osr_requests.borrow_mut().drain(..).collect()
    }

    /// Drain the latest captured Tier 0 state for hot loop boundaries.
    pub fn take_osr_snapshots(&self) -> Vec<OsrSnapshot> {
        self.osr_snapshots.borrow_mut().drain(..).collect()
    }

    /// Drain only snapshots that satisfy the OSR frame-map contract. Invalid
    /// snapshots are discarded rather than handed to a future frame-transfer
    /// bridge, so a partial compiler can never jump from an ambiguous state.
    pub fn take_valid_osr_snapshots(&self) -> Vec<OsrSnapshot> {
        let snapshots: Vec<_> = self.osr_snapshots.borrow_mut().drain(..).collect();
        snapshots
            .into_iter()
            .filter(|snapshot| self.is_valid_osr_snapshot(snapshot))
            .collect()
    }

    /// Rewrite managed references retained by pending OSR snapshots after a
    /// compacting collection. The coordinator must call this while execution
    /// is stopped and before consuming a snapshot for frame replacement.
    pub fn rewrite_osr_snapshot_roots(&self, relocation: &zun_gc::RelocationMap) -> usize {
        let mut rewritten = 0;
        let mut snapshots = self.osr_snapshots.borrow_mut();
        for snapshot in snapshots.iter_mut() {
            for value in snapshot.stack.iter_mut().chain(snapshot.locals.iter_mut()) {
                match value {
                    Value::Object(object) => {
                        let relocated = relocation.relocate(*object);
                        if relocated.addr() != object.addr() {
                            *object = relocated;
                            rewritten += 1;
                        }
                    }
                    Value::Function(handle) => {
                        if let Some(environment) = handle.environment() {
                            let relocated = relocation.relocate_address(environment);
                            if relocated != environment {
                                *handle = handle.relocate_environment(Some(relocated));
                                rewritten += 1;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        rewritten
    }

    /// Check that a captured snapshot can be mapped back to the method's IL
    /// body before an OSR backend attempts frame replacement.
    pub fn is_valid_osr_snapshot(&self, snapshot: &OsrSnapshot) -> bool {
        // The .NET OSR contract transfers at an IL stack-empty backedge. A
        // non-empty evaluation stack has no stable mapping into the compiled
        // entry state, so it must remain on Tier 0 until a later boundary.
        if snapshot.method_rid == 0
            || snapshot.target_pc > snapshot.pc
            || !snapshot.stack.is_empty()
        {
            return false;
        }
        let Some(method) = self
            .module
            .tables
            .method_defs
            .get(snapshot.method_rid as usize - 1)
        else {
            return false;
        };
        let Ok(body) = zun_module::read_body(&self.module.code, method.body_offset) else {
            return false;
        };
        // Handler entry/exit state is owned by the EH dispatcher, not by the
        // ordinary OSR frame map. The .NET tiering contract therefore keeps
        // patchpoints out of protected and handler intervals.
        if body.handlers.iter().any(|handler| {
            let in_try =
                |pc: usize| (handler.try_start as usize..handler.try_end as usize).contains(&pc);
            let in_handler = |pc: usize| {
                (handler.handler_start as usize..handler.handler_end as usize).contains(&pc)
            };
            in_try(snapshot.target_pc)
                || in_try(snapshot.pc)
                || in_handler(snapshot.target_pc)
                || in_handler(snapshot.pc)
        }) {
            return false;
        }
        if snapshot.locals.len() != body.local_count as usize {
            return false;
        }
        let Ok(instrs) = zun_il::decode_all(body.code) else {
            return false;
        };
        let mut offset = 0usize;
        let mut boundaries = std::collections::HashSet::new();
        let mut backedge_targets = std::collections::HashSet::new();
        for instr in instrs {
            boundaries.insert(offset);
            let end = offset + instr.encoded_len();
            if let zun_il::Operand::Branch(displacement) = instr.operand {
                let target = end as i64 + i64::from(displacement);
                if target >= 0 && (target as usize) < offset {
                    backedge_targets.insert(target as usize);
                }
            }
            offset = end;
        }
        boundaries.insert(offset);
        boundaries.contains(&snapshot.target_pc)
            && boundaries.contains(&snapshot.pc)
            && backedge_targets.contains(&snapshot.target_pc)
    }

    /// Whether the IL byte range `[start, end)` of `method_rid` allocates
    /// (`NewObj`/`NewArray`) — such loops regress under OSR, so they stay
    /// interpreted.
    fn region_allocates(&self, method_rid: u32, start: usize, end: usize) -> bool {
        let Some(method) = self.module.tables.method_defs.get(method_rid as usize - 1) else {
            return false;
        };
        let Ok(body) = zun_module::read_body(&self.module.code, method.body_offset) else {
            return false;
        };
        let Ok(instrs) = zun_il::decode_all(body.code) else {
            return false;
        };
        let mut offset = 0usize;
        for instr in &instrs {
            if offset >= start
                && offset < end
                && matches!(
                    instr.opcode,
                    zun_il::Opcode::NewObj | zun_il::Opcode::NewArray
                )
            {
                return true;
            }
            offset += instr.encoded_len();
        }
        false
    }

    /// Run the conservative loop-OSR gate and compile the entry. Any failure
    /// yields `Rejected`, which is cached so it is never retried.
    /// `ZUN_JIT_TRACE=1`: once a method that is not JIT-eligible has been called
    /// `threshold` times, say why (the first reason `eligible::analyze` found).
    fn trace_method_rejection(&self, method_rid: u32) {
        let Some(trace) = &self.method_trace else {
            return;
        };
        let count = {
            let mut counts = self.counts.borrow_mut();
            let c = counts.entry(method_rid).or_insert(0);
            *c += 1;
            *c
        };
        if count != self.threshold.max(1) || !trace.reported.borrow_mut().insert(method_rid) {
            return;
        }
        // An eligible method whose translation failed is not "not eligible": say what
        // the translator or the Cranelift verifier reported.
        let translation_failure = {
            let jit = self.jit.borrow();
            jit.is_failed(method_rid)
                .then(|| jit.failure_detail(method_rid).unwrap_or("unknown").to_string())
        };
        let mut reasons = trace.reasons.borrow_mut();
        let reasons = reasons.get_or_insert_with(|| zun_codegen::method_rejections(self.module, true, true));
        let name = self
            .module
            .tables
            .method_defs
            .get(method_rid as usize - 1)
            .map(|m| self.module.strings.get(m.name).to_string())
            .unwrap_or_default();
        let why = match (&translation_failure, reasons.get(&method_rid)) {
            (Some(detail), _) => format!("translation failed: {detail}"),
            (None, Some(reason)) => reason.clone(),
            (None, None) => "not eligible".to_string(),
        };
        eprintln!("[jit] method {name} stays interpreted ({count} calls): {why}");
    }

    /// `ZUN_JIT_TRACE=1`: say on stderr why a hot loop was kept interpreted.
    /// `late` is the reason the build itself found, which the checks below cannot
    /// recover: the translator's own error, or the local kind that does not pack.
    fn trace_osr_rejection(&self, method_rid: u32, header_pc: usize, late: Option<String>) {
        if std::env::var_os("ZUN_JIT_TRACE").is_none_or(|v| v.is_empty() || v == "0") {
            return;
        }
        let name = self
            .module
            .tables
            .method_defs
            .get(method_rid as usize - 1)
            .map(|m| self.module.strings.get(m.name).to_string())
            .unwrap_or_default();
        let reason = if !self.is_osr_patchpoint_allowed(method_rid, header_pc) {
            "patchpoint not allowed here".to_string()
        } else if let Some(why) =
            zun_codegen::loop_region_rejection(self.module, method_rid, header_pc)
        {
            why
        } else if zun_codegen::loop_region(self.module, method_rid, header_pc)
            .is_some_and(|(start, end)| self.region_allocates(method_rid, start, end))
        {
            "loop allocates (NewObj/NewArray)".to_string()
        } else if let Some(late) = late {
            late
        } else {
            // Every known cause is reported above, so this means a new one.
            "rejected by the OSR build for an unreported reason".to_string()
        };
        eprintln!("[jit] loop {name}@{header_pc:#06x} stays interpreted: {reason}");
    }

    fn build_osr_loop(&self, method_rid: u32, header_pc: usize) -> OsrLoop {
        let mut late = None;
        let built = self.build_osr_loop_untraced(method_rid, header_pc, &mut late);
        if matches!(built, OsrLoop::Rejected) && method_rid != 0 {
            self.trace_osr_rejection(method_rid, header_pc, late);
        }
        built
    }

    /// `late` carries out the reason a rejection found here, for the trace: the
    /// checks `trace_osr_rejection` can re-run do not cover the translator's own
    /// error or an unpackable local kind, and reporting those two as one
    /// ambiguous sentence hid a real cause behind a guess.
    fn build_osr_loop_untraced(
        &self,
        method_rid: u32,
        header_pc: usize,
        late: &mut Option<String>,
    ) -> OsrLoop {
        let Some((start, end)) = zun_codegen::loop_region(self.module, method_rid, header_pc)
        else {
            return OsrLoop::Rejected;
        };
        if method_rid == 0
            || !self.is_osr_patchpoint_allowed(method_rid, header_pc)
            || !zun_codegen::loop_region_eligible(self.module, method_rid, header_pc)
        {
            return OsrLoop::Rejected;
        }
        // A loop that allocates every iteration (NewObj/NewArray) is not a win
        // under OSR: the native nursery fills and collects as often as the
        // interpreter would, and the evacuating native collection is pricier, so
        // the transfer can regress. Keep such loops interpreted.
        if self.region_allocates(method_rid, start, end) {
            return OsrLoop::Rejected;
        }
        let mut jit = self.jit.borrow_mut();
        let id = match jit.ensure_osr_loop_compiled(self.module, method_rid, header_pc) {
            Ok(id) => id,
            Err(error) => {
                *late = Some(match error {
                    zun_codegen::JitError::Compile { detail, .. } => {
                        format!("OSR translation failed: {detail}")
                    }
                    other => format!("OSR translation failed: {other:?}"),
                });
                return OsrLoop::Rejected;
            }
        };
        let Some(kinds) = jit.osr_param_kinds(id) else {
            *late = Some("the compiled OSR entry reports no local kinds".to_string());
            return OsrLoop::Rejected;
        };
        // Scalars, managed objects/arrays and strings. Input objects are rooted by
        // `call_osr_loop_packed`, and the loop frame's stack maps cover
        // allocations inside the loop. A string local is a handle: the packed
        // buffers are scanned conservatively and the loop's frames are on the
        // native stack, so the string sweep keeps it alive (it used to stay
        // interpreted because every string result leaked a table entry).
        // Functions stay interpreted: a closure does not fit one packed word.
        if let Some(unpackable) = kinds.iter().find(|k| {
            !matches!(
                k,
                JitKind::Num(_)
                    | JitKind::Bool
                    | JitKind::Object
                    | JitKind::Array
                    | JitKind::String
                    | JitKind::Other
            )
        }) {
            *late = Some(format!("a local is of kind {unpackable:?}, which does not pack"));
            return OsrLoop::Rejected;
        }
        OsrLoop::Ready(id, kinds.to_vec())
    }

    fn is_osr_patchpoint_allowed(&self, method_rid: u32, target_pc: usize) -> bool {
        if method_rid == 0 {
            return false;
        }
        let Some(method) = self.module.tables.method_defs.get(method_rid as usize - 1) else {
            return false;
        };
        let Ok(body) = zun_module::read_body(&self.module.code, method.body_offset) else {
            return false;
        };
        !body.handlers.iter().any(|handler| {
            (handler.try_start as usize..handler.try_end as usize).contains(&target_pc)
                || (handler.handler_start as usize..handler.handler_end as usize)
                    .contains(&target_pc)
        })
    }
}

fn method_contains_backedge(module: &Module, method_rid: u32) -> bool {
    let Some(method) = module.tables.method_defs.get(method_rid as usize - 1) else {
        return false;
    };
    let Ok(body) = zun_module::read_body(&module.code, method.body_offset) else {
        return false;
    };
    let Ok(instrs) = zun_il::decode_all(body.code) else {
        return false;
    };
    let mut offset = 0usize;
    for instr in instrs {
        let end = offset + instr.encoded_len();
        if let zun_il::Operand::Branch(displacement) = instr.operand {
            let target = end as i64 + i64::from(displacement);
            if target >= 0 && (target as usize) < offset {
                return true;
            }
        }
        offset = end;
    }
    false
}

impl CallHook for JitHook<'_> {
    fn rewrite_managed_roots(&self, relocation: &zun_gc::RelocationMap) {
        self.rewrite_osr_snapshot_roots(relocation);
    }

    fn take_pending_fault(&self) -> Option<zun_interp::RunError> {
        crate::jit_bridge::take_pending_fault()
    }

    fn take_pending_exception(&self) -> Option<Value> {
        // A bridged callee that threw left its object handle here; the JIT frame
        // propagated out, and the interpreter now resumes throwing it.
        crate::jit_bridge::take_pending_exception()
            .map(|handle| Value::Object(unsafe { zun_gc::Obj::from_addr(handle as *mut u64) }))
    }

    fn append_string_roots(&self, out: &mut Vec<u32>) {
        // A snapshot is a copy of interpreter values, which can carry a handle.
        // `try_borrow`: a sweep taken while a snapshot is being pushed cannot
        // vouch for it, and the push itself interns nothing.
        if let Ok(snapshots) = self.osr_snapshots.try_borrow() {
            for snapshot in snapshots.iter() {
                for value in snapshot.stack.iter().chain(snapshot.locals.iter()) {
                    if let Value::Any(any) = value {
                        if let Some(handle) = any.as_string() {
                            out.push(handle);
                        }
                    }
                }
            }
        }
    }

    fn append_roots(&self, roots: &mut Vec<zun_gc::Obj>) {
        let snapshots = self.osr_snapshots.borrow();
        for snapshot in snapshots.iter() {
            for value in snapshot.stack.iter().chain(snapshot.locals.iter()) {
                match value {
                    Value::Object(object) => roots.push(*object),
                    Value::Function(handle) => {
                        if let Some(address) = handle.environment() {
                            roots.push(unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn try_call(&self, method_rid: u32, args: &[Value]) -> Option<Value> {
        // Ineligible methods never go to the JIT.
        if !self.jit.borrow().is_compiled(method_rid) {
            if self.method_trace.is_some() {
                self.trace_method_rejection(method_rid);
            }
            return None;
        }

        // Already-compiled methods always run native; otherwise count and wait
        // until the method is hot before paying to compile it.
        let defined = self.jit.borrow().is_defined(method_rid);
        if !defined {
            let count = {
                let mut counts = self.counts.borrow_mut();
                let c = counts.entry(method_rid).or_insert(0);
                *c += 1;
                *c
            };
            if count < self.threshold {
                return None; // stay interpreted while cold
            }
            let compiled = self
                .jit
                .borrow_mut()
                .ensure_compiled(self.module, method_rid);
            if let Err(error) = compiled {
                if self.method_trace.is_some() {
                    let detail = match error {
                        zun_codegen::JitError::Compile { detail, .. } => detail,
                        other => format!("{other:?}"),
                    };
                    let name = self
                        .module
                        .tables
                        .method_defs
                        .get(method_rid as usize - 1)
                        .map(|m| self.module.strings.get(m.name).to_string())
                        .unwrap_or_default();
                    eprintln!(
                        "[jit] method {name} stays interpreted ({count} calls): translation failed: {detail}"
                    );
                }
                return None;
            }
        }

        let jit = self.jit.borrow();
        let kinds = jit.param_kinds(method_rid)?;
        if kinds.len() != args.len() {
            return None;
        }
        let native_roots: Vec<zun_gc::Obj> = args
            .iter()
            .filter_map(|arg| match arg {
                Value::Object(obj) => Some(*obj),
                _ => None,
            })
            .collect();
        // Keep object arguments visible if a future native safepoint requests
        // collection while this JIT frame is active.
        let _roots = zun_gc::RootArray::from_objects(native_roots);
        let heap = zun_gc::current_heap_ptr()?;
        // An argument whose shape does not fit its packed kind stays on Tier 0,
        // where the interpreter does the right thing. `pack_value` reads the
        // operand through `as_number`/`as_int`/`as_object`, which **abort the
        // engine** on a mismatch -- and only once the method has warmed up, so
        // the same call behaved the first time and killed the process later.
        // The interpreter is the always-correct fallback and the two tiers must
        // agree, so this declines on the *representation*, not on a list of
        // offending values: the earlier version named only `null`/`undefined`
        // and a `Str` passed to a numeric parameter still aborted.
        if args.iter().zip(kinds).any(|(v, &k)| !packs_into(v, k)) {
            return None;
        }
        let packed = pack_words(args, kinds, unsafe { &mut *heap });
        let return_kind = jit.return_kind(method_rid);
        // An `any` argument or result takes the carrier entry points: the words
        // are the (tag, payload) pairs, and a result comes back as a carrier.
        if return_kind == Some(JitKind::Other) {
            let carrier = unsafe {
                jit.call_packed_any_with_heap(method_rid, &packed, &mut *heap).ok()?
            };
            let (tag, payload) = carrier.raw_words();
            return Some(unpack_any(tag, payload, unsafe { &*heap }));
        }
        let result = unsafe {
            if kinds.contains(&JitKind::Other) {
                jit.call_packed_with_any_args_with_heap(method_rid, &packed, &mut *heap)
                    .ok()?
            } else {
                jit.call_packed_with_heap(method_rid, &packed, &mut *heap)
                    .ok()?
            }
        };
        Some(unpack_value(result, return_kind, unsafe { &*heap }))
    }

    /// Whether a previous attempt settled that this loop cannot run natively.
    fn osr_loop_declined(&self, method_rid: u32, header_pc: usize) -> bool {
        matches!(
            self.osr_loops.borrow().get(&(method_rid, header_pc)),
            Some(OsrLoop::Rejected)
        )
    }

    fn try_loop_osr(
        &self,
        method_rid: u32,
        header_pc: usize,
        locals: &mut [Value],
    ) -> Option<usize> {
        let key = (method_rid, header_pc);
        if matches!(self.osr_loops.borrow().get(&key), Some(OsrLoop::Rejected)) {
            return None;
        }
        if !self.osr_loops.borrow().contains_key(&key) {
            let count = {
                let mut counts = self.osr_counts.borrow_mut();
                let c = counts.entry(key).or_insert(0);
                *c += 1;
                *c
            };
            if count < u64::from(self.threshold.max(1)) {
                return None; // stay interpreted while cold
            }
            let verdict = self.build_osr_loop(method_rid, header_pc);
            self.osr_loops.borrow_mut().insert(key, verdict);
        }
        let loops = self.osr_loops.borrow();
        let Some(OsrLoop::Ready(id, kinds)) = loops.get(&key) else {
            return None;
        };
        if kinds.len() != locals.len() {
            return None;
        }
        // Refuse (without caching) if a local does not hold a value of its
        // declared scalar kind, e.g. a not-yet-initialized slot: unpacking it
        // back would silently change its type.
        if !locals.iter().zip(kinds).all(|(v, &k)| packs_into(v, k)) {
            return None;
        }
        let heap = zun_gc::current_heap_ptr()?;
        let packed = pack_words(locals, kinds, unsafe { &mut *heap });
        let mut out = vec![0u64; packed.len()];
        let jit = self.jit.borrow();
        let resume = match unsafe {
            jit.call_osr_loop_packed_with_heap(*id, &packed, &mut out, &mut *heap)
        } {
            Ok(resume) => resume,
            Err(_) => {
                drop(jit);
                drop(loops);
                self.osr_loops.borrow_mut().insert(key, OsrLoop::Rejected);
                return None;
            }
        };
        for (slot, value) in locals
            .iter_mut()
            .zip(unpack_words(&out, kinds, unsafe { &*heap }))
        {
            *slot = value;
        }
        self.osr_transfers.set(self.osr_transfers.get() + 1);
        Some(resume as usize)
    }

    fn on_backedge(&self, method_rid: u32, target_pc: usize) {
        let count = {
            let mut counts = self.loop_counts.borrow_mut();
            let count = counts.entry((method_rid, target_pc)).or_insert(0);
            *count += 1;
            *count
        };

        // A method that is not eligible, or whose translation failed, can do
        // neither of the two things below; most interpreted loops that never
        // go native end here after one lookup.
        if count >= u64::from(self.threshold.max(1)) && !self.jit.borrow().is_compiled(method_rid) {
            return;
        }

        // Compile eligible methods as soon as an interpreted loop proves that
        // they are hot. The current frame continues in Tier 0; a future OSR
        // bridge can consume the already-defined native body at this point.
        if count >= u64::from(self.threshold.max(1))
            && self.jit.borrow().is_compiled(method_rid)
            && !self.jit.borrow().is_defined(method_rid)
        {
            let _ = self
                .jit
                .borrow_mut()
                .ensure_compiled(self.module, method_rid);
        }

        if count >= u64::from(self.threshold.max(1))
            && self.jit.borrow().is_compiled(method_rid)
            && self.jit.borrow().is_defined(method_rid)
            && self.is_osr_patchpoint_allowed(method_rid, target_pc)
        {
            let mut requests = self.osr_requests.borrow_mut();
            if !requests
                .iter()
                .any(|request| request.method_rid == method_rid && request.target_pc == target_pc)
            {
                requests.push(OsrRequest {
                    method_rid,
                    target_pc,
                });
            }
        }
    }

    fn on_backedge_state(
        &self,
        method_rid: u32,
        target_pc: usize,
        pc: usize,
        stack: &[Value],
        locals: &[Value],
    ) {
        self.on_backedge(method_rid, target_pc);
        if self.jit.borrow().is_defined(method_rid)
            && self.is_loop_hot(method_rid, target_pc)
            && self.is_osr_patchpoint_allowed(method_rid, target_pc)
        {
            let mut snapshots = self.osr_snapshots.borrow_mut();
            snapshots.retain(|snapshot| {
                snapshot.method_rid != method_rid || snapshot.target_pc != target_pc
            });
            snapshots.push(OsrSnapshot {
                method_rid,
                target_pc,
                pc,
                stack: stack.to_vec(),
                locals: locals.to_vec(),
            });
        }
    }
}

/// Marshal a `Value` into a packed `u64` for parameter kind `k`.
/// Whether `value` can be packed into a JIT slot of this `kind` without
/// changing it.
///
/// One copy for both entry points. `try_call` had its own list of offending
/// values (`null`/`undefined`) and still aborted on a `Str` passed to a numeric
/// parameter, while `try_loop_osr` already asked the question the right way --
/// about the representation. The strict `NumKind` match is the OSR behaviour
/// and is kept: a value of the wrong numeric width would come back changed.
pub(crate) fn packs_into(value: &Value, kind: JitKind) -> bool {
    match (value, kind) {
        (Value::Bool(_), JitKind::Bool) => true,
        (Value::Str(_), JitKind::String) => true,
        (Value::Object(_) | Value::Null | Value::Void, JitKind::Object | JitKind::Array) => true,
        (Value::Float(_, n), JitKind::Num(m)) => {
            *n == m && matches!(m, NumKind::F64 | NumKind::F32)
        }
        (Value::Int(_, n), JitKind::Num(m)) => *n == m && !matches!(m, NumKind::F64 | NumKind::F32),
        // An `any` packs as its (tag, payload) words. A callable has no `Any`
        // representation and a string would be interned on every call (the table
        // is append-only), so neither is marshalled: the call stays on Tier 0.
        (Value::Function(_) | Value::Str(_), JitKind::Other) => false,
        (_, JitKind::Other) => true,
        (_, JitKind::Function) => true,
        _ => false,
    }
}

pub(crate) fn pack_value(v: &Value, k: JitKind, heap: &mut zun_gc::Heap) -> u64 {
    match k {
        JitKind::Num(NumKind::F64) => v.as_number().to_bits(),
        JitKind::Num(NumKind::F32) => (v.as_number() as f32).to_bits() as u64,
        JitKind::Bool => matches!(v, Value::Bool(true)) as u64,
        // `null` (and a missing value) is the zero handle: a nullable class reference.
        JitKind::Object | JitKind::Array if matches!(v, Value::Null | Value::Void) => 0,
        JitKind::Object | JitKind::Array => v.as_object().addr() as u64,
        JitKind::String => match v {
            Value::Str(value) => heap.intern_string(value.clone()) as u64,
            _ => 0,
        },
        JitKind::Num(_) => v.as_int() as u64,
        // A no-closure function value packs to its method rid; closures are not
        // marshaled here (they stay on Tier 0).
        JitKind::Function => match v {
            Value::Function(handle) if handle.environment().is_none() => {
                u64::from(handle.method_rid())
            }
            _ => 0,
        },
        // An `any` is two words; callers go through [`pack_words`].
        JitKind::Other => 0,
    }
}

/// Pack `value` as the two words of an `any` carrier: its tag and payload.
pub(crate) fn pack_any(value: &Value, heap: &mut zun_gc::Heap) -> (u64, u64) {
    let any = value.box_any(heap).unwrap_or_else(zun_core::Any::void);
    JitAnyAbi::from_any(any).raw_words()
}

/// As [`pack_any`], but a function value is wrapped in its function cell (a dynamic
/// object standing for it) instead of becoming `undefined`: a property read can
/// answer a callable, and Tier 0 carries it raw.
pub(crate) fn pack_any_cell(value: &Value, heap: &mut zun_gc::Heap) -> (u64, u64) {
    let any = value.box_any_cell(heap).unwrap_or_else(zun_core::Any::void);
    JitAnyAbi::from_any(any).raw_words()
}

/// Rebuild a value from the two words of an `any` carrier (the shape
/// `unbox.any` yields, which every interpreter operand accepts).
pub(crate) fn unpack_any(tag: u64, payload: u64, heap: &zun_gc::Heap) -> Value {
    match JitAnyAbi::from_raw_words(tag, payload).into_any() {
        Some(any) => Value::unbox_any(any, heap).unwrap_or(Value::Void),
        None => Value::Void,
    }
}

/// Pack `values` for `kinds` into the word buffer the entry shims read: one word
/// per scalar or reference, two (tag, payload) per `any`.
pub(crate) fn pack_words(values: &[Value], kinds: &[JitKind], heap: &mut zun_gc::Heap) -> Vec<u64> {
    let mut words = Vec::with_capacity(values.len() + 1);
    for (value, &kind) in values.iter().zip(kinds) {
        if kind == JitKind::Other {
            let (tag, payload) = pack_any(value, heap);
            words.push(tag);
            words.push(payload);
        } else {
            words.push(pack_value(value, kind, heap));
        }
    }
    words
}

/// Inverse of [`pack_words`].
pub(crate) fn unpack_words(words: &[u64], kinds: &[JitKind], heap: &zun_gc::Heap) -> Vec<Value> {
    let mut values = Vec::with_capacity(kinds.len());
    let mut cursor = 0usize;
    for &kind in kinds {
        if kind == JitKind::Other {
            let tag = words.get(cursor).copied().unwrap_or(0);
            let payload = words.get(cursor + 1).copied().unwrap_or(0);
            values.push(unpack_any(tag, payload, heap));
            cursor += 2;
        } else {
            let bits = words.get(cursor).copied().unwrap_or(0);
            values.push(unpack_value(bits, Some(kind), heap));
            cursor += 1;
        }
    }
    values
}

/// Unmarshal a packed `u64` result into a `Value` of the return kind.
pub(crate) fn unpack_value(bits: u64, ret: Option<JitKind>, heap: &zun_gc::Heap) -> Value {
    match ret {
        None => Value::Void,
        Some(JitKind::Bool) => Value::Bool(bits != 0),
        // A zero handle is `null`, never an object at address 0.
        Some(JitKind::Object) | Some(JitKind::Array) if bits == 0 => Value::Null,
        Some(JitKind::Object) | Some(JitKind::Array) => {
            Value::Object(unsafe { zun_gc::Obj::from_addr(bits as *mut u64) })
        }
        Some(JitKind::String) => heap
            .try_string(bits as u32)
            .cloned()
            .map(Value::Str)
            .unwrap_or(Value::Void),
        Some(JitKind::Num(NumKind::F64)) => Value::Float(f64::from_bits(bits), NumKind::F64),
        Some(JitKind::Num(NumKind::F32)) => {
            Value::Float(f32::from_bits(bits as u32) as f64, NumKind::F32)
        }
        Some(JitKind::Num(n)) => Value::Int(bits as i64, n),
        // A no-closure function value: reconstruct the handle from the rid.
        Some(JitKind::Function) => {
            Value::Function(zun_core::FunctionHandle::new(bits as u32, None))
        }
        Some(JitKind::Other) => Value::Void,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacting_rewrites_osr_object_and_closure_roots() {
        let module = zun_compiler::compile("function main(): int { return 1; }").unwrap();
        let module = crate::load(&module.write()).unwrap();
        let jit = Jit::new(&module).unwrap();
        let hook = JitHook::with_threshold(jit, &module, 1);
        let object = unsafe { zun_gc::Obj::from_addr(0x1000usize as *mut u64) };
        let closure = zun_core::FunctionHandle::new(1, Some(0x1000));
        hook.osr_snapshots.borrow_mut().push(OsrSnapshot {
            method_rid: 1,
            target_pc: 0,
            pc: 0,
            stack: vec![Value::Object(object)],
            locals: vec![Value::Function(closure)],
        });

        let mut relocation = zun_gc::RelocationMap::new();
        relocation.insert_addresses(0x1000, 0x2000);
        assert_eq!(hook.rewrite_osr_snapshot_roots(&relocation), 2);
        let snapshots = hook.take_osr_snapshots();
        assert_eq!(snapshots[0].stack[0].as_object().addr() as usize, 0x2000);
        let Value::Function(handle) = snapshots[0].locals[0] else {
            panic!("expected closure handle");
        };
        assert_eq!(handle.environment(), Some(0x2000));
    }
}
