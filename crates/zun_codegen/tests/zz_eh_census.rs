//! Measurement-only (ignored): census of the exception-region shapes in the corpus
//! that `zz_eligibility_census` uses. Reports, over every unique method that has a
//! handler and separately over the loop methods: handler counts, kind (typed catch,
//! catch-all, finally), nesting depth, the form of every `throw` operand, rethrows,
//! and how many protected fragments each `finally` handler covers (the compiler
//! already inlines a `finally` body on each normal exit, so the IL handler is the
//! exceptional copy only).
//!
//! Run: `cargo test --release -p zun_codegen --test zz_eh_census -- --ignored --nocapture`

use std::collections::{BTreeMap, HashSet};

use zun_il::{decode_all, Opcode, Operand};
use zun_module::{HandlerKind, Module};

#[derive(Default)]
struct Tally {
    methods: usize,
    handlers: BTreeMap<usize, usize>,
    kinds: BTreeMap<&'static str, usize>,
    depth: BTreeMap<usize, usize>,
    throw_forms: BTreeMap<&'static str, usize>,
    rethrow_in_catch: usize,
    finally_methods: usize,
    catch_only_methods: usize,
    finally_fragments: BTreeMap<usize, usize>,
    mix: BTreeMap<String, usize>,
    rejected_by_gate: usize,
    /// Methods whose only blocker besides the region gate is nothing (they would compile).
    would_compile: usize,
    /// Of those, how many the gate still declines.
    would_compile_declined: usize,
    /// Methods eligible now (no rejection at all).
    eligible_now: usize,
    /// Other blockers (all except the region marker) by method count.
    other_blockers: BTreeMap<String, usize>,
}

#[test]
#[ignore]
fn exception_region_census() {
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    files.extend(glob_ts("../../tests", true));
    files.extend(glob_ts("../../bench", false));
    files.extend(glob_ts("../../bench/dotnet", false));
    files.extend(glob_ts("../../../rts/bench", false));
    let mut seen: HashSet<(String, usize)> = HashSet::new();
    let mut all = Tally::default();
    let mut loops = Tally::default();
    let (mut total, mut total_loops) = (0usize, 0usize);
    for path in &files {
        let Ok(src) = std::fs::read_to_string(path) else { continue };
        let Ok(module) = zun_compiler::compile(&src) else { continue };
        let module = Module::read(&module.write()).expect("round-trip");
        let rej = zun_codegen::method_rejections(&module, true, true);
        for (i, method) in module.tables.method_defs.iter().enumerate() {
            if method.body_offset == u32::MAX {
                continue;
            }
            let Ok(body) = zun_module::read_body(&module.code, method.body_offset) else { continue };
            let name = module.strings.get(method.name).to_string();
            if !seen.insert((name, body.code.len())) {
                continue;
            }
            let Ok(instrs) = decode_all(body.code) else { continue };
            let has_loop = instrs.iter().any(|i| {
                matches!(i.operand, Operand::Branch(d) if d < 0)
                    && matches!(i.opcode, Opcode::Branch | Opcode::BranchTrue | Opcode::BranchFalse)
            });
            total += 1;
            total_loops += has_loop as usize;
            if body.handlers.is_empty() {
                continue;
            }
            let rejected_by_gate = rej
                .get(&(i as u32 + 1))
                .is_some_and(|r| r.contains("exception region"));
            let others: Vec<String> = zun_codegen::method_blockers(&module, i as u32 + 1)
                .into_iter()
                .filter(|b| b != "has exception region")
                .collect();
            let eligible_now = !rej.contains_key(&(i as u32 + 1));
            for (tally, take) in [(&mut all, true), (&mut loops, has_loop)] {
                if !take {
                    continue;
                }
                record(tally, &body, &instrs, rejected_by_gate);
                tally.eligible_now += eligible_now as usize;
                if others.is_empty() {
                    tally.would_compile += 1;
                    tally.would_compile_declined += rejected_by_gate as usize;
                }
                for b in &others {
                    *tally.other_blockers.entry(b.clone()).or_default() += 1;
                }
            }
        }
    }
    eprintln!("=== exception-region census ===");
    eprintln!("unique methods: {total}  loop methods: {total_loops}");
    for (title, t) in [("ALL methods with handlers", &all), ("LOOP methods with handlers", &loops)] {
        eprintln!("--- {title}: {} methods ({} declined by the region gate) ---", t.methods, t.rejected_by_gate);
        eprintln!("  methods with a finally: {}   catch-only: {}", t.finally_methods, t.catch_only_methods);
        eprintln!("  handler records per method: {:?}", t.handlers);
        eprintln!("  handler kinds (records): {:?}", t.kinds);
        eprintln!("  try nesting depth (methods at max depth): {:?}", t.depth);
        eprintln!("  throw operand forms: {:?}", t.throw_forms);
        eprintln!("  methods with a rethrow in a catch: {}", t.rethrow_in_catch);
        eprintln!("  protected fragments per finally handler: {:?}", t.finally_fragments);
        eprintln!("  shape mix: {:?}", t.mix);
        eprintln!(
            "  eligible now: {}   no blocker besides the region marker: {} (still declined by the gate: {})",
            t.eligible_now, t.would_compile, t.would_compile_declined
        );
        let mut others: Vec<_> = t.other_blockers.iter().collect();
        others.sort_by_key(|(_, c)| std::cmp::Reverse(**c));
        for (b, c) in others.into_iter().take(14) {
            eprintln!("    {c:>4}  {}", b.split(" at ").next().unwrap_or(b));
        }
    }
}

fn record(t: &mut Tally, body: &zun_module::MethodBody<'_>, instrs: &[zun_il::Instruction], rejected: bool) {
    t.methods += 1;
    t.rejected_by_gate += rejected as usize;
    *t.handlers.entry(body.handlers.len()).or_default() += 1;
    let mut has_finally = false;
    let mut typed = false;
    let mut catch_all = false;
    for h in &body.handlers {
        let k = match (h.kind, h.catch_type) {
            (HandlerKind::Finally, _) => {
                has_finally = true;
                "finally"
            }
            (HandlerKind::Catch, Some(_)) => {
                typed = true;
                "typed catch"
            }
            (HandlerKind::Catch, None) => {
                catch_all = true;
                "catch-all"
            }
        };
        *t.kinds.entry(k).or_default() += 1;
    }
    if has_finally {
        t.finally_methods += 1;
    } else {
        t.catch_only_methods += 1;
    }
    // Nesting depth over the distinct try intervals (strict containment).
    let mut intervals: Vec<(u32, u32)> = body.handlers.iter().map(|h| (h.try_start, h.try_end)).collect();
    intervals.sort_unstable();
    intervals.dedup();
    let depth = intervals
        .iter()
        .map(|a| intervals.iter().filter(|b| *b != a && b.0 <= a.0 && a.1 <= b.1).count() + 1)
        .max()
        .unwrap_or(0);
    *t.depth.entry(depth).or_default() += 1;
    // Fragments per finally handler: records sharing one handler_start.
    let mut per_handler: BTreeMap<u32, usize> = BTreeMap::new();
    for h in body.handlers.iter().filter(|h| h.kind == HandlerKind::Finally) {
        *per_handler.entry(h.handler_start).or_default() += 1;
    }
    for n in per_handler.values() {
        *t.finally_fragments.entry(*n).or_default() += 1;
    }
    // Throw operand forms and rethrow-in-catch.
    let catch_slots: Vec<u16> = {
        let mut offs = BTreeMap::new();
        let mut off = 0u32;
        for ins in instrs {
            offs.insert(off, *ins);
            off += ins.encoded_len() as u32;
        }
        body.handlers
            .iter()
            .filter(|h| h.kind == HandlerKind::Catch)
            .filter_map(|h| match offs.get(&h.handler_start) {
                Some(i) if i.opcode == Opcode::StoreLocal => match i.operand {
                    Operand::Local(s) => Some(s),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    };
    let mut rethrow = false;
    let mut prev: Option<zun_il::Instruction> = None;
    for ins in instrs {
        if ins.opcode == Opcode::Throw {
            let form = match prev {
                Some(p) if p.opcode == Opcode::NewObj => "fresh NewObj",
                Some(p) if p.opcode == Opcode::LoadLocal => {
                    if matches!(p.operand, Operand::Local(s) if catch_slots.contains(&s)) {
                        rethrow = true;
                        "catch variable (rethrow)"
                    } else {
                        "other local"
                    }
                }
                Some(p) if matches!(p.opcode, Opcode::Call | Opcode::CallVirt | Opcode::CallBuiltin) => "call result",
                Some(p) if p.opcode == Opcode::ConstStr => "string literal",
                _ => "other",
            };
            *t.throw_forms.entry(form).or_default() += 1;
        }
        prev = Some(*ins);
    }
    t.rethrow_in_catch += rethrow as usize;
    let mix = format!(
        "{}{}{}",
        if typed { "typed " } else { "" },
        if catch_all { "catch-all " } else { "" },
        if has_finally { "finally" } else { "" }
    );
    *t.mix.entry(mix.trim().to_string()).or_default() += 1;
}

fn glob_ts(root: &str, recurse: bool) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(root)];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if recurse {
                    stack.push(path);
                }
            } else if path.extension().and_then(|e| e.to_str()) == Some("ts") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}
