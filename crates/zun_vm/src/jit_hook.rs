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
    /// Enter a defined method through its per-rid [`zun_codegen::FastEntry`]. Read
    /// once, here, so `ZUN_NO_FAST_JIT_ENTRY` (set to anything but empty or `0`)
    /// turns the whole fast entry off inside one binary for an A/B run.
    fast_entry: bool,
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
    /// Consecutive back-edges refused by the local-kind gate since the last
    /// successful transfer (see [`LOCAL_KIND_SKIP_LIMIT`]). Reset to 0 whenever
    /// the loop does enter natively, because a slot that only settles after a
    /// few iterations must not be judged on the iterations before it did.
    pub local_kind_skips: u64,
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

/// Consecutive local-kind refusals after which the loop is demoted to a cached
/// `Rejected` instead of being re-tested on every back-edge.
///
/// This is the sibling of [`DEOPT_DEMOTION_MIN_DEOPTS`], not a second use of it,
/// because the input has a different shape: a deopt is a *completed* native run,
/// so a ratio over transfers is meaningful, whereas a local-kind refusal never
/// completes anything and therefore never appears in `transfers`. A consecutive
/// run is the only ratio available.
///
/// The cost it bounds is real and was measured on `analytic.ts`: a refused
/// back-edge pays the whole OSR parking setup in `Interp::loop_backedge` before
/// being turned away, which made such a loop about **3x slower than plain
/// interpretation** — so these loops were not merely uncompiled, they were worse
/// than Tier 0. After demotion the worst case is Tier 0 plus `N` refusals.
///
/// `N` must still be above 1, because a representation can legitimately settle
/// after the first iterations (a slot assigned inside the loop body is `Void` on
/// the first back-edge and a number on the next), and demoting on the first
/// refusal would lose those loops permanently.
///
/// **The figure 8 is chosen, not measured**, like
/// [`DEOPT_DEMOTION_MIN_DEOPTS`]: it is the same order as that bound, and it is
/// large enough to outlast a loop whose locals settle in the first handful of
/// iterations.
pub const LOCAL_KIND_SKIP_LIMIT: u64 = 8;

/// The local-kind policy: demote once the gate has refused this many back-edges
/// in a row without a successful transfer in between.
pub fn should_reject_for_local_kinds(stats: OsrLoopStats) -> bool {
    stats.local_kind_skips >= LOCAL_KIND_SKIP_LIMIT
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
        /// Which locals the compiled region reads and writes, so the entry gate
        /// can tell an unobservable representation disagreement from a real one.
        zun_codegen::RegionLocalUse,
    ),
    Rejected,
}

/// A local slot admitted into an OSR entry although its interpreter
/// representation does not [`packs_into`] the kind the compiled entry declares.
///
/// **Both variants rest on the region provably not observing the difference**,
/// which is why each one carries its own region condition and why the original
/// value (not the compiled entry's idea of it) is put back on exit. Widening
/// either rule to a slot the region *does* observe is a miscompile, not a
/// relaxation: a hoisted `var` read inside the loop would then see `0` where
/// Tier 0 shows `undefined`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotRelax {
    /// The slot still holds `Void` (never assigned yet) and the region contains
    /// no `ldloc`/`stloc` for it at all. A zero word goes in — a void slot
    /// carries no pointer, so there is no GC hazard — and `Void` goes back on
    /// exit, so the slot is bit-for-bit what Tier 0 had.
    UnusedVoid,
    /// The slot holds an object-tagged `Any` where the entry declares a managed
    /// reference (`Object`/`Array`), and the region never *writes* the slot.
    ///
    /// Tier 0 and Tier 1 disagree only about the wrapper, never about the word:
    /// `Any::object(address)`'s payload *is* the managed heap address
    /// (`zun_core::any_value`), `pack_value` for `Object`/`Array` is
    /// `v.as_object().addr()`, and `Value::as_object` unwraps an object-tagged
    /// `Any` to `Obj::from_addr(payload)` — so the packed `u64` is literally the
    /// same. Rooting is the same mechanism too: `collect_native_roots` roots an
    /// `Object`-kinded word as `Obj::from_addr(word)`, and for an `any` carrier
    /// `append_managed_root` roots the payload of exactly the one managed tag
    /// (`AnyTag::MANAGED_REFERENCE == AnyTag::Object`) as the same `Obj`, into
    /// the same `RootArray`. Inside the compiled region the slot is an `Object`
    /// value and gets `declare_value_needs_stack_map` like any other, which does
    /// not depend on what the interpreter's wrapper was.
    ///
    /// Requiring the region not to write the slot is what makes the exit
    /// unambiguous: the out word is then the same object (relocated or not), so
    /// re-wrapping it in `Any::object` reproduces Tier 0's value exactly rather
    /// than guessing which wrapper a `stloc` would have left.
    UnwrittenAnyObject,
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
            fast_entry: std::env::var_os("ZUN_NO_FAST_JIT_ENTRY").is_none_or(|v| v.is_empty() || v == "0"),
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
        let mut further: Vec<String> = Vec::new();
        let reason = if !self.is_osr_loop_region_allowed(method_rid, header_pc) {
            "patchpoint not allowed here".to_string()
        } else if let Some((first, rest)) =
            zun_codegen::loop_region_rejections(self.module, method_rid, header_pc).split_first()
        {
            further = rest.to_vec();
            first.clone()
        } else if let Some(late) = late {
            late
        } else {
            // Every known cause is reported above, so this means a new one.
            "rejected by the OSR build for an unreported reason".to_string()
        };
        eprintln!("[jit] loop {name}@{header_pc:#06x} stays interpreted: {reason}");
        for also in further {
            eprintln!("[jit] loop-also {name}@{header_pc:#06x}: {also}");
        }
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
        // The region has to exist for the loop to be a candidate at all; its
        // bounds are the build's business from here.
        if zun_codegen::loop_region(self.module, method_rid, header_pc).is_none() {
            return OsrLoop::Rejected;
        }
        if method_rid == 0
            || !self.is_osr_loop_region_allowed(method_rid, header_pc)
            || !zun_codegen::loop_region_eligible(self.module, method_rid, header_pc)
        {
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
        let Some(region_locals) = jit.osr_region_locals(id).cloned() else {
            *late = Some("the compiled OSR entry reports no region local use".to_string());
            return OsrLoop::Rejected;
        };
        OsrLoop::Ready(id, kinds, out_words, sites.to_vec(), region_locals)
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

    /// The same question for a **loop region**, which is weaker.
    ///
    /// [`Self::is_osr_patchpoint_allowed`] refuses any header inside a `try`,
    /// which is the `try { for (…) … } catch` shape — common enough that it
    /// cost about 10x on a probe (828 ms against 83 for the same loop outside
    /// the `try`). A region does not need the header to be outside every
    /// handler; it needs every pc in the region to have the **same enclosing
    /// handlers as the header**, so that the pc the interpreter rethrows at
    /// routes the way the faulting pc would. A handler disjoint from the
    /// region gives that vacuously, and one enclosing the whole region gives
    /// it exactly. The translator checks the identical condition in
    /// `osr_region_info`, so eligibility and translation agree.
    ///
    /// A header inside a handler *body* stays refused: routing does not need
    /// that rule, but `finally` and rethrow state are not examined here.
    fn is_osr_loop_region_allowed(&self, method_rid: u32, header_pc: usize) -> bool {
        if method_rid == 0 {
            return false;
        }
        let Some((start, end)) = zun_codegen::loop_region(self.module, method_rid, header_pc)
        else {
            return false;
        };
        let Some(method) = self.module.tables.method_defs.get(method_rid as usize - 1) else {
            return false;
        };
        let Ok(body) = zun_module::read_body(&self.module.code, method.body_offset) else {
            return false;
        };
        body.handlers.iter().all(|handler| {
            let (ts, te) = (handler.try_start as usize, handler.try_end as usize);
            let disjoint = te <= start || ts >= end;
            let encloses = ts <= start && end <= te;
            (disjoint || encloses)
                && !(handler.handler_start as usize..handler.handler_end as usize)
                    .contains(&header_pc)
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

/// Words the fast entry packs into a stack buffer; a method with more falls back
/// to the general path.
const FAST_ARG_WORDS: usize = 16;

impl JitHook<'_> {
    /// The fast half of [`CallHook::try_call`] for a defined method.
    ///
    /// Answers exactly what the general path would for the same call: `None` is a
    /// decline (arity, representation, or an entry that failed), after which the
    /// interpreter runs the method itself.
    fn call_fast(
        &self,
        jit: &Jit,
        entry: &zun_codegen::FastEntry,
        args: &[Value],
    ) -> Option<Value> {
        if entry.param_kinds.len() != args.len() {
            return None;
        }
        // Same representation gate as the general path: an argument that does not
        // fit its packed kind stays on Tier 0 (see the comment there).
        if args
            .iter()
            .zip(entry.param_kinds.iter())
            .any(|(v, &k)| !packs_into(v, k))
        {
            return None;
        }
        let heap = zun_gc::current_heap_ptr()?;
        let mut words = [0u64; FAST_ARG_WORDS];
        pack_words_into(&mut words, args, &entry.param_kinds, unsafe { &mut *heap });
        let words = &words[..entry.arg_words];
        let result = unsafe { jit.call_fast(entry, words, &mut *heap) }.ok()?;
        Some(match result {
            zun_codegen::FastResult::Word(bits) => {
                unpack_value(bits, entry.returns, unsafe { &*heap })
            }
            zun_codegen::FastResult::Any(carrier) => {
                let (tag, payload) = carrier.raw_words();
                unpack_any(tag, payload, unsafe { &*heap })
            }
        })
    }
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
        // A method that already has finalized code is entered through its
        // per-rid record: no counter, no hash lookup, no signature clone. A
        // record exists only for a defined method (see `zun_codegen::FastEntry`),
        // so reaching it also answers `is_compiled` and `is_defined`.
        if self.fast_entry {
            let jit = self.jit.borrow();
            if let Some(entry) = jit
                .fast_entry(method_rid)
                .filter(|entry| entry.arg_words <= FAST_ARG_WORDS)
            {
                return self.call_fast(&jit, entry, args);
            }
        }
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
        // Pack into a stack buffer when the call fits one, as the fast path
        // does. `pack_words` returns a `Vec`, which was one Rust allocation on
        // every interpreter-to-JIT call that reached this path -- and this path
        // is reached whenever the method has no fast-entry record, so a
        // compiled callee called from an interpreted loop paid it per call.
        let word_count = args.len() + kinds.iter().filter(|&&k| k == JitKind::Other).count();
        let mut inline = [0u64; FAST_ARG_WORDS];
        let mut spilled;
        let packed: &[u64] = if word_count <= FAST_ARG_WORDS {
            pack_words_into(&mut inline[..word_count], args, kinds, unsafe { &mut *heap });
            &inline[..word_count]
        } else {
            spilled = pack_words(args, kinds, unsafe { &mut *heap });
            &mut spilled
        };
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
        let Some(OsrLoop::Ready(id, kinds, out_words, sites, region_locals)) = loops.get(&key)
        else {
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
        // Refuse if a local does not hold a value of its declared scalar kind:
        // unpacking it back would silently change its type. A slot the compiled
        // region provably cannot observe is admitted instead, under one of the
        // [`SlotRelax`] rules, and restored on exit.
        let mut relaxed: Vec<(usize, SlotRelax)> = Vec::new();
        let mut mismatch: Option<(usize, String, JitKind)> = None;
        for (slot, (value, &kind)) in locals.iter().zip(kinds).enumerate() {
            if packs_into(value, kind) {
                continue;
            }
            match slot_relaxation(value, kind, slot, region_locals) {
                Some(relax) => relaxed.push((slot, relax)),
                None => {
                    mismatch = Some((slot, value_shape(value), kind));
                    break;
                }
            }
        }
        if let Some((slot, shape, kind)) = mismatch {
            drop(loops);
            let skips = {
                let mut all = self.osr_loop_stats.borrow_mut();
                let s = all.entry(key).or_default();
                s.local_kind_skips += 1;
                *s
            };
            // Stop paying for the refusal. Until this existed the check ran on
            // every back-edge, after the full parking setup, which is slower
            // than never trying at all.
            if should_reject_for_local_kinds(skips) {
                self.osr_loops.borrow_mut().insert(key, OsrLoop::Rejected);
            }
            // Reported on the first refusal, and once only: the policy is stated
            // instead of the outcome so that the single deduplicated line stays
            // true whether or not the loop goes on to reach the limit. A second
            // line for the demotion would double the `osr-skip` census.
            self.trace_osr_skip(
                method_rid,
                header_pc,
                "local-kind",
                &format!(
                    "local {slot} holds {shape} but the compiled entry declares {kind:?} \
                     (demoted to a cached rejection after {LOCAL_KIND_SKIP_LIMIT} \
                     consecutive refusals)"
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
        let packed = if relaxed.is_empty() {
            pack_words(locals, kinds, unsafe { &mut *heap })
        } else {
            // A relaxed slot packs a stand-in whose word is what the compiled
            // entry expects (`pack_value` reads `Void` through `as_number`,
            // which is not the zero this rule promises). The copy is dropped
            // immediately: `locals` stays the rooted storage.
            let mut substituted = locals.to_vec();
            for &(slot, relax) in &relaxed {
                if relax == SlotRelax::UnusedVoid {
                    if let Some(zero) = zero_value_for(kinds[slot]) {
                        substituted[slot] = zero;
                    }
                }
            }
            pack_words(&substituted, kinds, unsafe { &mut *heap })
        };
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
        // Undo the stand-ins on every exit path (normal, deopt and throw alike):
        // the slot must hold what Tier 0 would have, not the compiled entry's
        // packed view of it.
        for &(slot, relax) in &relaxed {
            locals[slot] = restore_relaxed_slot(relax, locals[slot].clone());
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
        // A site that **leaves the loop** is not a ping-pong: a `return` inside
        // an OSR region exits through the deopt machinery because Tier 0 owns
        // the method's return, and it never re-enters. Counting it demoted such
        // a loop on its eighth call and ran it interpreted thereafter --
        // measured at 37 ms per call before and 810 ms after.
        let deopted = resume != zun_codegen::OSR_THROW
            && zun_codegen::OsrDeoptSite::is_guard_failure_at(sites, resume);
        drop(jit);
        drop(loops);
        let stats = {
            let mut all = self.osr_loop_stats.borrow_mut();
            let s = all.entry(key).or_default();
            s.transfers += 1;
            s.deopts += u64::from(deopted);
            // The local-kind counter is a *consecutive* run: a loop whose slots
            // settle after the first iterations must not carry those refusals
            // towards its demotion limit.
            s.local_kind_skips = 0;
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
        // representation, so it is not marshalled and the call stays on Tier 0.
        //
        // A string was refused here too, for a reason that expired: "the table
        // is append-only", from before `d29335e8` (2026-11-29) made the string
        // handle table collected. `pack_any` interns through the sweep-aware
        // `Heap::intern_string_for_compiled`, as the compiled string helpers
        // and `pack_builtin_result` already did, so a string in an `any` slot
        // marshals like any other value.
        //
        // Admitting it the first time broke `scoping-functions-and-calls`:
        // a method taking a string in an `any` parameter began running
        // compiled, and a bridged path then built a **bare** interpreter with
        // no eval host, so `new Function` threw "code generation from strings
        // disallowed" where Tier 0 evaluated. That was a tier-visible answer
        // and a bug of its own; `dyn_entry::EvalHostScope` fixes it, and this
        // relaxation rides on that fix.
        (Value::Function(_), JitKind::Other) => false,
        (_, JitKind::Other) => true,
        // A `Function` slot is one word: the method rid. That carries exactly an
        // environment-free plain handle. A closure (environment), a bound
        // function, a generator method and a built-in method each have a rid of
        // 0 or an environment the word cannot hold, so `pack_value` would drop
        // it and the write-back would hand the interpreter a different callable.
        // They stay on Tier 0 until the slot is the two-word carrier of
        // `zun_codegen::fn_abi`. A non-function (`Void`, `null`) is no function.
        (Value::Function(handle), JitKind::Function) => fits_one_function_word(*handle),
        _ => false,
    }
}

/// Whether `handle` survives the one-word `JitKind::Function` representation
/// (its method rid) unchanged: a declared function with no environment.
pub(crate) fn fits_one_function_word(handle: zun_core::FunctionHandle) -> bool {
    handle.is_plain() && handle.environment().is_none()
}

/// Whether slot `slot` may be admitted despite `!packs_into(value, kind)`, and
/// under which rule. `None` means refuse, which is the pre-existing behaviour.
///
/// Every arm here must be justified by `region` — the only reason any of this is
/// sound is that the compiled region cannot tell the difference. Do not add an
/// arm that does not consult it.
fn slot_relaxation(
    value: &Value,
    kind: JitKind,
    slot: usize,
    region: &zun_codegen::RegionLocalUse,
) -> Option<SlotRelax> {
    let referenced = region.referenced.get(slot).copied().unwrap_or(true);
    match value {
        // A later-declared numeric local is `Void` until its declaration runs.
        // `<main>` almost always has one, so before this rule the first hot loop
        // of a typical program was refused on a slot it never names.
        Value::Void if !referenced && zero_value_for(kind).is_some() => {
            Some(SlotRelax::UnusedVoid)
        }
        // Tier 0's `mapNew`/`setNew` (and every dynamic read) hand back an
        // object-tagged `Any`, while the JIT's row for the same native declares
        // `Object`. Same address, same rooting; see `SlotRelax`.
        Value::Any(any)
            if any.tag() == zun_core::AnyTag::Object
                && matches!(kind, JitKind::Object | JitKind::Array)
                && !region.written.get(slot).copied().unwrap_or(true) =>
        {
            Some(SlotRelax::UnwrittenAnyObject)
        }
        _ => None,
    }
}

/// The value whose packed word is a zero of `kind`, for a slot the region never
/// reads. `None` for a kind whose zero word is not a value the interpreter can
/// name without allocating or interning (`String`), and for the kinds that
/// already pack a `Void` on their own (`Object`/`Array`/`Other`).
fn zero_value_for(kind: JitKind) -> Option<Value> {
    match kind {
        JitKind::Num(n @ (NumKind::F64 | NumKind::F32)) => Some(Value::Float(0.0, n)),
        JitKind::Num(n) => Some(Value::Int(0, n)),
        JitKind::Bool => Some(Value::Bool(false)),
        _ => None,
    }
}

/// Put back what Tier 0 had in a slot admitted by [`slot_relaxation`], given the
/// word the entry wrote out for it (already unpacked as `unpacked`).
fn restore_relaxed_slot(relax: SlotRelax, unpacked: Value) -> Value {
    match relax {
        // The region never named the slot, so the entry only copied the zero
        // word through. `undefined` is what the interpreter must still see.
        SlotRelax::UnusedVoid => {
            debug_assert!(matches!(
                unpacked,
                Value::Float(_, _) | Value::Int(_, _) | Value::Bool(false)
            ));
            Value::Void
        }
        // The region never wrote the slot, so this is the same object the
        // interpreter put in; the word is taken from the out buffer rather than
        // from the entry value so a relocation during the region is honoured.
        SlotRelax::UnwrittenAnyObject => match unpacked {
            Value::Object(object) => {
                Value::Any(zun_core::Any::object(object.addr() as usize))
            }
            // A zero handle came back: `unpack_value` reads that as `null`, and
            // an `Any`-shaped slot says so with the `Null` tag.
            Value::Null => Value::Any(zun_core::Any::null()),
            other => other,
        },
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
        // An object-tagged `Any` packs as the managed address it carries, which
        // is bit-for-bit what a `Value::Object` in the same slot packs as. Stated
        // explicitly rather than left to `as_object`, whose unwrap exists for an
        // unrelated reason (a dynamic-get result reaching a typed receiver) and
        // whose other arm panics.
        JitKind::Object | JitKind::Array => match v {
            Value::Any(any) => any.as_object().unwrap_or(0) as u64,
            _ => v.as_object().addr() as u64,
        },
        JitKind::String => match v {
            Value::Str(value) => heap.intern_string(value.clone()) as u64,
            _ => 0,
        },
        JitKind::Num(_) => v.as_int() as u64,
        // A plain, environment-free function value packs to its method rid. Any
        // other value cannot be carried by one word. Every caller gates on
        // `packs_into` first -- the call entries and the OSR entry on the
        // argument and local kinds, the bridge return and dynamic-read paths on
        // the declared kind -- and each refuses rather than packing, leaving the
        // work to the interpreter. Reaching here is therefore a broken caller,
        // not a program the engine should run: a wrong callable (rid 0, or a
        // closure stripped of its captures) would be silent and undebuggable.
        JitKind::Function => match v {
            Value::Function(handle) if fits_one_function_word(*handle) => {
                u64::from(handle.method_rid())
            }
            other => panic!(
                "pack_value: {other:?} does not fit a one-word Function slot; \
                 the caller must gate on packs_into"
            ),
        },
        // An `any` is two words; callers go through [`pack_words`].
        JitKind::Other => 0,
    }
}

/// Pack `value` as the two words of an `any` carrier: its tag and payload.
pub(crate) fn pack_any(value: &Value, heap: &mut zun_gc::Heap) -> (u64, u64) {
    // A string goes through the sweep-aware intern, as `pack_builtin_result`
    // does: a loop handing strings to compiled code must not grow the handle
    // table without bound. This is what lets `packs_into` admit a string in an
    // `any` slot at all.
    if let Value::Str(text) = value {
        let handle = heap.intern_string_for_compiled(text.clone());
        return JitAnyAbi::from_any(zun_core::Any::string(handle)).raw_words();
    }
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
    let mut words = vec![0; values.len() + kinds.iter().filter(|&&k| k == JitKind::Other).count()];
    pack_words_into(&mut words, values, kinds, heap);
    words
}

/// [`pack_words`] into a caller-provided buffer, which must hold every word
/// (`any` is two); it allocates nothing.
pub(crate) fn pack_words_into(
    words: &mut [u64],
    values: &[Value],
    kinds: &[JitKind],
    heap: &mut zun_gc::Heap,
) {
    let mut cursor = 0;
    for (value, &kind) in values.iter().zip(kinds) {
        if kind == JitKind::Other {
            let (tag, payload) = pack_any(value, heap);
            words[cursor] = tag;
            words[cursor + 1] = payload;
            cursor += 2;
        } else {
            words[cursor] = pack_value(value, kind, heap);
            cursor += 1;
        }
    }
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
        // The slot word is a method rid and nothing else, so what comes back is
        // an environment-free plain handle. That is faithful only because
        // `packs_into` admits nothing else into a `Function` slot and a compiled
        // region cannot build a closure (`osr_closure_environment_rejection`,
        // and an environment cannot cross a block edge or the OSR entry).
        Some(JitKind::Function) => {
            Value::Function(zun_core::FunctionHandle::new(bits as u32, None))
        }
        Some(JitKind::Other) => Value::Void,
    }
}

#[cfg(test)]
mod function_slot_tests {
    use super::*;
    use zun_core::FunctionHandle;

    /// One handle per constructor: (name, handle, fits one word).
    fn handles() -> Vec<(&'static str, FunctionHandle, bool)> {
        vec![
            ("plain", FunctionHandle::new(7, None), true),
            ("closure", FunctionHandle::new(7, Some(0x1000)), false),
            ("bound", FunctionHandle::new_bound(0x1000), false),
            (
                "generator method",
                FunctionHandle::new_generator_method(1, 0x1000),
                false,
            ),
            ("builtin method", FunctionHandle::new_builtin_method(3), false),
            (
                "builtin method with environment",
                FunctionHandle::new_builtin_method_with_env(3, 0x1000),
                false,
            ),
        ]
    }

    #[test]
    fn packs_into_admits_exactly_what_one_word_carries() {
        for (name, handle, fits) in handles() {
            assert_eq!(
                packs_into(&Value::Function(handle), JitKind::Function),
                fits,
                "{name}"
            );
        }
        for value in [Value::Void, Value::Null, Value::Bool(true)] {
            assert!(!packs_into(&value, JitKind::Function), "{value:?}");
        }
    }

    #[test]
    fn whatever_packs_into_a_function_slot_comes_back_equal() {
        // The invariant the OSR write-back relies on: a local that was admitted
        // is restored as the very handle it was, environment included.
        let mut heap = zun_gc::Heap::new();
        for (name, handle, _) in handles() {
            let value = Value::Function(handle);
            if !packs_into(&value, JitKind::Function) {
                continue;
            }
            let words = pack_words(&[value], &[JitKind::Function], &mut heap);
            let back = unpack_words(&words, &[JitKind::Function], &heap);
            assert!(
                matches!(&back[0], Value::Function(h) if *h == handle),
                "{name}: came back as {:?}",
                back[0]
            );
        }
    }

    #[test]
    fn a_refused_handle_is_never_packed_silently() {
        let mut heap = zun_gc::Heap::new();
        for (name, handle, fits) in handles() {
            if fits {
                continue;
            }
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pack_value(&Value::Function(handle), JitKind::Function, &mut heap)
            }));
            assert!(outcome.is_err(), "{name} packed without complaint");
        }
    }
}

#[cfg(test)]
mod demotion_policy_tests {
    use super::*;

    fn stats(transfers: u64, deopts: u64) -> OsrLoopStats {
        OsrLoopStats {
            transfers,
            deopts,
            local_kind_skips: 0,
        }
    }

    #[test]
    fn a_local_kind_refusal_is_cached_only_after_the_limit() {
        let mut stats = OsrLoopStats::default();
        for _ in 1..LOCAL_KIND_SKIP_LIMIT {
            stats.local_kind_skips += 1;
            assert!(
                !should_reject_for_local_kinds(stats),
                "a loop whose locals may still settle must not be demoted"
            );
        }
        stats.local_kind_skips += 1;
        assert!(should_reject_for_local_kinds(stats));
    }

    #[test]
    fn the_deopt_policy_ignores_local_kind_refusals() {
        // The two policies are siblings, not one counter: a refused back-edge is
        // not a transfer, so it must not move the ping-pong verdict.
        let stats = OsrLoopStats {
            transfers: 0,
            deopts: 0,
            local_kind_skips: 1_000,
        };
        assert!(!should_demote(stats));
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

#[cfg(test)]
mod slot_relaxation_tests {
    use super::*;

    fn region(referenced: &[bool], written: &[bool]) -> zun_codegen::RegionLocalUse {
        zun_codegen::RegionLocalUse {
            referenced: referenced.to_vec(),
            written: written.to_vec(),
        }
    }

    #[test]
    fn an_untouched_void_numeric_slot_is_admitted() {
        let r = region(&[false], &[false]);
        assert_eq!(
            slot_relaxation(&Value::Void, JitKind::Num(NumKind::F64), 0, &r),
            Some(SlotRelax::UnusedVoid)
        );
        // Restored as `undefined`, not as the zero that was packed.
        assert!(matches!(
            restore_relaxed_slot(SlotRelax::UnusedVoid, Value::Float(0.0, NumKind::F64)),
            Value::Void
        ));
    }

    #[test]
    fn a_void_slot_the_region_reads_is_refused() {
        // The whole soundness of the rule. A hoisted `var` read inside the loop
        // would otherwise see `0` where Tier 0 shows `undefined`.
        let r = region(&[true], &[false]);
        assert_eq!(
            slot_relaxation(&Value::Void, JitKind::Num(NumKind::F64), 0, &r),
            None
        );
    }

    #[test]
    fn a_slot_outside_the_regions_table_is_treated_as_referenced() {
        let r = region(&[], &[]);
        assert_eq!(
            slot_relaxation(&Value::Void, JitKind::Num(NumKind::F64), 3, &r),
            None
        );
    }

    #[test]
    fn a_void_slot_of_a_kind_with_no_zero_value_is_refused() {
        let r = region(&[false], &[false]);
        assert_eq!(
            slot_relaxation(&Value::Void, JitKind::String, 0, &r),
            None,
            "a zero string handle is not `undefined`"
        );
    }
}

#[cfg(test)]
mod any_object_slot_tests {
    use super::*;

    fn region(referenced: &[bool], written: &[bool]) -> zun_codegen::RegionLocalUse {
        zun_codegen::RegionLocalUse {
            referenced: referenced.to_vec(),
            written: written.to_vec(),
        }
    }

    #[test]
    fn an_unwritten_object_tagged_any_is_admitted_into_a_managed_slot() {
        let r = region(&[true], &[false]);
        let value = Value::Any(zun_core::Any::object(0x1000));
        for kind in [JitKind::Object, JitKind::Array] {
            assert_eq!(
                slot_relaxation(&value, kind, 0, &r),
                Some(SlotRelax::UnwrittenAnyObject),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn the_packed_word_is_the_same_as_a_plain_object_reference() {
        // The soundness claim, as a check rather than a reading: the two
        // representations of one address produce the identical slot word.
        let mut heap = zun_gc::Heap::new();
        let address = 0x2000usize;
        let wrapped = Value::Any(zun_core::Any::object(address));
        let plain = Value::Object(unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
        for kind in [JitKind::Object, JitKind::Array] {
            assert_eq!(
                pack_value(&wrapped, kind, &mut heap),
                pack_value(&plain, kind, &mut heap)
            );
            assert_eq!(pack_value(&wrapped, kind, &mut heap), address as u64);
        }
    }

    #[test]
    fn a_written_slot_is_refused() {
        let r = region(&[true], &[true]);
        assert_eq!(
            slot_relaxation(
                &Value::Any(zun_core::Any::object(0x1000)),
                JitKind::Object,
                0,
                &r
            ),
            None
        );
    }

    #[test]
    fn a_non_object_tagged_any_is_refused() {
        let r = region(&[true], &[false]);
        for any in [
            zun_core::Any::null(),
            zun_core::Any::int(7),
            zun_core::Any::string(0),
        ] {
            assert_eq!(
                slot_relaxation(&Value::Any(any), JitKind::Object, 0, &r),
                None,
                "{any:?}"
            );
        }
    }

    #[test]
    fn the_any_wrapper_comes_back_on_exit() {
        let restored = restore_relaxed_slot(
            SlotRelax::UnwrittenAnyObject,
            Value::Object(unsafe { zun_gc::Obj::from_addr(0x3000 as *mut u64) }),
        );
        match restored {
            Value::Any(any) => assert_eq!(any.as_object(), Some(0x3000)),
            other => panic!("expected an object-tagged Any, found {other:?}"),
        }
    }
}
