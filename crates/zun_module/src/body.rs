//! Method body framing inside the code section.
//!
//! `MethodDef::body_offset` points at a small fixed header followed by the ZIL
//! bytes (the phase-1 equivalent of the CLR's tiny/fat body headers):
//!
//! ```text
//! offset  size  field
//!      0     2  parameter count (u16, little-endian)
//!      2     2  local slot count including parameters (u16, little-endian)
//!      4     1  flags (bit 0: returns a value; bit 1: local 0 is the closure
//!               environment; bit 2: declares a hidden `this` parameter; bit 3:
//!               a closure with a rest parameter; bit 7: bits 2-3 are recorded)
//!      5     1  return value-type code (opaque to this crate)
//!      6     2  reserved (zero)
//!      8     4  code length in bytes (u32, little-endian)
//!     12     local_count  one value-type code per local slot (opaque bytes)
//!      …     …  ZIL instruction bytes
//! ```
//!
//! Parameters occupy the leading `param_count` local slots. The per-local and
//! return **value-type codes** are opaque bytes here — the compiler and the
//! typed JIT interpret them (as `zun_il::JitKind`) so the backend knows each
//! slot's machine type without re-deriving it. This is the body's standing in
//! for a signature.
//!
//! # Who pushes the arguments ([`MethodBody::closure_env`])
//!
//! For an ordinary method a caller pushes exactly `param_count` arguments. A
//! **closure** method is different: its local 0 is the capture environment,
//! which the *function value* carries, not the call site. `param_count`
//! counts that slot (`zun_ilgen` writes `closure.param_count + 1`), so a call
//! site pushes `param_count - 1` arguments and the handle supplies the rest.
//!
//! This is the same arrangement `callvirt` already uses for `this`: the
//! receiver is a hidden leading parameter that the dispatched-on value
//! provides. Making it a *flag* rather than a convention inferred from the
//! method's name or table position is what lets the verifier — which sees only
//! the module — compute the right stack height (see
//! `crate::stack_effect::stack_effect`).
//!
//! Bit 1 is a previously unused bit of an existing byte, so a module written
//! before the flag existed reads back `closure_env: false`, which is the
//! correct answer for every method such a module could contain: nothing could
//! emit a concrete-token `call.indirect` at a closure method, because the
//! interpreter rejected that shape outright.

use crate::ReadError;
use zun_metadata::Token;

// # Static facts ([`BodyFacts`])
//
// Whether a method declares a hidden receiver and whether a closure packs a
// rest parameter used to be read back out of the method's *name* (`@this`,
// `@rest>`). The name is a string any program can influence, and reading it
// costs a heap fetch and a scan wherever it is asked. The compiler knows both
// facts structurally, so it records them here.
//
// Bit 7 says the facts are recorded. A module written before they existed has
// it clear -- for every body, since the bits were always zero -- and the
// runtime then falls back to the name rule in [`BodyFacts::from_legacy_name`],
// which is the only place that rule now lives. So an old `.zm` and an old
// prelude cache still run correctly; they just keep the name-derived answer.

const HEADER_LEN: usize = 12;
const FLAG_RETURNS_VALUE: u8 = 0b0000_0001;
/// Local 0 is the closure capture environment, supplied by the function value
/// rather than pushed by the call site. See the module docs.
const FLAG_CLOSURE_ENV: u8 = 0b0000_0010;
/// The method declares a hidden leading receiver parameter its caller supplies.
const FLAG_DECLARES_THIS: u8 = 0b0000_0100;
/// The method is a closure whose last user parameter is a rest parameter.
const FLAG_CLOSURE_REST: u8 = 0b0000_1000;
/// Bits 2 and 3 are recorded by the compiler and authoritative.
const FLAG_FACTS_RECORDED: u8 = 0b1000_0000;
const HANDLER_RECORD_LEN: usize = 24;

/// The kind of transfer performed when a protected region is unwound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerKind {
    /// Transfer to a typed catch handler.
    Catch,
    /// Transfer to a finally handler without matching a type.
    Finally,
}

/// A half-open protected IL interval and its handler target.
///
/// Offsets are relative to the method's instruction stream, not the enclosing
/// module. `catch_type` is null for finally handlers and for catch-all catches;
/// otherwise it identifies the error type for a typed catch handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExceptionHandler {
    pub try_start: u32,
    pub try_end: u32,
    pub handler_start: u32,
    pub handler_end: u32,
    pub kind: HandlerKind,
    pub catch_type: Option<Token>,
}

/// Static facts about a method that are not recoverable from its code.
///
/// Recorded by the compiler in the body header; see the notes above. Everything
/// else a runtime wants to know about a method (generator, async start,
/// instance method, rest signature) is a property of its code or metadata and
/// is cached by the runtime, not stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BodyFacts {
    /// The method takes a hidden leading receiver (`this`) parameter.
    pub declares_this: bool,
    /// The method is a closure with a rest parameter, so a dynamic call packs
    /// its trailing arguments into an array.
    pub closure_rest: bool,
}

impl BodyFacts {
    /// The facts of a module that predates the header bits, read from the
    /// method name. This is the single remaining copy of that rule; it only
    /// runs for a body whose facts are not recorded.
    pub fn from_legacy_name(name: &str) -> Self {
        Self {
            declares_this: name.contains("@this"),
            closure_rest: name.ends_with("@rest>"),
        }
    }
}

/// A method body: its frame requirements, value-type codes, and code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodBody<'a> {
    /// Number of leading local slots that are parameters (the method's arity).
    pub param_count: u16,
    /// Total number of local slots the frame needs (parameters included).
    pub local_count: u16,
    /// Whether the method returns a value (its `ret` leaves one on the stack).
    pub returns_value: bool,
    /// Opaque value-type code of the return value.
    pub return_kind: u8,
    /// Local 0 is the closure capture environment, which the function value
    /// supplies; a call site pushes `param_count - 1` arguments. See the
    /// module docs for why this is a flag and not a naming convention.
    pub closure_env: bool,
    /// The compiler-recorded static facts, or `None` for a body written
    /// before they existed (the reader then falls back to the name).
    pub facts: Option<BodyFacts>,
    /// Opaque value-type code per local slot (`local_count` bytes).
    pub local_kinds: &'a [u8],
    /// Exception regions attached to this method body.
    pub handlers: Vec<ExceptionHandler>,
    /// The ZIL instruction bytes.
    pub code: &'a [u8],
}

/// Append a framed method body to `code_section`, returning its offset for
/// `MethodDef::body_offset`. `local_kinds` must have `local_count` entries.
pub fn write_body(
    code_section: &mut Vec<u8>,
    param_count: u16,
    local_count: u16,
    returns_value: bool,
    return_kind: u8,
    local_kinds: &[u8],
    code: &[u8],
) -> u32 {
    write_body_with_handlers(
        code_section,
        param_count,
        local_count,
        returns_value,
        return_kind,
        local_kinds,
        code,
        &[],
    )
}

/// Append a method body with protected regions to `code_section`.
#[allow(clippy::too_many_arguments)] // mirrors the on-disk method-body header fields
pub fn write_body_with_handlers(
    code_section: &mut Vec<u8>,
    param_count: u16,
    local_count: u16,
    returns_value: bool,
    return_kind: u8,
    local_kinds: &[u8],
    code: &[u8],
    handlers: &[ExceptionHandler],
) -> u32 {
    write_body_full(
        code_section,
        param_count,
        local_count,
        returns_value,
        return_kind,
        local_kinds,
        code,
        handlers,
        false,
        None,
    )
}

/// Append a **closure** method body: local 0 is the capture environment, so a
/// call site pushes `param_count - 1` arguments and the function value
/// supplies the first. See the module docs.
#[allow(clippy::too_many_arguments)] // mirrors the on-disk method-body header fields
pub fn write_closure_body_with_handlers(
    code_section: &mut Vec<u8>,
    param_count: u16,
    local_count: u16,
    returns_value: bool,
    return_kind: u8,
    local_kinds: &[u8],
    code: &[u8],
    handlers: &[ExceptionHandler],
) -> u32 {
    assert!(
        param_count >= 1,
        "a closure body's local 0 is the environment, so param_count counts it"
    );
    write_body_full(
        code_section,
        param_count,
        local_count,
        returns_value,
        return_kind,
        local_kinds,
        code,
        handlers,
        true,
        None,
    )
}

/// Append a body that records its [`BodyFacts`]. `closure_env` is as in
/// [`write_closure_body_with_handlers`]; `facts: None` writes a legacy body.
#[allow(clippy::too_many_arguments)] // mirrors the on-disk method-body header fields
pub fn write_body_with_facts(
    code_section: &mut Vec<u8>,
    param_count: u16,
    local_count: u16,
    returns_value: bool,
    return_kind: u8,
    local_kinds: &[u8],
    code: &[u8],
    handlers: &[ExceptionHandler],
    closure_env: bool,
    facts: Option<BodyFacts>,
) -> u32 {
    assert!(
        !closure_env || param_count >= 1,
        "a closure body's local 0 is the environment, so param_count counts it"
    );
    write_body_full(
        code_section,
        param_count,
        local_count,
        returns_value,
        return_kind,
        local_kinds,
        code,
        handlers,
        closure_env,
        facts,
    )
}

#[allow(clippy::too_many_arguments)] // mirrors the on-disk method-body header fields
fn write_body_full(
    code_section: &mut Vec<u8>,
    param_count: u16,
    local_count: u16,
    returns_value: bool,
    return_kind: u8,
    local_kinds: &[u8],
    code: &[u8],
    handlers: &[ExceptionHandler],
    closure_env: bool,
    facts: Option<BodyFacts>,
) -> u32 {
    debug_assert_eq!(local_kinds.len(), local_count as usize);
    assert!(handlers.len() <= u16::MAX as usize);
    for handler in handlers {
        assert!(handler.try_start < handler.try_end);
        assert!(handler.handler_start < handler.handler_end);
        assert!(handler.try_end as usize <= code.len());
        assert!(handler.handler_end as usize <= code.len());
        if handler.kind == HandlerKind::Finally {
            assert!(handler.catch_type.is_none());
        }
    }
    let offset = code_section.len() as u32;
    code_section.extend_from_slice(&param_count.to_le_bytes());
    code_section.extend_from_slice(&local_count.to_le_bytes());
    let mut flags = if returns_value { FLAG_RETURNS_VALUE } else { 0 };
    if closure_env {
        flags |= FLAG_CLOSURE_ENV;
    }
    if let Some(facts) = facts {
        flags |= FLAG_FACTS_RECORDED;
        if facts.declares_this {
            flags |= FLAG_DECLARES_THIS;
        }
        if facts.closure_rest {
            flags |= FLAG_CLOSURE_REST;
        }
    }
    code_section.push(flags);
    code_section.push(return_kind);
    code_section.extend_from_slice(&(handlers.len() as u16).to_le_bytes());
    code_section.extend_from_slice(&(code.len() as u32).to_le_bytes());
    code_section.extend_from_slice(local_kinds);
    for handler in handlers {
        code_section.extend_from_slice(&handler.try_start.to_le_bytes());
        code_section.extend_from_slice(&handler.try_end.to_le_bytes());
        code_section.extend_from_slice(&handler.handler_start.to_le_bytes());
        code_section.extend_from_slice(&handler.handler_end.to_le_bytes());
        code_section.push(match handler.kind {
            HandlerKind::Catch => 0,
            HandlerKind::Finally => 1,
        });
        code_section.extend_from_slice(&[0, 0, 0]);
        code_section.extend_from_slice(&handler.catch_type.map_or(0, Token::to_raw).to_le_bytes());
    }
    code_section.extend_from_slice(code);
    offset
}

impl crate::Module {
    /// The static facts of method `rid`: the compiler-recorded ones when the
    /// body carries them, else the legacy name rule. `None` for an rid that is
    /// not a method. Reads only the 12-byte header, never the handler table.
    ///
    /// This is the one entry point the runtime uses for these facts; callers
    /// that run per call cache the result per rid (the interpreter's
    /// `PreparedMethod`).
    pub fn method_facts(&self, rid: u32) -> Option<BodyFacts> {
        let method = self
            .tables
            .method_defs
            .get((rid as usize).wrapping_sub(1))?;
        if method.body_offset != u32::MAX {
            let flags = *self.code.get(method.body_offset as usize + 4)?;
            if flags & FLAG_FACTS_RECORDED != 0 {
                return Some(BodyFacts {
                    declares_this: flags & FLAG_DECLARES_THIS != 0,
                    closure_rest: flags & FLAG_CLOSURE_REST != 0,
                });
            }
        }
        Some(BodyFacts::from_legacy_name(self.strings.get(method.name)))
    }
}

/// Read the framed method body starting at `offset` in the code section.
pub fn read_body(code_section: &[u8], offset: u32) -> Result<MethodBody<'_>, ReadError> {
    let start = offset as usize;
    let header = code_section
        .get(start..start + HEADER_LEN)
        .ok_or(ReadError::Truncated)?;
    let param_count = u16::from_le_bytes(header[..2].try_into().unwrap());
    let local_count = u16::from_le_bytes(header[2..4].try_into().unwrap());
    let returns_value = header[4] & FLAG_RETURNS_VALUE != 0;
    let closure_env = header[4] & FLAG_CLOSURE_ENV != 0;
    let facts = (header[4] & FLAG_FACTS_RECORDED != 0).then(|| BodyFacts {
        declares_this: header[4] & FLAG_DECLARES_THIS != 0,
        closure_rest: header[4] & FLAG_CLOSURE_REST != 0,
    });
    let return_kind = header[5];
    let handler_count = u16::from_le_bytes(header[6..8].try_into().unwrap()) as usize;
    let code_len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;

    let kinds_start = start + HEADER_LEN;
    let local_kinds = code_section
        .get(kinds_start..kinds_start + local_count as usize)
        .ok_or(ReadError::Truncated)?;
    let handlers_start = kinds_start + local_count as usize;
    let handlers_bytes = handler_count
        .checked_mul(HANDLER_RECORD_LEN)
        .ok_or(ReadError::Truncated)?;
    let handlers_slice = code_section
        .get(handlers_start..handlers_start + handlers_bytes)
        .ok_or(ReadError::Truncated)?;
    let mut handlers = Vec::with_capacity(handler_count);
    for record in handlers_slice.as_chunks::<HANDLER_RECORD_LEN>().0 {
        let try_start = u32::from_le_bytes(record[0..4].try_into().unwrap());
        let try_end = u32::from_le_bytes(record[4..8].try_into().unwrap());
        let handler_start = u32::from_le_bytes(record[8..12].try_into().unwrap());
        let handler_end = u32::from_le_bytes(record[12..16].try_into().unwrap());
        let kind = match record[16] {
            0 => HandlerKind::Catch,
            1 => HandlerKind::Finally,
            _ => return Err(ReadError::InvalidHandler),
        };
        let raw_type = u32::from_le_bytes(record[20..24].try_into().unwrap());
        let catch_type = if raw_type == 0 {
            None
        } else {
            Some(Token::from_raw(raw_type))
        };
        if try_start >= try_end
            || handler_start >= handler_end
            || try_end as usize > code_len
            || handler_end as usize > code_len
        {
            return Err(ReadError::InvalidHandler);
        }
        if kind == HandlerKind::Finally && catch_type.is_some() {
            return Err(ReadError::InvalidHandler);
        }
        handlers.push(ExceptionHandler {
            try_start,
            try_end,
            handler_start,
            handler_end,
            kind,
            catch_type,
        });
    }
    let code_start = handlers_start + handlers_bytes;
    let code = code_section
        .get(code_start..code_start + code_len)
        .ok_or(ReadError::Truncated)?;
    Ok(MethodBody {
        param_count,
        local_count,
        returns_value,
        return_kind,
        closure_env,
        facts,
        local_kinds,
        handlers,
        code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_read_roundtrip() {
        let mut section = Vec::new();
        let off_a = write_body(&mut section, 2, 3, true, 9, &[2, 2, 9], &[0x00, 0x63]);
        let off_b = write_body(&mut section, 0, 0, false, 255, &[], &[0x63]);

        let a = read_body(&section, off_a).unwrap();
        assert_eq!(a.param_count, 2);
        assert_eq!(a.local_count, 3);
        assert!(a.returns_value);
        assert_eq!(a.return_kind, 9);
        assert_eq!(a.local_kinds, &[2, 2, 9]);
        assert_eq!(a.code, &[0x00, 0x63]);

        let b = read_body(&section, off_b).unwrap();
        assert_eq!(b.param_count, 0);
        assert_eq!(b.local_count, 0);
        assert!(!b.returns_value);
        assert_eq!(b.code, &[0x63]);
    }

    /// The `closure_env` flag survives a write/read round trip, and an
    /// ordinary body reads back `false`.
    ///
    /// The flag is what tells a reader that local 0 is supplied by the function
    /// value rather than the call site, so losing it in the encoding would make
    /// every concrete-token `call.indirect` at a closure method expect one
    /// argument too many — a stack-height mismatch at verification, or a frame
    /// built one slot out if verification let it through.
    #[test]
    fn the_closure_environment_flag_round_trips() {
        let mut section = Vec::new();
        // One user parameter plus the environment, so param_count is 2.
        let closure =
            write_closure_body_with_handlers(&mut section, 2, 2, true, 9, &[7, 9], &[0x63], &[]);
        let plain = write_body(&mut section, 2, 2, true, 9, &[9, 9], &[0x63]);

        let a = read_body(&section, closure).unwrap();
        assert!(a.closure_env, "the flag must survive the round trip");
        assert_eq!(a.param_count, 2);
        assert!(a.returns_value, "the returns-value bit shares the byte");
        assert_eq!(a.return_kind, 9);
        assert_eq!(a.local_kinds, &[7, 9]);

        let b = read_body(&section, plain).unwrap();
        assert!(!b.closure_env, "an ordinary body carries no environment");
        assert!(b.returns_value);
    }

    /// A body written before the flag existed reads back `closure_env: false`.
    /// Bit 1 of the flags byte was previously always zero, so this is what
    /// every already-built `.zm` module — and every cached prelude — answers,
    /// which is the correct answer for anything such a module can contain.
    #[test]
    fn an_old_body_without_the_flag_reads_as_not_a_closure() {
        let mut section = Vec::new();
        let offset = write_body(&mut section, 1, 1, true, 9, &[9], &[0x63]);
        // Byte 4 is the flags byte; assert the bit really is clear on disk
        // rather than only that the reader says so.
        assert_eq!(section[offset as usize + 4] & 0b0000_0010, 0);
        assert!(!read_body(&section, offset).unwrap().closure_env);
    }

    /// The recorded facts survive a round trip, a body without them reads
    /// back `None`, and bit 7 -- not the fact bits -- is what says "recorded",
    /// so `recorded, both false` is distinguishable from `legacy`.
    #[test]
    fn the_static_facts_round_trip() {
        let mut section = Vec::new();
        let write = |section: &mut Vec<u8>, closure: bool, facts: Option<BodyFacts>| {
            write_body_with_facts(section, 2, 2, true, 9, &[7, 9], &[0x63], &[], closure, facts)
        };
        let this = write(&mut section, false, Some(BodyFacts { declares_this: true, closure_rest: false }));
        let rest = write(&mut section, true, Some(BodyFacts { declares_this: false, closure_rest: true }));
        let both_false = write(&mut section, false, Some(BodyFacts::default()));
        let legacy = write(&mut section, false, None);

        let a = read_body(&section, this).unwrap();
        assert_eq!(a.facts, Some(BodyFacts { declares_this: true, closure_rest: false }));
        assert!(!a.closure_env);
        let b = read_body(&section, rest).unwrap();
        assert_eq!(b.facts, Some(BodyFacts { declares_this: false, closure_rest: true }));
        assert!(b.closure_env, "the closure bit is independent of the fact bits");
        assert_eq!(read_body(&section, both_false).unwrap().facts, Some(BodyFacts::default()));
        let old = read_body(&section, legacy).unwrap();
        assert_eq!(old.facts, None);
        assert_eq!(section[legacy as usize + 4] & 0b1000_1100, 0);
        // The pre-existing fields are untouched by the new bits.
        assert!(a.returns_value && a.param_count == 2 && a.return_kind == 9);
    }

    /// The legacy name rule, kept in one place for modules without the bits.
    #[test]
    fn the_legacy_name_rule_matches_every_marker_position() {
        let f = BodyFacts::from_legacy_name;
        assert!(f("m@this").declares_this);
        assert!(f("m@this@async").declares_this, "a marker anywhere counts, not only a suffix");
        assert!(f("m@static@this").declares_this);
        assert!(f("<closure@3@this>").declares_this);
        assert!(f("<closure@3@this@rest>").closure_rest);
        assert!(!f("<closure@3@this>").closure_rest);
        assert!(!f("plain") .declares_this);
    }

    #[test]
    fn truncated_body_is_rejected() {
        let mut section = Vec::new();
        write_body(&mut section, 0, 1, false, 2, &[2], &[0x00, 0x00, 0x00]);
        section.truncate(section.len() - 1);
        assert!(matches!(read_body(&section, 0), Err(ReadError::Truncated)));
        assert!(matches!(
            read_body(&section, 999),
            Err(ReadError::Truncated)
        ));
    }

    #[test]
    fn handler_regions_roundtrip_with_method_body() {
        let mut section = Vec::new();
        let catch_type = Token::new(zun_metadata::TableKind::TypeDef, 7);
        let offset = write_body_with_handlers(
            &mut section,
            0,
            0,
            false,
            0,
            &[],
            &[0x00, 0x63, 0x63, 0x63],
            &[ExceptionHandler {
                try_start: 0,
                try_end: 2,
                handler_start: 2,
                handler_end: 4,
                kind: HandlerKind::Catch,
                catch_type: Some(catch_type),
            }],
        );
        let body = read_body(&section, offset).unwrap();
        assert_eq!(body.handlers.len(), 1);
        assert_eq!(body.handlers[0].catch_type, Some(catch_type));
    }

    #[test]
    fn invalid_handler_kind_is_rejected() {
        let mut section = Vec::new();
        let offset = write_body_with_handlers(
            &mut section,
            0,
            0,
            false,
            0,
            &[],
            &[0x63, 0x63],
            &[ExceptionHandler {
                try_start: 0,
                try_end: 1,
                handler_start: 1,
                handler_end: 2,
                kind: HandlerKind::Finally,
                catch_type: None,
            }],
        );
        let kind_offset = offset as usize + 12 + 16;
        section[kind_offset] = 2;
        assert!(matches!(
            read_body(&section, offset),
            Err(ReadError::InvalidHandler)
        ));
    }
}
