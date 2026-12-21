//! The entry compiled code uses for `lddyn` / `stdyn`.
//!
//! Tier 1 lowers a named dynamic member access as a call into the runtime, and
//! the runtime answers it with the very code the Tier 0 arms run
//! ([`Interp::try_load_dynamic_fast`], [`Interp::op_load_dynamic`] and their
//! store counterparts), not a reimplementation. Two things make that the same
//! computation rather than a lookalike:
//!
//! - **The interpreter is the real one.** The arms read interpreter state a
//!   fresh nested `Interp` does not have (the class getter and symbol-method
//!   tables `classSetMethod` fills while the module runs), so an access answered
//!   on a bare interpreter would differ for a class instance reached through
//!   `any`. [`RunningInterpScope`] publishes the interpreter that handed control
//!   to compiled code, and the access runs on it. With none published (a host
//!   that enters compiled code directly) a bare interpreter answers instead.
//! - **A throw leaves as a value.** The arm is run over a handler-less body, so
//!   a getter, setter or Proxy trap that throws comes back as
//!   `Err(RunError::Thrown(..))` for the caller to hand to its own channel.

use std::cell::Cell;

use zun_il::{Instruction, Opcode, Operand};

use super::*;

/// Whether the host-side lean path of [`dynamic_member_access`] is on. Read once
/// per process: `ZUN_NO_DYN_FASTPATH` set to any value turns it (and the
/// `zun_codegen` lowerings that feed it) off.
fn lean_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ZUN_NO_DYN_FASTPATH").is_none())
}

/// Which named access compiled code asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DynamicAccess {
    /// `lddyn name`: receiver in, property value out.
    Load,
    /// `stdyn name`: receiver and value in, the stored value out.
    Store,
}

thread_local! {
    /// The interpreter that most recently handed control to compiled code and has
    /// not got it back. Null when none has.
    static RUNNING: Cell<*mut Interp<'static>> = const { Cell::new(std::ptr::null_mut()) };
    /// The interpreter whose own collection is in progress, as an address: its
    /// parked side tables are reported by that collection itself, so the copy the
    /// parking scope registers for other collectors must stay silent meanwhile.
    static COLLECTING: Cell<usize> = const { Cell::new(0) };
    /// The [`EvalHost`](super::EvalHost) the run was started with, so a **bare**
    /// interpreter built mid-run inherits it.
    ///
    /// Without this, `bare_interp_with` set `eval_host: None`, and every path
    /// that reaches a bare interpreter — a bridged builtin, a callee the running
    /// interpreter cannot answer for — made `eval` and `new Function` throw
    /// "code generation from strings disallowed" where the same program on Tier
    /// 0 evaluated. That is a tier-visible difference, which the interp/JIT
    /// equivalence rule forbids: what a program answers must not depend on which
    /// tier ran it.
    static EVAL_HOST: Cell<Option<&'static dyn super::EvalHost>> = const { Cell::new(None) };
}

/// Publishes the run's eval host for as long as the scope lives, so a bare
/// interpreter built underneath can answer `new Function` the way the run can.
/// The previous host is restored on drop.
pub(crate) struct EvalHostScope {
    previous: Option<&'static dyn super::EvalHost>,
}

impl EvalHostScope {
    /// # Safety
    /// `host` must outlive the scope. Every caller passes the host of the run
    /// this scope brackets, and the guard clears it on drop, so no bare
    /// interpreter can read it after the run's borrow ends.
    pub(crate) unsafe fn enter(host: Option<&dyn super::EvalHost>) -> Self {
        let host: Option<&'static dyn super::EvalHost> =
            host.map(|host| unsafe { std::mem::transmute::<&dyn super::EvalHost, &'static dyn super::EvalHost>(host) });
        Self {
            previous: EVAL_HOST.with(|cell| cell.replace(host)),
        }
    }
}

impl Drop for EvalHostScope {
    fn drop(&mut self) {
        EVAL_HOST.with(|cell| cell.set(self.previous));
    }
}

/// The published eval host, if a run published one.
pub(crate) fn published_eval_host() -> Option<&'static dyn super::EvalHost> {
    EVAL_HOST.with(Cell::get)
}

/// Publishes an interpreter as the one compiled code runs under, for as long as
/// the scope lives; the previous one is restored on drop.
pub(crate) struct RunningInterpScope {
    previous: *mut Interp<'static>,
}

impl RunningInterpScope {
    /// The interpreter must outlive the scope and must not be used through any
    /// other path while compiled code, which reaches it only by this pointer,
    /// runs (the caller is blocked inside the hook call that scopes this).
    pub(crate) fn enter(interp: &mut Interp<'_>) -> Self {
        let pointer = std::ptr::from_mut(interp).cast::<Interp<'static>>();
        Self {
            previous: RUNNING.with(|cell| cell.replace(pointer)),
        }
    }
}

impl Drop for RunningInterpScope {
    fn drop(&mut self) {
        RUNNING.with(|cell| cell.set(self.previous));
    }
}

/// Marks `interp` as collecting for as long as it lives (see `COLLECTING`).
pub(crate) struct CollectScope {
    previous: usize,
}

impl CollectScope {
    pub(crate) fn enter(interp: &Interp<'_>) -> Self {
        Self {
            previous: COLLECTING.with(|cell| cell.replace(interp as *const Interp<'_> as usize)),
        }
    }
}

impl Drop for CollectScope {
    fn drop(&mut self) {
        COLLECTING.with(|cell| cell.set(self.previous));
    }
}

/// Whether the interpreter at `owner` is running its own collection.
pub(crate) fn is_collecting(owner: *const ()) -> bool {
    COLLECTING.with(Cell::get) == owner as usize
}

/// The interpreter compiled code is running under, when one is published and it
/// runs `module`; `None` for a host that entered compiled code directly (or for
/// another module's interpreter, whose tables are not this module's).
///
/// # Safety
/// The pointer is only non-null while the interpreter that published it is parked
/// in a hook call (see [`RunningInterpScope::enter`]); the caller is that hook
/// call's callee, so it is the only code touching the interpreter, and it must
/// not keep the reference past the call.
pub(crate) unsafe fn running_interp_for<'a>(module: &Module) -> Option<&'a mut Interp<'static>> {
    let running = RUNNING.with(Cell::get);
    if running.is_null() {
        return None;
    }
    let interp = unsafe { &mut *running };
    std::ptr::eq(interp.module, module).then_some(interp)
}

/// Run one named dynamic access on the interpreter compiled code runs under (a
/// bare one over `module` when none is published). `name` is the module
/// string-heap index of the property name, as the instruction operand carries it.
///
/// A throw out of the access (an accessor, a Proxy trap, a `TypeError` for a
/// nullish receiver) is `Err(RunError::Thrown(value))`; the value is not
/// necessarily an object.
pub fn dynamic_member_access(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    output: &mut dyn Output,
    access: DynamicAccess,
    name: u32,
    receiver: Value,
    value: Option<Value>,
) -> Result<Value, RunError> {
    // The common case -- an own data property of a plain object -- needs no
    // interpreter, no operand stack and no published activation: it runs no
    // managed code. Everything else (a getter, a setter, a Proxy, an absent key,
    // a frozen object, a typed instance) is the general arm's, below.
    // (`ZUN_NO_DYN_FASTPATH` turns this off, read once, as `zun_codegen` reads it.)
    if lean_enabled() {
        match (access, &value) {
            (DynamicAccess::Load, _) => {
                if let Some(found) = dyn_fast::lean_load(module, name, &receiver) {
                    return Ok(found);
                }
            }
            (DynamicAccess::Store, Some(stored)) => {
                if dyn_fast::lean_store(module, name, &receiver, stored) {
                    return Ok(stored.clone());
                }
            }
            (DynamicAccess::Store, None) => {}
        }
    }
    let running = RUNNING.with(Cell::get);
    if !running.is_null() {
        // SAFETY: see `RunningInterpScope::enter`; the pointer is only non-null
        // while the interpreter that published it is parked in a hook call.
        let interp = unsafe { &mut *running };
        if std::ptr::eq(interp.module, module) {
            return interp.access_dynamic_member(access, name, receiver, value);
        }
    }
    let mut interp = runner::bare_interp(module, loader, output)?;
    interp.access_dynamic_member(access, name, receiver, value)
}

impl Interp<'_> {
    /// The body of [`dynamic_member_access`]: the inline fast path first, then
    /// the general arm, exactly as the dispatch loop orders them.
    fn access_dynamic_member(
        &mut self,
        access: DynamicAccess,
        name: u32,
        receiver: Value,
        value: Option<Value>,
    ) -> Result<Value, RunError> {
        let mut stack: Vec<Value> = Vec::with_capacity(4);
        stack.push(receiver);
        let opcode = match access {
            DynamicAccess::Load => Opcode::LoadDynamic,
            DynamicAccess::Store => {
                stack.push(value.ok_or(RunError::BadToken)?);
                Opcode::StoreDynamic
            }
        };
        let instr = Instruction::new(opcode, Operand::StringRef(name));
        let inline = match access {
            DynamicAccess::Load => self.try_load_dynamic_fast(&mut stack, &instr),
            DynamicAccess::Store => self.try_store_dynamic_fast(&mut stack, &instr),
        };
        if !inline {
            // No handler covers the access: a throw is returned, not routed.
            let body = zun_module::MethodBody {
                param_count: 0,
                local_count: 0,
                returns_value: false,
                return_kind: 0,
                closure_env: false,
                facts: None,
                local_kinds: &[],
                handlers: Vec::new(),
                code: &[],
            };
            let mut pc = 0usize;
            let mut locals: Vec<Value> = Vec::new();
            // A getter, setter or `valueOf` reached from the arm runs managed
            // code that can collect and move objects: publish this activation
            // so such a collection roots and rewrites it. `link` is declared
            // first so it outlives the scope.
            let link = RootLink {
                stack: std::ptr::from_mut(stack.as_mut_slice()),
                locals: std::ptr::from_mut(locals.as_mut_slice()),
                parent: None,
                marks: Default::default(),
            };
            let _published = self.publish_native_link(&link);
            match access {
                DynamicAccess::Load => {
                    self.op_load_dynamic(&mut stack, &mut pc, &body, instr, 1, 1)?;
                }
                DynamicAccess::Store => {
                    self.op_store_dynamic(&mut stack, &mut pc, &body, instr, 1, 1)?;
                }
            }
        }
        stack.pop().ok_or(RunError::BadToken)
    }
}

/// Run one `CallBuiltin` for compiled code: the native `id` over `args`, on the
/// interpreter compiled code runs under (a bare one over `module` when none is
/// published), by the very body the dispatch arm runs
/// ([`Interp::execute_builtin`]: the inline number coercion, the managed-floor
/// routes, the prototype-patch intercept, the dispatch, and the conversion of a
/// native failure into a thrown error object).
///
/// The one thing the arm does that this does not is route a throw to a handler:
/// that is the compiled caller's, through the pending-exception channel, so a
/// throw is returned as `Err(RunError::Thrown(value))` (the value is not
/// necessarily an object) and a failure no handler can catch as
/// `Err(RunError::Native(..))`.
///
/// The arguments are rooted by `call_builtin` itself (it publishes a link over
/// the argument vector it pops, with the caller's frame as parent), so nothing
/// here reimplements that; the compiled caller's own frame is published by its
/// `SuspendedFrameScope`. The result is the raw `Value` the native produced: it
/// is the caller's to box, and nothing may collect before it does.
pub fn builtin_call(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    output: &mut dyn Output,
    id: u32,
    args: Vec<Value>,
) -> Result<Value, RunError> {
    let running = RUNNING.with(Cell::get);
    if !running.is_null() {
        // SAFETY: see `RunningInterpScope::enter`; the pointer is only non-null
        // while the interpreter that published it is parked in a hook call.
        let interp = unsafe { &mut *running };
        if std::ptr::eq(interp.module, module) {
            return interp.run_builtin_on(id, args);
        }
    }
    let mut interp = runner::bare_interp(module, loader, output)?;
    interp.run_builtin_on(id, args)
}

impl Interp<'_> {
    /// The body of [`builtin_call`]: the arguments go on a stack, the builtin
    /// pops them and pushes its result.
    fn run_builtin_on(&mut self, id: u32, args: Vec<Value>) -> Result<Value, RunError> {
        let mut stack = args;
        self.execute_builtin(id as i32, &mut stack)?;
        stack.pop().ok_or(RunError::BadToken)
    }
}
