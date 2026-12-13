//! The frame lines of `Error.stack`, and where in the program a frame is.

use crate::state::{CombinatorKind, ReactionKind};
use crate::{Interp, RunError, Value};
use std::collections::HashMap;
use std::sync::RwLock;

/// The path of the script the process runs, as its stack frames print it.
static SCRIPT_PATH: RwLock<Option<String>> = RwLock::new(None);

/// Name the script whose frames `Error.stack` is about to describe.
pub fn set_script_path(path: impl Into<String>) {
    if let Ok(mut slot) = SCRIPT_PATH.write() {
        *slot = Some(path.into());
    }
}

/// How many frames a stack has at most, as `Error.stackTraceLimit` in Node.
const STACK_FRAMES: usize = 10;

/// The `await` a suspended frame stopped at: it resumes after it.
fn awaiting_pc(pc: usize) -> u32 {
    pc.saturating_sub(1) as u32
}

fn script_path() -> String {
    let path = SCRIPT_PATH.read().ok().and_then(|slot| slot.clone());
    path.unwrap_or_else(|| "<anonymous>".to_string())
}

/// What the debug information of a module says about the program's own source.
#[derive(Debug, Default)]
pub(crate) struct SourceIndex {
    pub(crate) text: String,
    /// The extent of each function and class the program wrote, by rid.
    pub(crate) spans: HashMap<u32, (u32, u32)>,
    /// The offset each line starts at.
    lines: Vec<usize>,
    /// `(pc, offset)` of each method, in `pc` order. An offset past `text` is
    /// of the prelude.
    points: HashMap<u32, Vec<(u32, u32)>>,
}

impl SourceIndex {
    pub(crate) fn of(module: &zun_module::Module) -> Self {
        let text = module.source_text().unwrap_or_default().to_string();
        let mut index = Self {
            lines: std::iter::once(0)
                .chain(text.match_indices('\n').map(|(at, _)| at + 1))
                .collect(),
            ..Self::default()
        };
        for point in &module.sequence_points {
            if point.pc == zun_module::WHOLE_SPAN_PC {
                index
                    .spans
                    .insert(point.method_rid, (point.source_start, point.source_end));
            } else if point.pc < zun_module::DEFAULTED_PARAMS_PC {
                let points = index.points.entry(point.method_rid).or_default();
                points.push((point.pc, point.source_start));
            }
        }
        for points in index.points.values_mut() {
            points.sort_by_key(|&(pc, _)| pc);
        }
        index.text = text;
        index
    }

    /// The line and column, from one, of the instruction at `pc` of `rid`.
    /// Code of the prelude inlined there (the field initializers of `new
    /// Error`) counts as the expression that follows it, which is the `new`.
    fn position(&self, rid: u32, pc: u32) -> Option<(usize, usize)> {
        let points = self.points.get(&rid)?;
        let after = points.partition_point(|&(at, _)| at <= pc);
        let own = |&&(_, offset): &&(u32, u32)| (offset as usize) < self.text.len();
        let (before, rest) = points.split_at(after);
        let at = before.last().filter(own);
        let &(_, offset) = at
            .or_else(|| rest.iter().find(own))
            .or_else(|| before.iter().rev().find(own))?;
        let offset = offset as usize;
        let line = self.lines.partition_point(|&start| start <= offset);
        let before = self.text.get(self.lines[line - 1]..offset)?;
        Some((line, before.encode_utf16().count() + 1))
    }
}

impl Interp<'_> {
    pub(crate) fn source_index(&self) -> &SourceIndex {
        self.source_index.get_or_init(|| SourceIndex::of(self.module))
    }

    /// Render the live activation chain as the frame lines of an `Error.stack`
    /// string, innermost first: `    at <fn> (<path>:<line>:<column>)`. Only
    /// what the program wrote has a frame. A module without its source text
    /// (one compiled without the prelude) prints every frame, by offsets.
    pub(crate) fn render_stack_trace(&self) -> String {
        let index = self.source_index();
        let frames = self.call_stack.iter().rev();
        let lines: Vec<String> = if index.text.is_empty() {
            frames
                .map(|frame| match self.module.debug_frame_at(frame.method_rid, frame.pc) {
                    Some(debug) if !debug.method_name.is_empty() => match debug.source_span {
                        Some((start, end)) => {
                            format!("    at {} ({start}..{end})", debug.method_name)
                        }
                        None => format!("    at {}", debug.method_name),
                    },
                    _ => "    at <anonymous>".to_string(),
                })
                .collect()
        } else {
            let mut lines: Vec<String> = frames
                .filter_map(|frame| self.frame_line(frame.method_rid, frame.pc, ""))
                .take(STACK_FRAMES)
                .collect();
            self.push_awaiting_frames(&mut lines);
            lines
        };
        lines.join("\n")
    }

    /// The line of one frame, `None` for code the program did not write.
    fn frame_line(&self, rid: u32, pc: u32, mark: &str) -> Option<String> {
        if self.is_generated_method(rid) {
            return Some("    at eval (<anonymous>)".to_string());
        }
        let index = self.source_index();
        let name = self.method_name(rid);
        let of_module = name == "<main>";
        if !of_module && !index.spans.contains_key(&rid) {
            return None;
        }
        let (line, column) = index.position(rid, pc)?;
        let path = script_path();
        Some(match self.frame_name(rid, name) {
            Some(name) => format!("    at {mark}{name} ({path}:{line}:{column})"),
            None if of_module && mark.is_empty() => {
                format!("    at <anonymous> ({path}:{line}:{column})")
            }
            None => format!("    at {mark}{path}:{line}:{column}"),
        })
    }

    /// `at async f`: the functions that await the one being resumed, each found
    /// through the only reaction its callee's promise has.
    fn push_awaiting_frames(&self, lines: &mut Vec<String>) {
        let state = &self.async_state;
        let mut next = state.resumed.last().copied();
        // Functions of the prelude have no line, so the hops are bounded apart.
        for _ in 0..STACK_FRAMES * 8 {
            let Some(waiter) = next.filter(|_| lines.len() < STACK_FRAMES) else {
                return;
            };
            let Some(waiter) = state.promises.sole_waiter(waiter) else {
                return;
            };
            if let Some(parked) = state.parked.get(&waiter) {
                let frame = &parked.frame;
                lines.extend(self.frame_line(frame.method_rid, awaiting_pc(frame.pc), "async "));
                return;
            }
            let Some(reaction) = state.reactions.get(&waiter) else {
                return;
            };
            let target = match &reaction.kind {
                ReactionKind::AsyncStep { generator } => {
                    let at = crate::collections::object(generator).and_then(|generator| {
                        zun_gc::with_current_heap(|heap| {
                            let frame = heap.generator_state(generator)?.frame.as_ref()?;
                            Some((frame.method_rid, awaiting_pc(frame.pc)))
                        })
                    });
                    lines.extend(at.and_then(|(rid, pc)| self.frame_line(rid, pc, "async ")));
                    &reaction.target
                }
                ReactionKind::Combinator { aggregate, index } => {
                    let Some(aggregate) = state.aggregates.get(*aggregate) else {
                        return;
                    };
                    let name = match aggregate.kind {
                        CombinatorKind::All => "all",
                        CombinatorKind::AllSettled => "allSettled",
                        CombinatorKind::Any => "any",
                        CombinatorKind::Race => return,
                    };
                    lines.push(format!("    at async Promise.{name} (index {index})"));
                    &aggregate.target
                }
                _ => return,
            };
            next = crate::collections::object(target).and_then(|target| self.bridged_pid(target));
        }
    }

    fn method_name(&self, rid: u32) -> &str {
        self.module
            .tables
            .method_defs
            .get((rid as usize).wrapping_sub(1))
            .map_or("", |method| self.module.strings.get(method.name))
    }

    /// How a stack names the method: `f`, `C.m`, `new C`. `None` for a
    /// function with no name.
    fn frame_name(&self, rid: u32, name: &str) -> Option<String> {
        // `<closure@38:t@this>` is the function `t`; `m@this` the method `m`.
        let plain = match name.strip_prefix("<closure@") {
            Some(closure) => closure.trim_end_matches('>').split_once(':')?.1,
            None if name.starts_with('<') => return None,
            None => name,
        };
        let plain = plain.split('@').next().filter(|name| !name.is_empty())?;
        let class = self
            .module
            .tables
            .type_defs
            .iter()
            .find(|def| (def.method_start..def.method_end).contains(&rid))
            .map(|def| self.module.strings.get(def.name));
        let written = |word: &str| {
            let index = self.source_index();
            let text = index.spans.get(&rid).and_then(|s| index.text.get(s.0 as usize..s.1 as usize));
            text.is_some_and(|text| text.starts_with(word))
        };
        for (prefix, word) in [("get_", "get "), ("set_", "set ")] {
            if let Some(name) = plain.strip_prefix(prefix).filter(|_| written(word)) {
                return Some(format!("{word}{name}"));
            }
        }
        Some(match class {
            Some(class) if plain == "constructor" => format!("new {class}"),
            Some(class) => format!("{class}.{plain}"),
            None => plain.to_string(),
        })
    }

    /// [`Interp::annotate_error`] for an error that ends the program. An object
    /// is rendered now, while its heap is alive, as `console.log` shows it: the
    /// stack of an error, with the properties the program gave it.
    pub(crate) fn describe_uncaught(&mut self, error: RunError) -> RunError {
        let error = self.annotate_error(error);
        let object = match &error {
            RunError::Thrown(Value::Object(object)) => *object,
            RunError::Thrown(Value::Any(any)) => match any.as_object() {
                // SAFETY: the address of a live object of the current heap.
                Some(address) => unsafe { zun_gc::Obj::from_addr(address as *mut u64) },
                None => return error,
            },
            _ => return error,
        };
        zun_gc::root!(object = object);
        if let Some(text) = self.uncaught_text(&Value::Object(object.get())) {
            crate::errors::remember_thrown_text(object.get().addr() as usize, text);
        }
        RunError::Thrown(Value::Object(object.get()))
    }

    fn uncaught_text(&mut self, value: &Value) -> Option<String> {
        let rid = self.free_function_rid("__zunUncaughtText")?;
        let boxed = zun_gc::with_current_heap_mut(|heap| value.box_any_cell(heap))?;
        match self.call(rid, vec![Value::Any(boxed)], None).ok()? {
            Value::Str(text) => Some(text.to_string()),
            _ => None,
        }
    }
}
