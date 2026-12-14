//! The interned-string handle table.
//!
//! A string handle is a `u32` index into this table. Handles never move, so
//! unlike object addresses they need no rewriting, and marking them
//! conservatively is sound (a stray word that happens to equal a handle can only
//! keep a string alive longer). The table is reclaimed by its own sweep,
//! decoupled from object collection: see `string_sweep.rs` for the roots and
//! `string_trace.rs` for the heap edges.
//!
//! Invariants:
//!
//! * Slot 0 is pinned for good. A zero handle is the "no string" encoding of a
//!   string field that was never written, so it must keep meaning one fixed
//!   string.
//! * A freed slot answers `None` from [`Heap::try_string`]. In verification mode
//!   it panics instead (a stale handle is a bug, not a miss), and the slot is
//!   held back from reuse for [`QUARANTINE_SWEEPS`] sweeps so the stale use is
//!   still detectable after the next interning.

use super::Heap;
use std::collections::VecDeque;

const FREE: u8 = 1;
const MARK: u8 = 2;
const PINNED: u8 = 4;

/// Accounting overhead added to a string's length: the `Rc` header, the slot
/// and the flag byte. Only used to size the sweep trigger.
const SLOT_OVERHEAD: usize = 32;

/// Smallest byte volume interned between two sweeps. Small enough that a loop
/// of large strings (each concatenation interns one the size of the result)
/// keeps its working set in cache instead of cycling through megabytes of
/// buffers that are already garbage.
const SWEEP_FLOOR_BYTES: usize = 1024 * 1024;

/// A sweep reads every heap record, so the volume interned between sweeps also
/// scales with the number of records: this many bytes per record keeps the
/// per-string cost of a sweep bounded however large the heap is.
const SWEEP_BYTES_PER_RECORD: usize = 64;

/// Sweeps a freed slot sits out before it may be reused, in verification mode.
const QUARANTINE_SWEEPS: u64 = 4;

/// Parse a "positive integer means on" switch, like the other `ZUN_GC_*` knobs.
fn env_on(name: &str) -> Option<bool> {
    std::env::var(name).ok().map(|value| {
        value
            .trim()
            .parse::<u32>()
            .ok()
            .is_some_and(|number| number > 0)
    })
}

/// Read once per process: `Heap`s are created often.
fn stress_from_env() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("ZUN_GC_STRESS").unwrap_or(false))
}

fn verify_from_env() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("ZUN_GC_VERIFY").unwrap_or(cfg!(debug_assertions)))
}

/// What one string sweep did, for diagnostics and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StringSweepStats {
    /// Slots freed by this sweep.
    pub freed: usize,
    /// Slots still allocated afterwards.
    pub live: usize,
    /// Accounted bytes still allocated afterwards.
    pub live_bytes: usize,
    /// 4-byte units of native stack examined (0 when the scan is unsupported).
    pub stack_units: usize,
}

#[derive(Debug)]
pub(crate) struct StringTable {
    texts: Vec<zun_core::ZStr>,
    /// What each slot was charged when it was interned (or last re-measured by
    /// a sweep), so freeing it subtracts exactly that.
    charged: Vec<usize>,
    /// `zun_core::flattened_bytes()` when the last sweep finished: rope nodes
    /// flattened since then allocated memory the interning charge did not
    /// know about, and count towards the next sweep.
    flatten_mark: u64,
    flags: Vec<u8>,
    /// Freed slots ready for reuse.
    free: Vec<u32>,
    /// Verification mode: `(sweep number, slot)` of slots not yet reusable.
    quarantine: VecDeque<(u64, u32)>,
    live: usize,
    live_bytes: usize,
    bytes_since_sweep: usize,
    /// Bytes that must be interned before the next sweep is due.
    threshold: usize,
    sweeps: u64,
    verify: bool,
    stress: bool,
    /// What a freed slot holds, so a stale read cannot see old text.
    poison: zun_core::ZStr,
}

impl Default for StringTable {
    fn default() -> Self {
        let stress = stress_from_env();
        // Slot 0 is reserved here rather than by whoever interns first. The
        // invariant above says a zero handle is the "no string" of a string
        // field that was never written, so it "must keep meaning one fixed
        // string" -- but nothing chose which. It was whatever the prelude
        // happened to intern first, so the text an unwritten string field reads
        // back was a property of interning order: reorder the prelude and every
        // such field answers a different live string. It reads `""` today by
        // luck, which is the answer we want, so this pins the luck.
        //
        // The slot is charged nothing and never swept (`PINNED`), and `intern`
        // does not deduplicate, so a program's own `""` still gets its own
        // handle and equality is by text rather than by handle.
        Self {
            texts: vec![zun_core::ZStr::from("")],
            charged: vec![0],
            flatten_mark: zun_core::flattened_bytes(),
            flags: vec![PINNED],
            free: Vec::new(),
            quarantine: VecDeque::new(),
            // The reserved slot counts as allocated, so `live` keeps meaning
            // "slots in use" and `string_is_allocated(0)` agrees with it. It is
            // charged nothing: a pinned slot is never freed, so there is no
            // charge to subtract, and the empty string's footprint would only
            // skew the sweep trigger.
            live: 1,
            live_bytes: 0,
            bytes_since_sweep: 0,
            threshold: if stress { 1 } else { SWEEP_FLOOR_BYTES },
            sweeps: 0,
            verify: verify_from_env(),
            stress,
            poison: zun_core::ZStr::from("<freed string>"),
        }
    }
}

/// What a string costs the table. A flat string costs its text; a rope node
/// that has not been flattened costs the node, NOT the length of the text it
/// stands for (that text does not exist yet: charging it would fire a sweep per
/// concatenation of `s = s + "x"` for memory nobody holds). The memory a
/// flatten later materializes is charged when it happens: through
/// `zun_core::flattened_bytes()` towards the next sweep trigger, and by a
/// re-measure of the survivors at that sweep.
fn accounted(text: &zun_core::ZStr) -> usize {
    text.footprint() + SLOT_OVERHEAD
}

impl StringTable {
    pub(crate) fn intern(&mut self, text: zun_core::ZStr) -> u32 {
        let bytes = accounted(&text);
        self.bytes_since_sweep += bytes;
        self.live_bytes += bytes;
        self.live += 1;
        if let Some(slot) = self.free.pop() {
            self.texts[slot as usize] = text;
            self.charged[slot as usize] = bytes;
            self.flags[slot as usize] = 0;
            return slot;
        }
        let slot = self.texts.len() as u32;
        self.texts.push(text);
        self.charged.push(bytes);
        // Slot 0 can never be reached here: `Default` reserves it and it is
        // `PINNED`, so the sweep never returns it to `free` either.
        debug_assert_ne!(slot, 0, "slot 0 is reserved for the `no string` handle");
        self.flags.push(0);
        slot
    }

    /// The text of `handle`; `None` for an out-of-range or freed handle. A freed
    /// handle panics in verification mode.
    pub(crate) fn get(&self, handle: u32) -> Option<&zun_core::ZStr> {
        let index = handle as usize;
        let flags = *self.flags.get(index)?;
        if flags & FREE != 0 {
            if self.verify {
                panic!(
                    "stale string handle {handle}: its slot was freed by a string sweep \
                     (sweep {} of this heap)",
                    self.sweeps
                );
            }
            return None;
        }
        Some(&self.texts[index])
    }

    /// Like [`Self::get`] but a freed slot answers its poison text instead of
    /// `None`, for callers that index unconditionally.
    pub(crate) fn get_or_poison(&self, handle: u32) -> &zun_core::ZStr {
        self.get(handle).unwrap_or(&self.poison)
    }

    pub(crate) fn slot_count(&self) -> usize {
        self.texts.len()
    }

    pub(crate) fn live_count(&self) -> usize {
        self.live
    }

    pub(crate) fn live_bytes(&self) -> usize {
        self.live_bytes
    }

    pub(crate) fn sweeps(&self) -> u64 {
        self.sweeps
    }


    pub(crate) fn set_verify(&mut self, verify: bool) {
        self.verify = verify;
    }

    pub(crate) fn set_stress(&mut self, stress: bool) {
        self.stress = stress;
        self.threshold = if stress { 1 } else { SWEEP_FLOOR_BYTES };
    }

    /// Whether enough has been interned since the last sweep to make another
    /// one worthwhile: the bytes interned since then reach the larger of the
    /// floor and what that sweep left alive, so the cost of a sweep (which is
    /// proportional to the heap) is paid for by allocation.
    pub(crate) fn due(&self) -> bool {
        let flattened = zun_core::flattened_bytes().saturating_sub(self.flatten_mark) as usize;
        self.bytes_since_sweep.saturating_add(flattened) >= self.threshold
    }

    pub(crate) fn is_allocated(&self, handle: u32) -> bool {
        self.flags
            .get(handle as usize)
            .is_some_and(|flags| flags & FREE == 0)
    }

    pub(crate) fn begin_mark(&mut self) {
        for flags in &mut self.flags {
            *flags &= !MARK;
        }
    }

    /// Mark `handle` live. Out-of-range and freed handles are ignored, which is
    /// what makes conservative candidates (arbitrary words) safe to offer.
    #[inline]
    pub(crate) fn mark(&mut self, handle: u32) {
        if let Some(flags) = self.flags.get_mut(handle as usize) {
            if *flags & FREE == 0 {
                *flags |= MARK;
            }
        }
    }

    #[inline]
    pub(crate) fn mark_word(&mut self, word: u64) {
        if word <= u64::from(u32::MAX) {
            self.mark(word as u32);
        }
    }

    /// Free every unmarked, unpinned slot. Returns what was freed.
    pub(crate) fn finish_sweep(&mut self, stack_units: usize, records: usize) -> StringSweepStats {
        self.sweeps += 1;
        while let Some(&(freed_at, slot)) = self.quarantine.front() {
            if freed_at + QUARANTINE_SWEEPS > self.sweeps {
                break;
            }
            self.quarantine.pop_front();
            self.free.push(slot);
        }
        let mut freed = 0;
        for index in 0..self.flags.len() {
            let flags = self.flags[index];
            if flags & (FREE | MARK | PINNED) != 0 {
                continue;
            }
            self.live_bytes -= self.charged[index];
            self.charged[index] = 0;
            self.live -= 1;
            self.texts[index] = self.poison.clone();
            self.flags[index] = FREE;
            if self.verify {
                self.quarantine.push_back((self.sweeps, index as u32));
            } else {
                self.free.push(index as u32);
            }
            freed += 1;
        }
        let flattened_now = zun_core::flattened_bytes();
        if flattened_now != self.flatten_mark {
            // Some rope node was flattened since the last sweep, so what the
            // survivors hold is no longer what they were charged: measure again.
            self.live_bytes = 0;
            for index in 0..self.flags.len() {
                if self.flags[index] & FREE == 0 {
                    self.charged[index] = accounted(&self.texts[index]);
                    self.live_bytes += self.charged[index];
                }
            }
            self.flatten_mark = flattened_now;
        }
        self.bytes_since_sweep = 0;
        self.threshold = if self.stress {
            1
        } else {
            SWEEP_FLOOR_BYTES
                .max(self.live_bytes)
                .max(records.saturating_mul(SWEEP_BYTES_PER_RECORD))
        };
        StringSweepStats {
            freed,
            live: self.live,
            live_bytes: self.live_bytes,
            stack_units,
        }
    }
}

impl Heap {
    pub fn intern_string(&mut self, s: impl Into<zun_core::ZStr>) -> u32 {
        self.strings.intern(s.into())
    }

    /// The text of `handle`. Panics on a handle outside the table; a freed
    /// handle answers placeholder text (or panics in verification mode).
    pub fn string(&self, handle: u32) -> &zun_core::ZStr {
        assert!(
            (handle as usize) < self.strings.slot_count(),
            "string handle {handle} is outside the table"
        );
        self.strings.get_or_poison(handle)
    }

    pub fn try_string(&self, handle: u32) -> Option<&zun_core::ZStr> {
        self.strings.get(handle)
    }

    pub fn symbol_create(&mut self, description: Option<impl Into<String>>) -> zun_core::SymbolId {
        self.symbols.create(description)
    }

    pub fn symbol_for(&mut self, key: impl Into<String>) -> zun_core::SymbolId {
        self.symbols.for_key(key)
    }

    pub fn symbol_description(&self, symbol: zun_core::SymbolId) -> Option<&str> {
        self.symbols.description(symbol)
    }

    pub fn symbol_key_for(&self, symbol: zun_core::SymbolId) -> Option<&str> {
        self.symbols.key_for(symbol)
    }

    pub fn symbol_count(&self) -> usize {
        self.symbols.len()
    }
}

impl Heap {
    /// Whether `handle` names a string slot that has not been freed.
    pub fn string_is_allocated(&self, handle: u32) -> bool {
        self.strings.is_allocated(handle)
    }
}
