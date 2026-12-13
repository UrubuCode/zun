//! `ZStr` -- the engine's managed string value.
//!
//! `ZStr` is an **opaque** reference-counted string, either *flat* (an
//! `Rc<str>`) or a *rope node*: the concatenation of two other `ZStr`s that has
//! not been copied together yet. Its internal representation is deliberately
//! private; there is no accessor that hands back an inner `Rc`, so call sites
//! only ever read text through [`ZStr::as_str`] / [`Deref`] / [`AsRef`] /
//! [`Borrow`].
//!
//! # Ropes
//!
//! [`ZStr::concat`] is the one constructor for concatenation. A result of at
//! least [`ROPE_MIN_BYTES`] bytes becomes a node in O(1) with no copy of either
//! operand, so `s = s + "x"` in a loop is linear instead of quadratic. Shorter
//! results are copied flat as before.
//!
//! * The first read of the bytes ([`ZStr::as_str`] and everything built on it:
//!   `Deref`, `Hash`, `Eq`, `Display`, ...) flattens the node into ONE
//!   exactly-sized buffer, caches it in the node and releases the children, so
//!   the text is not held twice. The cached buffer never changes afterwards, so
//!   a `&str` handed out stays valid for the borrow of the `ZStr` it came from.
//!   Flattening happens at most once per node, behind a `OnceCell`.
//! * Lengths never flatten: every node stores its byte length and UTF-16
//!   length ([`ZStr::len`], [`ZStr::len16`]).
//! * A lone high surrogate ending the left operand next to a lone low surrogate
//!   starting the right one merges into one scalar, which is not a byte-wise
//!   concatenation. Each string can answer "does my last scalar stand for a lone
//!   high surrogate" and "does my first stand for a lone low one" without
//!   flattening (a node caches both bits, computed from its extremes), and a
//!   concatenation that would merge is performed eagerly and flat.
//! * Flattening and `Drop` are iterative: a left-leaning chain built by a loop
//!   is as deep as the loop ran.

use std::borrow::Borrow;
use std::cell::{Cell, OnceCell};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::MaybeUninit;
use std::ops::Deref;
use std::rc::Rc;

use crate::wtf16;

/// Smallest result, in bytes, of a concatenation that becomes a rope node
/// instead of a flat copy. Measured (release, `a + "b"` repeated, ns per
/// concatenation): a flat copy costs about 37 ns up to 256 bytes and 50 ns at
/// 1 KiB (allocation dominates the copy), a node costs about 45 ns at any size
/// but about 2.5x that once it is read and flattened. A node therefore only beats a
/// copy from about 1 KiB; below that the copy is as cheap and flat text is
/// friendlier to the readers that follow.
pub const ROPE_MIN_BYTES: usize = 1024;

/// Bytes a rope node itself occupies (allocation including the `Rc` header);
/// what the string table charges for a node that has not been flattened.
pub const NODE_BYTES: usize = std::mem::size_of::<Node>() + 2 * std::mem::size_of::<usize>();

thread_local! {
    /// Cumulative bytes materialized by flattening on this thread.
    static FLATTENED_BYTES: Cell<u64> = const { Cell::new(0) };
}

/// Total bytes this thread has materialized by flattening rope nodes. The
/// string table watches the difference between two readings so memory that a
/// flatten allocates (and that its own accounting did not know about when the
/// node was interned) still counts towards triggering a sweep.
pub fn flattened_bytes() -> u64 {
    FLATTENED_BYTES.with(Cell::get)
}

/// A managed, reference-counted string. Opaque: see the module docs.
#[derive(Clone)]
pub struct ZStr {
    repr: Repr,
}

#[derive(Clone)]
enum Repr {
    /// An ASCII-only flat string: `len16 == byte length`, so its length and any
    /// unit index are O(1) with no cached metadata at all.
    Flat(Rc<str>),
    /// A rope node, or a non-ASCII flat string: a node that was born flattened
    /// (`flat` set, no operands) so it carries its cached `len16`. Keeping the
    /// metadata in the node keeps `ZStr` two words.
    Node(Rc<Node>),
}

struct Node {
    /// The flattened text, once somebody needed the bytes.
    flat: OnceCell<Rc<str>>,
    /// The operands until the node is flattened; `None` afterwards.
    children: Cell<Option<(ZStr, ZStr)>>,
    byte_len: usize,
    len16: usize,
    /// Where its code units are, once a position was read (see `unit_index`).
    units: OnceCell<unit_index::UnitIndex>,
    /// The first scalar stands for a lone low surrogate.
    first_low: bool,
    /// The last scalar stands for a lone high surrogate.
    last_high: bool,
}

impl Node {
    /// The operands (cheap clones), if the node is not flattened yet.
    fn operands(&self) -> Option<(ZStr, ZStr)> {
        let taken = self.children.take();
        let copy = taken.clone();
        self.children.set(taken);
        copy
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        // Unlink a chain of uniquely owned nodes without recursion: each node
        // handed to `work` has its own operands moved out before it is dropped,
        // so its `Drop` finds nothing to do.
        let Some((left, right)) = self.children.get_mut().take() else {
            return;
        };
        let mut work = Vec::new();
        for operand in [left, right] {
            if let Repr::Node(node) = operand.repr {
                work.push(node);
            }
        }
        while let Some(mut node) = work.pop() {
            if let Some(inner) = Rc::get_mut(&mut node) {
                if let Some((left, right)) = inner.children.get_mut().take() {
                    for operand in [left, right] {
                        if let Repr::Node(node) = operand.repr {
                            work.push(node);
                        }
                    }
                }
            }
        }
    }
}

fn is_lone_high(c: char) -> bool {
    wtf16::lone_unit(c).is_some_and(|unit| (0xD800..0xDC00).contains(&unit))
}

fn is_lone_low(c: char) -> bool {
    wtf16::lone_unit(c).is_some_and(|unit| (0xDC00..0xE000).contains(&unit))
}

/// Flatten `root` into one exactly-sized buffer, without recursion.
fn flatten(root: &Node) -> Rc<str> {
    let total = root.byte_len;
    let mut buffer: Rc<[MaybeUninit<u8>]> = Rc::new_uninit_slice(total);
    let destination = Rc::get_mut(&mut buffer)
        .expect("a fresh allocation has one owner")
        .as_mut_ptr()
        .cast::<u8>();
    // Fill from the end: pop the right operand first, then the left.
    let mut end = total;
    let mut write = |text: &str| {
        assert!(text.len() <= end, "rope byte length out of sync");
        end -= text.len();
        // SAFETY: `end + text.len() <= total`, so the destination range lies
        // inside the buffer, and each byte of the buffer is covered by exactly
        // one leaf (the ranges are consecutive and never overlap); the source
        // is a distinct allocation.
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), destination.add(end), text.len()) };
    };
    let (left, right) = root
        .operands()
        .expect("an unflattened node keeps its operands");
    // The common shape (a node over two ready texts) needs no work list.
    let mut work: Vec<ZStr> = match (left.ready_text(), right.ready_text()) {
        (Some(left), Some(right)) => {
            write(right);
            write(left);
            Vec::new()
        }
        _ => vec![left, right],
    };
    while let Some(item) = work.pop() {
        match &item.repr {
            Repr::Flat(text) => write(text),
            Repr::Node(node) => match node.flat.get() {
                Some(text) => write(text),
                None => {
                    let (left, right) = node
                        .operands()
                        .expect("an unflattened node keeps its operands");
                    work.push(left);
                    work.push(right);
                }
            },
        }
    }
    assert_eq!(end, 0, "rope byte length out of sync");
    FLATTENED_BYTES.with(|counter| counter.set(counter.get() + total as u64));
    // SAFETY: every one of the `total` bytes was initialized above, from
    // `str`s concatenated without merging a surrogate pair (that case never
    // builds a node), so the whole buffer is valid UTF-8. `Rc<[u8]>` and
    // `Rc<str>` share their layout.
    unsafe {
        let bytes: Rc<[u8]> = buffer.assume_init();
        Rc::from_raw(Rc::into_raw(bytes) as *const str)
    }
}

impl ZStr {
    /// The string contents as a `&str`. A rope node is flattened on the first
    /// call; the result is cached for the node's lifetime.
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.repr {
            Repr::Flat(text) => text,
            Repr::Node(node) => self.node_text(node),
        }
    }

    #[inline(never)]
    fn node_text<'a>(&'a self, node: &'a Node) -> &'a str {
        let text = node.flat.get_or_init(|| {
            let text = flatten(node);
            // The text is held flat now: release the operands so it is not
            // held twice. Dropping them is iterative (see `Node::drop`).
            drop(node.children.take());
            text
        });
        text
    }

    /// The text if it exists already (a flat string or a flattened node).
    fn ready_text(&self) -> Option<&str> {
        match &self.repr {
            Repr::Flat(text) => Some(text),
            Repr::Node(node) => node.flat.get().map(|text| &**text),
        }
    }

    /// Byte length of the UTF-8 storage form, without flattening.
    #[inline]
    pub fn len(&self) -> usize {
        match &self.repr {
            Repr::Flat(text) => text.len(),
            Repr::Node(node) => node.byte_len,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Length in UTF-16 code units (`String.prototype.length`), O(1): an ASCII flat
    /// string has the byte length, every node (rope or born-flat non-ASCII text)
    /// caches it, so nothing is flattened or rescanned.
    #[inline]
    pub fn len16(&self) -> usize {
        match &self.repr {
            Repr::Flat(text) => text.len(),
            Repr::Node(node) => node.len16,
        }
    }

    /// The one flat-string constructor. ASCII text stays a bare `Rc<str>`;
    /// anything else becomes a node born flattened, so its UTF-16 length is
    /// computed once, here, instead of on every `len16` call.
    fn from_rc(text: Rc<str>) -> ZStr {
        if text.is_ascii() {
            return ZStr {
                repr: Repr::Flat(text),
            };
        }
        let byte_len = text.len();
        let first_low = text.chars().next().is_some_and(is_lone_low);
        let last_high = text.chars().next_back().is_some_and(is_lone_high);
        ZStr {
            repr: Repr::Node(Rc::new(Node {
                len16: wtf16::len16(&text),
                flat: OnceCell::from(text),
                units: OnceCell::new(),
                children: Cell::new(None),
                byte_len,
                first_low,
                last_high,
            })),
        }
    }

    /// Whether every code point is ASCII. O(1): a string is ASCII exactly when
    /// its UTF-16 length equals its UTF-8 byte length.
    #[inline]
    pub fn is_ascii_text(&self) -> bool {
        self.len16() == self.len()
    }

    /// The UTF-16 code unit at `index` (`charCodeAt` without the number
    /// coercion), or `None` when `index >= len16()`. The single owner of
    /// "code unit at an index".
    ///
    /// O(1) for an ASCII string (flat, or a rope node once flattened -- the
    /// first read of a node flattens it, as every other byte read does). Any
    /// other string is indexed by its first read, and a read then costs a short
    /// walk; an index past the end is rejected in O(1) either way.
    pub fn unit_at(&self, index: usize) -> Option<u16> {
        if index >= self.len16() {
            return None;
        }
        let text = self.as_str();
        if self.is_ascii_text() {
            return text.as_bytes().get(index).map(|&byte| u16::from(byte));
        }
        let place = self.place_of(index);
        wtf16::encode(&text[place.byte..]).nth(usize::from(place.second))
    }

    /// Where the code unit `index` is; the end of the text for one past the end.
    pub(crate) fn place_of(&self, index: usize) -> unit_index::Place {
        let text = self.as_str();
        if index >= self.len16() {
            return unit_index::Place { byte: text.len(), second: false };
        }
        match &self.repr {
            Repr::Node(node) if !self.is_ascii_text() => {
                if unit_index::UnitIndex::worth_it(node.len16) {
                    let units = node.units.get_or_init(|| unit_index::UnitIndex::of(text, node.len16));
                    units.place(text, index)
                } else {
                    unit_index::walk(text, 0, index)
                }
            }
            _ => unit_index::Place { byte: index, second: false },
        }
    }

    /// The code unit that the character at `byte` starts at.
    pub(crate) fn unit_of_byte(&self, byte: usize) -> usize {
        let text = self.as_str();
        match &self.repr {
            Repr::Node(node) if !self.is_ascii_text() => {
                if unit_index::UnitIndex::worth_it(node.len16) {
                    let units = node.units.get_or_init(|| unit_index::UnitIndex::of(text, node.len16));
                    units.unit_of(text, byte)
                } else {
                    wtf16::len16(&text[..byte])
                }
            }
            _ => byte,
        }
    }

    /// Whether this text may match a half of a character: it begins with a lone
    /// low surrogate or ends with a lone high one. Any other text occurs in a
    /// string exactly where its UTF-8 bytes do.
    pub fn matches_halves(&self) -> bool {
        self.starts_with_lone_low() || self.ends_with_lone_high()
    }

    /// Whether the last scalar stands for a lone high surrogate.
    fn ends_with_lone_high(&self) -> bool {
        match &self.repr {
            Repr::Flat(_) => false,
            Repr::Node(node) => node.last_high,
        }
    }

    /// Whether the first scalar stands for a lone low surrogate.
    fn starts_with_lone_low(&self) -> bool {
        match &self.repr {
            Repr::Flat(_) => false,
            Repr::Node(node) => node.first_low,
        }
    }

    /// `self + other` with JavaScript semantics: the one concatenation
    /// constructor of the engine.
    ///
    /// O(1) and copy-free once the result reaches [`ROPE_MIN_BYTES`]; a lone
    /// high surrogate meeting a lone low one merges eagerly into a flat result.
    pub fn concat(&self, other: &ZStr) -> ZStr {
        if other.is_empty() {
            return self.clone();
        }
        if self.is_empty() {
            return other.clone();
        }
        if self.ends_with_lone_high() && other.starts_with_lone_low() {
            return ZStr::from(wtf16::concat(self.as_str(), other.as_str()));
        }
        let byte_len = self.len() + other.len();
        if byte_len < ROPE_MIN_BYTES {
            let joined = wtf16::concat_rc(self.as_str(), other.as_str());
            if self.is_ascii_text() && other.is_ascii_text() {
                return ZStr { repr: Repr::Flat(joined) };
            }
            return ZStr::from_rc(joined);
        }
        let first_low = self.starts_with_lone_low();
        let last_high = other.ends_with_lone_high();
        ZStr {
            repr: Repr::Node(Rc::new(Node {
                flat: OnceCell::new(),
                units: OnceCell::new(),
                len16: self.len16() + other.len16(),
                children: Cell::new(Some((self.clone(), other.clone()))),
                byte_len,
                first_low,
                last_high,
            })),
        }
    }

    /// Bytes this string occupies on its own, for allocation accounting: the
    /// text for a flat string, the node for an unflattened rope (its operands
    /// are separate strings, charged when they were interned or not at all),
    /// and both for a flattened rope.
    pub fn footprint(&self) -> usize {
        match &self.repr {
            Repr::Flat(text) => text.len(),
            Repr::Node(node) => match node.flat.get() {
                Some(text) => NODE_BYTES + text.len(),
                None => NODE_BYTES,
            },
        }
    }
}

impl Deref for ZStr {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for ZStr {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for ZStr {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for ZStr {
    #[inline]
    fn from(text: &str) -> Self {
        ZStr::from_rc(Rc::from(text))
    }
}

impl From<String> for ZStr {
    #[inline]
    fn from(text: String) -> Self {
        ZStr::from_rc(Rc::from(text))
    }
}

impl From<Rc<str>> for ZStr {
    #[inline]
    fn from(data: Rc<str>) -> Self {
        ZStr::from_rc(data)
    }
}

impl From<&String> for ZStr {
    #[inline]
    fn from(text: &String) -> Self {
        ZStr::from_rc(Rc::from(text.as_str()))
    }
}

impl PartialEq for ZStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.as_str() == other.as_str()
    }
}

impl Eq for ZStr {}

impl PartialOrd for ZStr {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ZStr {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl PartialEq<str> for ZStr {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.len() == other.len() && self.as_str() == other
    }
}

impl PartialEq<&str> for ZStr {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.len() == other.len() && self.as_str() == *other
    }
}

impl Hash for ZStr {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl fmt::Display for ZStr {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

impl fmt::Debug for ZStr {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

mod unit_index;

#[cfg(test)]
mod tests;
