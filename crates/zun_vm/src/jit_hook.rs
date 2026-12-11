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

/// Bridges the interpreter to a lazily-compiled [`Jit`].
pub struct JitHook<'a> {
    jit: RefCell<Jit>,
    module: &'a Module,
    counts: RefCell<FastMap<u32, u32>>,
    loop_counts: RefCell<FastMap<(u32, usize), u64>>,
    osr_requests: RefCell<Vec<OsrRequest>>,
    /// Hotness counters for live loop OSR, separate from `loop_counts`.
    osr_counts: RefCell<FastMap<(u32, usize), u64>>,
    /// Per-loop OSR state: a ready entry or a cached "no OSR here" verdict.
    osr_loops: RefCell<FastMap<(u32, usize), OsrLoop>>,
    osr_transfers: std::cell::Cell<u64>,
    /// Loop-OSR runs that ended in a deoptimisation (operand stack handed back).
    osr_deopts: std::cell::Cell<u64>,
    /// Per-loop `(transfers, deopts)`, keyed like `osr_loops`; the input of the
    /// ping-pong demotion policy ([`should_demote`]).
    osr_loop_stats: RefCell<FastMap<(u32, usize), OsrLoopStats>>,
    threshold: u32,
    /// `ZUN_JIT_TRACE` set: report hot methods that are not eligible (read once;
    /// `try_call` is on the call path). `None` when tracing is off.
    method_trace: Option<MethodTrace>,
    /// `(method_rid, header_pc, tag)` of the OSR declines already reported by
    /// [`JitHook::trace_osr_skip`], so a decline that is re-tested on every
    /// back-edge prints one line instead of one per iteration.
    osr_skips_reported: RefCell<std::collections::HashSet<(u32, usize, &'static str)>>,
}

/// State for explaining whole-method ineligibility under `ZUN_JIT_TRACE`.
struct MethodTrace {
    /// `zun_codegen::method_rejections`, computed lazily with the runtime config.
    reasons: RefCell<Option<HashMap<u32, String>>>,
    reported: RefCell<std::collections::HashSet<u32>>,
}

/// Per-loop OSR exit counts (see [`should_demote`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OsrLoopStats {
    /// Completed OSR runs of this loop, deopt exits included.
    pub transfers: u64,
    /// The subset of `transfers` that ended in a deoptimisation.
    pub deopts: u64,
}

/// One loop's counts and whether it has been demoted (observability).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OsrLoopReport {
    pub method_rid: u32,
    pub header_pc: usize,
    pub stats: OsrLoopStats,
    /// The loop was demoted to `Rejected` by the ping-pong policy.
    pub demoted: bool,
}

/// Minimum number of deopt exits a loop must have had before it can be demoted.
///
/// A deopt exit is a full OSR round trip (pack locals, enter native code, store
/// everything back, unpack, push the operand stack) that achieved nothing, so it is
/// strictly worse than never compiling the loop. `K` bounds that waste: a loop that
/// ping-pongs costs at most `K` round trips more than leaving it interpreted from the
/// start. It is also large enough that a genuinely rare guard failure is never judged
/// on one or two samples. The figure 8 is a starting point chosen for that bound; it
/// is not measured.
///
/// Worst case after demotion support: today's behaviour (interpreted loop) plus `K`
/// wasted round trips.
pub const DEOPT_DEMOTION_MIN_DEOPTS: u64 = 8;

/// The ping-pong policy: demote only when the loop has deopted at least
/// [`DEOPT_DEMOTION_MIN_DEOPTS`] times AND deopts are at least half of its OSR
/// transfers. A ratio, not an absolute count, so a loop that deopts once in a million
/// entries (the mechanism working as intended) is never demoted.
pub fn should_demote(stats: OsrLoopStats) -> bool {
    stats.deopts >= DEOPT_DEMOTION_MIN_DEOPTS && stats.deopts.saturating_mul(2) >= stats.transfers
}

/// Cached result of the loop-OSR gate for one `(method, header)`.
enum OsrLoop {
    /// The entry, its local kinds, the out buffer size in words, and its deopt-site
    /// table (cached here because the `jit` borrow is not held between calls).
    Ready(
        zun_codegen::OsrEntryId,
        Vec<JitKind>,
        usize,
        Vec<zun_codegen::OsrDeoptSite>,
    ),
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
            osr_counts: RefCell::new(FastMap::default()),
            osr_loops: RefCell::new(FastMap::default()),
            osr_transfers: std::cell::Cell::new(0),
            osr_deopts: std::cell::Cell::new(0),
            osr_loop_stats: RefCell::new(FastMap::default()),
            threshold,
            method_trace: std::env::var_os("ZUN_JIT_TRACE")
                .filter(|v| !v.is_empty() && v != "0")
                .map(|_| MethodTrace {
                    reasons: RefCell::new(None),
                    reported: RefCell::new(Default::default()),
                }),
            osr_skips_reported: RefCell::new(Default::default()),
        }
    }

    /// Per-loop OSR counts and demotion state, for every loop that completed at least
    /// one OSR run (observability; order unspecified).
    pub fn osr_loop_report(&self) -> Vec<OsrLoopReport> {
        let loops = self.osr_loops.borrow();
        self.osr_loop_stats
            .borrow()
            .iter()
            .map(|(&(method_rid, header_pc), &stats)| OsrLoopReport {
                method_rid,
                header_pc,
                stats,
                demoted: matches!(loops.get(&(method_rid, header_pc)), Some(OsrLoop::Rejected)),
            })
            .collect()
    }

    /// Number of live loop-OSR transfers that completed successfully.
    pub fn osr_transfers(&self) -> u64 {
        self.osr_transfers.get()
    }

    /// Number of live loop-OSR runs that ended in a deoptimisation (the native code
    /// handed back an operand stack for Tier 0 to continue from).
    pub fn osr_deopts(&self) -> u64 {
        self.osr_deopts.get()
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

    /// `ZUN_JIT_TRACE=1`: say on stderr why an **already built** OSR entry was
    /// not entered on this back-edge.
    ///
    /// These declines used to print nothing, which made silence ambiguous: a
    /// loop that is compiled and a loop that is refused on every single
    /// back-edge both produced no output, and `bench/README.md` read the silence
    /// as "compiled". Measured over `../rts/bench/analytic.ts`, **20 loops**
    /// were in the second state and said nothing about it; 13 of those hold an
    /// `Any` in a local the compiled entry declares `Object`.
    ///
    /// The prefix is `[jit] osr-skip`, deliberately distinct from the
    /// `[jit] loop` lines that `build_osr_loop` emits, because the JIT census
    /// counts `[jit] loop` lines and a shared prefix would change its baseline.
    /// `what` is a stable short tag: the message is printed once per
    /// (method, header, tag), so a per-back-edge decline reports once rather
    /// than once per iteration.
    fn trace_osr_skip(&self, method_rid: u32, header_pc: usize, what: &'static str, why: &str) {
        self.trace_osr_note("osr-skip", method_rid, header_pc, what, why);
    }

    /// One deduplicated `[jit] <prefix> <name>@<pc>: <why>` line.
    fn trace_osr_note(
        &self,
        prefix: &str,
        method_rid: u32,
        header_pc: usize,
        what: &'static str,
        why: &str,
    ) {
        if std::env::var_os("ZUN_JIT_TRACE").is_none_or(|v| v.is_empty() || v == "0") {
            return;
        }
        if !self
            .osr_skips_reported
            .borrow_mut()
            .insert((method_rid, header_pc, what))
        {
            return;
        }
        let name = self
            .module
            .tables
            .method_defs
            .get((method_rid as usize).wrapping_sub(1))
            .map(|m| self.module.strings.get(m.name).to_string())
            .unwrap_or_else(|| "<module>".to_string());
        eprintln!("[jit] {prefix} {name}@{header_pc:#06x}: {why}");
    }

    /// `ZUN_JIT_TRACE=1`: say, once per loop, that OSR actually ran it natively.
    ///
    /// The positive half of the same problem. With only declines reported,
    /// silence meant either "compiled" or "nothing ever asked", and both the
    /// benchmark notes and an audit read it as the former. A loop that reached
    /// native code now says so, so the three states are distinguishable from
    /// the trace alone. Prefix `[jit] osr-enter`: distinct from `[jit] loop`,
    /// which the JIT census counts.
    fn trace_osr_entered(&self, method_rid: u32, header_pc: usize) {
        self.trace_osr_note(
            "osr-enter",
            method_rid,
            header_pc,
            "entered",
            "entered natively via OSR",
        );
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
        let kinds = kinds.to_vec();
        let (Some(out_words), Some(sites)) = (jit.osr_out_words(id), jit.osr_deopt_sites(id)) else {
            *late = Some("the compiled OSR entry reports no out buffer size".to_string());
            return OsrLoop::Rejected;
        };
        OsrLoop::Ready(id, kinds, out_words, sites.to_vec())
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
    fn take_pending_fault(&self) -> Option<zun_interp::RunError> {
        crate::jit_bridge::take_pending_fault()
    }

    fn take_pending_exception(&self) -> Option<Value> {
        // A bridged callee that threw left its object handle here; the JIT frame
        // propagated out, and the interpreter now resumes throwing it.
        crate::jit_bridge::take_pending_exception()
            .map(|handle| Value::Object(unsafe { zun_gc::Obj::from_addr(handle as *mut u64) }))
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
        stack: &mut Vec<Value>,
    ) -> Option<usize> {
        let key = (method_rid, header_pc);
        if matches!(self.osr_loops.borrow().get(&key), Some(OsrLoop::Rejected)) {
            // Deliberately silent: the verdict was reported when it was reached,
            // and this arm runs once per back-edge for the rest of the program.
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
                return None; // stay interpreted while cold: not a decline
            }
            let verdict = self.build_osr_loop(method_rid, header_pc);
            self.osr_loops.borrow_mut().insert(key, verdict);
        }
        let loops = self.osr_loops.borrow();
        let Some(OsrLoop::Ready(id, kinds, out_words, sites)) = loops.get(&key) else {
            // `build_osr_loop` reports a `Rejected` verdict itself, except for the
            // module top level, which it suppresses. Say that one here.
            if method_rid == 0 {
                self.trace_osr_skip(
                    method_rid,
                    header_pc,
                    "no-patchpoint",
                    "the module top level has no OSR patchpoint",
                );
            }
            return None;
        };
        if kinds.len() != locals.len() {
            self.trace_osr_skip(
                method_rid,
                header_pc,
                "local-count",
                &format!(
                    "the compiled OSR entry declares {} locals, the frame has {}",
                    kinds.len(),
                    locals.len()
                ),
            );
            return None;
        }
        // Refuse (without caching) if a local does not hold a value of its
        // declared scalar kind, e.g. a not-yet-initialized slot: unpacking it
        // back would silently change its type.
        if let Some((slot, (value, &kind))) = locals
            .iter()
            .zip(kinds)
            .enumerate()
            .find(|(_, (v, &k))| !packs_into(v, k))
        {
            // Not cached, so this is re-tested on every back-edge: the loop keeps
            // paying the OSR entry check and never runs natively. The trace is
            // deduplicated per loop so it says so once instead of per iteration.
            self.trace_osr_skip(
                method_rid,
                header_pc,
                "local-kind",
                &format!(
                    "local {slot} holds {} but the compiled entry declares {kind:?} \
                     (re-tested on every back-edge, not cached)",
                    value_shape(value)
                ),
            );
            return None;
        }
        let Some(heap) = zun_gc::current_heap_ptr() else {
            self.trace_osr_skip(
                method_rid,
                header_pc,
                "no-heap",
                "no current heap is installed for this thread",
            );
            return None;
        };
        let packed = pack_words(locals, kinds, unsafe { &mut *heap });
        // Locals, then room for the largest deopt-site operand stack.
        let mut out = vec![0u64; *out_words];
        let jit = self.jit.borrow();
        let resume = match unsafe {
            jit.call_osr_loop_packed_with_heap(*id, &packed, &mut out, &mut *heap)
        } {
            Ok(resume) => resume,
            Err(error) => {
                drop(jit);
                drop(loops);
                self.osr_loops.borrow_mut().insert(key, OsrLoop::Rejected);
                self.trace_osr_skip(
                    method_rid,
                    header_pc,
                    "entry-failed",
                    &format!("the compiled OSR entry could not be called: {error:?}"),
                );
                return None;
            }
        };
        // Unpack with NO managed allocation in between: the out buffer is a plain
        // stack slot that is in no stack map, so its words go stale after a
        // collection that moves. `unpack_words` / `unpack_value` only read the heap.
        let local_words = packed.len();
        for (slot, value) in locals
            .iter_mut()
            .zip(unpack_words(&out[..local_words], kinds, unsafe { &*heap }))
        {
            *slot = value;
        }
        if resume != zun_codegen::OSR_THROW {
            if let Some(site_stack) = zun_codegen::OsrDeoptSite::stack_at(sites, resume) {
                // A deopt: the operand stack for `resume` follows the locals. The
                // interpreter's stack is empty on entry (its contract).
                debug_assert!(stack.is_empty(), "loop OSR entered with a non-empty stack");
                // Pushed only now, after the native call returned: while the frame
                // is parked its stack is not among the roots handed to a nested
                // collection, so growing it any earlier would leave it unrooted.
                let heap = unsafe { &*heap };
                let mut cursor = local_words;
                for &kind in site_stack {
                    if kind == JitKind::Other {
                        stack.push(unpack_any_operand(out[cursor], out[cursor + 1]));
                        cursor += 2;
                    } else {
                        stack.push(unpack_value(out[cursor], Some(kind), heap));
                        cursor += 1;
                    }
                }
                self.osr_deopts.set(self.osr_deopts.get() + 1);
            }
        }
        self.osr_transfers.set(self.osr_transfers.get() + 1);
        let deopted = resume != zun_codegen::OSR_THROW
            && zun_codegen::OsrDeoptSite::stack_at(sites, resume).is_some();
        drop(jit);
        drop(loops);
        let stats = {
            let mut all = self.osr_loop_stats.borrow_mut();
            let s = all.entry(key).or_default();
            s.transfers += 1;
            s.deopts += u64::from(deopted);
            *s
        };
        if deopted && should_demote(stats) {
            // Ping-pong: the same action as the rejection above. The loop stays
            // interpreted from here on.
            self.osr_loops.borrow_mut().insert(key, OsrLoop::Rejected);
            self.trace_osr_skip(
                method_rid,
                header_pc,
                "demoted",
                &format!(
                    "demoted after ping-pong: {} transfers, {} of them deopts",
                    stats.transfers, stats.deopts
                ),
            );
        }
        self.trace_osr_entered(method_rid, header_pc);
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

/// A value's representation, for the `osr-skip` trace: the variant name and the
/// numeric kind, never the payload (a trace must not print program data).
fn value_shape(value: &Value) -> String {
    match value {
        Value::Float(_, n) => format!("Float({n:?})"),
        Value::Int(_, n) => format!("Int({n:?})"),
        Value::Bool(_) => "Bool".to_string(),
        Value::Str(_) => "Str".to_string(),
        Value::Object(_) => "Object".to_string(),
        Value::Null => "Null".to_string(),
        Value::Void => "Void (uninitialized slot)".to_string(),
        other => ValueKindName(other).to_string(),
    }
}

/// `Display` for the variant name of a `Value` the match above does not list.
#[derive(Debug)]
struct ValueKindName<'a>(&'a Value);

impl std::fmt::Display for ValueKindName<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let debug = format!("{:?}", self.0);
        let name = debug.split(['(', ' ', '{']).next().unwrap_or("?");
        f.write_str(name)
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

/// Pack a builtin's result as the two words of an `any` carrier, by inspecting
/// the value the native actually produced and never its declared return type
/// (which the registry gets wrong for some natives): a value that already is a
/// carrier is not boxed a second time, anything else (a raw primitive,
/// `undefined`, `null`, an object, a function) is boxed once.
///
/// A string goes through the sweep-aware intern the compiled string helpers use,
/// so a loop that keeps producing strings through a builtin does not grow the
/// intern table without bound. Nothing may collect between the native returning
/// and the caller storing these words.
pub(crate) fn pack_builtin_result(value: &Value, heap: &mut zun_gc::Heap) -> (u64, u64) {
    match value {
        Value::Str(text) => JitAnyAbi::from_any(zun_core::Any::string(
            heap.intern_string_for_compiled(text.clone()),
        ))
        .raw_words(),
        other => pack_any_cell(other, heap),
    }
}

/// Rebuild the interpreter value an `any` *operand* of a builtin held: the
/// carrier itself, as the interpreter's stack holds a boxed value (every
/// `ldloc` of an `any` local pushes `Value::Any`), so the native sees the same
/// argument in both tiers. An invalid carrier reads as `undefined`.
pub(crate) fn unpack_any_operand(tag: u64, payload: u64) -> Value {
    match JitAnyAbi::from_raw_words(tag, payload).into_any() {
        Some(any) => Value::Any(any),
        None => Value::Void,
    }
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
mod demotion_policy_tests {
    use super::*;

    fn stats(transfers: u64, deopts: u64) -> OsrLoopStats {
        OsrLoopStats { transfers, deopts }
    }

    #[test]
    fn a_cold_loop_is_never_judged_on_few_samples() {
        assert!(!should_demote(stats(7, 7)));
        assert!(should_demote(stats(8, 8)));
    }

    #[test]
    fn a_rare_deopt_in_a_busy_loop_is_never_demoted() {
        assert!(!should_demote(stats(1_000_000, 8)));
        assert!(!should_demote(stats(1_000_000, 499_999)));
        assert!(should_demote(stats(1_000_000, 500_000)));
    }
}
