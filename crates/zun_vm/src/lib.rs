//! The Zun virtual machine.
//!
//! The VM is what turns an inert `.zm` into a running program: it loads the
//! module and executes its entry point. In phase 1 execution is the Tier 0
//! interpreter only; the Cranelift JIT (Tier 1) and GC plug in here later
//! behind the same entry points, without changing this surface.

// The FFI/extension surface is the native ABI boundary (`extern "C"` host and
// thunk entry points); their safety contract is the documented host calling
// convention rather than a per-function `# Safety` restatement.
#![allow(clippy::missing_safety_doc)]

#[cfg(feature = "eval")]
mod eval_host;
mod extension;
mod extension_hook;
mod ffi;
mod jit_bridge;
mod jit_hook;
#[cfg(test)]
mod jit_exception_tests;
#[cfg(test)]
mod jit_virtual_tests;
#[cfg(test)]
mod native_indirect_tests;
mod native_hook;
mod verify_module;

/// The machine-level async substrate (promises, continuations, scheduling
/// order). Relocated to the leaf crate [`zun_sched`] so the interpreter can
/// depend on it without a cycle; re-exported here so existing `zun_vm::sched`
/// paths keep working.
pub use zun_sched as sched;

use zun_interp::value::Value;
use zun_interp::{run_with, CallHook, Output, RunError, StdoutOutput};
use zun_module::Module;

/// AOT runtime startup hook exposed by the static runtime library.
#[no_mangle]
pub extern "C" fn zun_rt_init() {}

/// AOT runtime shutdown hook paired with [`zun_rt_init`].
#[no_mangle]
pub extern "C" fn zun_rt_shutdown() {}

/// Execute an embedded module through the Tier 0 fallback and return its raw
/// signed integer/boolean payload for a generated AOT launcher. Invalid input,
/// execution failure, or an unsupported result also uses `-1`; callers for a
/// declared signed-integer result must therefore treat the return value as
/// payload, while the boolean launcher separately rejects negative failures.
#[no_mangle]
pub unsafe extern "C" fn zun_rt_run_embedded_i64(ptr: *const u8, len: u64) -> i64 {
    if ptr.is_null() {
        return -1;
    }
    let Ok(len) = usize::try_from(len) else {
        return -1;
    };
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    match execute_aot(bytes) {
        Ok(Value::Int(value, _)) => value,
        Ok(Value::Bool(value)) => i64::from(value),
        _ => -1,
    }
}

/// Unsigned counterpart to [`zun_rt_run_embedded_i64`] for AOT entrypoints
/// whose declared result is `u8`/`u16`/`u32`/`u64`.
#[no_mangle]
pub unsafe extern "C" fn zun_rt_run_embedded_u64(ptr: *const u8, len: u64) -> u64 {
    if ptr.is_null() {
        return u64::MAX;
    }
    let Ok(len) = usize::try_from(len) else {
        return u64::MAX;
    };
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    match execute_aot(bytes) {
        Ok(Value::Int(value, kind)) if kind.int_parts().is_some_and(|(_, signed)| !signed) => {
            value as u64
        }
        _ => u64::MAX,
    }
}

/// Execute an embedded module and write a floating-point result for an AOT
/// launcher. The return value is zero on success and negative on failure.
#[no_mangle]
pub unsafe extern "C" fn zun_rt_run_embedded_f64(ptr: *const u8, len: u64, out: *mut f64) -> i32 {
    if ptr.is_null() || out.is_null() {
        return -1;
    }
    let Ok(len) = usize::try_from(len) else {
        return -1;
    };
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    match execute_aot(bytes) {
        Ok(Value::Float(value, _)) => {
            unsafe { *out = value };
            0
        }
        _ => -1,
    }
}

/// Execute an embedded module through Tier 0 and print its result using the
/// interpreter's normal display representation. This is the generic AOT
/// fallback for managed, dynamic, and otherwise non-scalar entry results.
#[no_mangle]
pub unsafe extern "C" fn zun_rt_run_embedded_print(ptr: *const u8, len: u64) -> i32 {
    if ptr.is_null() {
        return -1;
    }
    let Ok(len) = usize::try_from(len) else {
        return -1;
    };
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    match execute_aot(bytes) {
        Ok(value) => {
            println!("{}", value.display());
            0
        }
        Err(_) => -1,
    }
}

#[cfg(feature = "eval")]
pub use eval_host::CompilerEvalHost;
pub use extension::{host_triple, ExtensionResolver, LoadedExtension};
pub use extension_hook::{ExtensionCallHook, ExtensionLookup};
pub use ffi::{
    library_name_variants, FfiError, FfiScalar, FfiSignature, FfiStringArgument, FfiStringLength,
    FfiStringReturn, NativeLibrary, NativeLibraryResolver,
};
pub use jit_hook::{
    should_demote, should_reject_for_local_kinds, JitHook, OsrLoopReport, OsrLoopStats, OsrRequest,
    DEOPT_DEMOTION_MIN_DEOPTS, LOCAL_KIND_SKIP_LIMIT,
};
pub use native_hook::NativeCallHook;
pub use verify_module::{
    verify_loaded_module, verify_method_range, verify_module, ModuleVerifyError,
};
pub use zun_interp::{set_script_path, EvalError, EvalHost, Generated};

/// Errors from loading or running a module.
#[derive(Debug)]
pub enum VmError {
    /// The module bytes could not be parsed.
    Load(zun_loader::LoadError),
    /// The module failed verification.
    Verify(ModuleVerifyError),
    /// Execution failed.
    Run(RunError),
}

impl core::fmt::Display for VmError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            VmError::Load(e) => write!(f, "failed to load module: {e}"),
            VmError::Verify(e) => write!(f, "verification failed: {e}"),
            VmError::Run(e) => write!(f, "runtime error: {e}"),
        }
    }
}

impl std::error::Error for VmError {}

/// Load a `.zm` module from its bytes and verify every method body.
pub fn load(bytes: &[u8]) -> Result<Module, VmError> {
    let module = zun_loader::ModuleScope::from_bytes("<memory>", bytes)
        .map_err(VmError::Load)?
        .into_module();
    verify_module(&module).map_err(VmError::Verify)?;
    Ok(module)
}

/// Load and run a `.zm` module, printing to stdout.
pub fn execute(bytes: &[u8]) -> Result<Value, VmError> {
    let mut out = StdoutOutput;
    execute_with(bytes, &mut out)
}

/// Load and run a `.zm` module with Tier 0 type feedback collection enabled,
/// returning the rendered per-site tag histograms (the dynamic "where any
/// persists" report). Program output still goes to stdout; the returned string
/// is the feedback dump. The module is kept alive for the render so each site's
/// source span resolves.
///
/// This is the runtime counterpart to the static `zun prove`: feedback is only
/// recorded on the dynamic `any` dispatch path, so a fully typed program reports
/// no sites.
pub fn execute_and_prove_feedback(bytes: &[u8]) -> Result<String, VmError> {
    let mut out = StdoutOutput;
    zun_interp::feedback::reset();
    zun_interp::feedback::set_enabled(true);
    let module = load(bytes)?;
    let result = {
        #[cfg(feature = "eval")]
        let host: Option<&dyn EvalHost> = Some(&CompilerEvalHost);
        #[cfg(not(feature = "eval"))]
        let host: Option<&dyn EvalHost> = None;
        match unsafe { zun_codegen::Jit::new_bridged(&module, jit_bridge::bridge_config()) } {
            Ok(jit) => {
                let hook = JitHook::new(jit, &module);
                let _bridge = jit_bridge::BridgeScope::enter(&module, None, &mut out);
                zun_interp::run_with_eval_host(&module, &mut out, Some(&hook), host)
            }
            Err(_) => zun_interp::run_with_eval_host(&module, &mut out, None, host),
        }
    };
    result.map_err(VmError::Run)?;
    Ok(zun_interp::feedback::render(&module))
}

/// Measurement-only sibling of [`execute_and_prove_feedback`] that renders the
/// recorded feedback **even when the program errors**, capturing the dynamic
/// `any` sites observed up to the point of the error. Intended for the phase-5
/// census over fixtures that fail mid-execution (bias check); not a runtime
/// entry point. The error, if any, is reported alongside the dump.
pub fn execute_and_prove_feedback_lenient(bytes: &[u8]) -> Result<String, VmError> {
    let mut out = StdoutOutput;
    zun_interp::feedback::reset();
    zun_interp::feedback::set_enabled(true);
    let module = load(bytes)?;
    let result = {
        #[cfg(feature = "eval")]
        let host: Option<&dyn EvalHost> = Some(&CompilerEvalHost);
        #[cfg(not(feature = "eval"))]
        let host: Option<&dyn EvalHost> = None;
        match unsafe { zun_codegen::Jit::new_bridged(&module, jit_bridge::bridge_config()) } {
            Ok(jit) => {
                let hook = JitHook::new(jit, &module);
                let _bridge = jit_bridge::BridgeScope::enter(&module, None, &mut out);
                zun_interp::run_with_eval_host(&module, &mut out, Some(&hook), host)
            }
            Err(_) => zun_interp::run_with_eval_host(&module, &mut out, None, host),
        }
    };
    let mut report = zun_interp::feedback::render(&module);
    if let Err(error) = result {
        report.push_str(&format!("  (program errored before completion: {error})\n"));
    }
    Ok(report)
}

/// Load and run a `.zm` module, directing output to a custom sink.
///
/// Tiering: the module's JIT-eligible methods are compiled up front, and the
/// interpreter routes calls to them into native code via a [`JitHook`]. If the
/// JIT cannot be built, execution falls back to the interpreter alone.
pub fn execute_with(bytes: &[u8], output: &mut dyn Output) -> Result<Value, VmError> {
    #[cfg(feature = "eval")]
    let host: Option<&dyn EvalHost> = Some(&CompilerEvalHost);
    #[cfg(not(feature = "eval"))]
    let host: Option<&dyn EvalHost> = None;
    execute_with_eval_host(bytes, output, host)
}

/// Test support: [`execute_with`] with an explicit hotness threshold, reporting how
/// many live loop-OSR transfers and deoptimisations the JIT hook performed, so the
/// deopt stress tests can run on the real (bridged) host and still prove the native
/// path was taken. Returns `(result, osr_transfers, osr_deopts)`; the counts are
/// zero when the JIT cannot be built.
#[doc(hidden)]
pub fn execute_with_osr_counts(
    bytes: &[u8],
    output: &mut dyn Output,
    threshold: u32,
) -> Result<(Value, u64, u64), VmError> {
    let module = load(bytes)?;
    // SAFETY: as in `execute_with_eval_host`.
    match unsafe { zun_codegen::Jit::new_bridged(&module, jit_bridge::bridge_config()) } {
        Ok(jit) => {
            let hook = JitHook::with_threshold(jit, &module, threshold);
            let _bridge = jit_bridge::BridgeScope::enter(&module, None, output);
            let value = zun_interp::run_with_eval_host(&module, output, Some(&hook), None)
                .map_err(VmError::Run)?;
            Ok((value, hook.osr_transfers(), hook.osr_deopts()))
        }
        Err(_) => zun_interp::run_with_eval_host(&module, output, None, None)
            .map(|value| (value, 0, 0))
            .map_err(VmError::Run),
    }
}

/// Test support: like [`execute_with_osr_counts`] but reports every loop's own OSR
/// counts and whether the ping-pong policy demoted it, so tests can prove the policy
/// acts per loop. Returns `(result, loops)`; `loops` is empty when the JIT cannot be
/// built.
#[doc(hidden)]
pub fn execute_with_osr_loop_report(
    bytes: &[u8],
    output: &mut dyn Output,
    threshold: u32,
) -> Result<(Value, Vec<OsrLoopReport>), VmError> {
    let module = load(bytes)?;
    // SAFETY: as in `execute_with_eval_host`.
    match unsafe { zun_codegen::Jit::new_bridged(&module, jit_bridge::bridge_config()) } {
        Ok(jit) => {
            let hook = JitHook::with_threshold(jit, &module, threshold);
            let _bridge = jit_bridge::BridgeScope::enter(&module, None, output);
            let value = zun_interp::run_with_eval_host(&module, output, Some(&hook), None)
                .map_err(VmError::Run)?;
            Ok((value, hook.osr_loop_report()))
        }
        Err(_) => zun_interp::run_with_eval_host(&module, output, None, None)
            .map(|value| (value, Vec::new()))
            .map_err(VmError::Run),
    }
}

/// Run a module on the AOT runtime path: stdout output and **no** [`EvalHost`], so
/// `new Function(...)` throws "code generation from strings disallowed" even if the
/// compiler happens to be linked into the same binary.
pub fn execute_aot(bytes: &[u8]) -> Result<Value, VmError> {
    let mut out = StdoutOutput;
    execute_with_eval_host(bytes, &mut out, None)
}

/// Like [`execute_with`] but with an explicit (or absent) [`EvalHost`]. Methods
/// appended by `new Function` linking are never JIT-compiled: the hook only knows
/// the original module's methods, so they stay on Tier 0.
pub fn execute_with_eval_host(
    bytes: &[u8],
    output: &mut dyn Output,
    eval_host: Option<&dyn EvalHost>,
) -> Result<Value, VmError> {
    let module = load(bytes)?;
    // Wire the JIT→interpreter call bridge: eligible methods may now call
    // ineligible non-throwing methods (routed to the interpreter). The bridge
    // execution context is installed for the whole run so JIT code can reach it.
    // SAFETY: `zun_jit_call_interp` has the bridge signature and lives for the
    // program; the `BridgeScope` guard drops before `module`/`output` do.
    match unsafe { zun_codegen::Jit::new_bridged(&module, jit_bridge::bridge_config()) } {
        Ok(jit) => {
            let hook = JitHook::new(jit, &module);
            let _bridge = jit_bridge::BridgeScope::enter(&module, None, output);
            zun_interp::run_with_eval_host(&module, output, Some(&hook), eval_host)
                .map_err(VmError::Run)
        }
        Err(_) => {
            zun_interp::run_with_eval_host(&module, output, None, eval_host).map_err(VmError::Run)
        }
    }
}

/// Load and run a module with explicit scalar native bindings while retaining
/// the normal JIT tiering hook. Native bindings are consulted only for
/// registered external `MemberRef` calls.
pub fn execute_with_native(
    bytes: &[u8],
    output: &mut dyn Output,
    native: &NativeCallHook,
) -> Result<Value, VmError> {
    let module = load(bytes)?;
    let jit = zun_codegen::Jit::new(&module)
        .ok()
        .map(|jit| JitHook::new(jit, &module));
    let hook = CombinedCallHook {
        jit,
        external: native,
    };
    run_with(&module, output, Some(&hook)).map_err(VmError::Run)
}

/// Load and run a module with a loaded `zun_abi` native extension surface
/// (e.g. the `zun-node` library) answering external module calls, alongside the
/// normal JIT tiering hook. A call to a `(module, name)` the extension does not
/// register falls through to the ordinary loader path.
pub fn execute_with_extensions<L: ExtensionLookup>(
    bytes: &[u8],
    output: &mut dyn Output,
    extensions: &ExtensionCallHook<L>,
) -> Result<Value, VmError> {
    let module = load(bytes)?;
    let jit = zun_codegen::Jit::new(&module)
        .ok()
        .map(|jit| JitHook::new(jit, &module));
    let hook = CombinedCallHook {
        jit,
        external: extensions,
    };
    // `new Function` and indirect `eval` work here as in a plain run.
    #[cfg(feature = "eval")]
    let host: Option<&dyn EvalHost> = Some(&CompilerEvalHost);
    #[cfg(not(feature = "eval"))]
    let host: Option<&dyn EvalHost> = None;
    zun_interp::run_with_eval_host(&module, output, Some(&hook), host).map_err(VmError::Run)
}

/// As [`execute_with_extensions`], writing program output to stdout — the CLI's
/// `zun run --ext …` entry.
pub fn execute_with_extensions_to_stdout<L: ExtensionLookup>(
    bytes: &[u8],
    extensions: &ExtensionCallHook<L>,
) -> Result<Value, VmError> {
    let mut out = StdoutOutput;
    execute_with_extensions(bytes, &mut out, extensions)
}

struct CombinedCallHook<'a, E: CallHook + ?Sized> {
    jit: Option<JitHook<'a>>,
    external: &'a E,
}

impl<E: CallHook + ?Sized> CallHook for CombinedCallHook<'_, E> {
    fn try_call(&self, method_rid: u32, args: &[Value]) -> Option<Value> {
        self.jit.as_ref()?.try_call(method_rid, args)
    }

    fn try_call_external(
        &self,
        module: &str,
        name: &str,
        args: &[Value],
    ) -> Option<Result<Value, RunError>> {
        self.external.try_call_external(module, name, args)
    }

    fn try_call_external_typed(
        &self,
        module: &str,
        name: &str,
        signature: &[u8],
        args: &[Value],
    ) -> Option<Result<Value, RunError>> {
        self.external
            .try_call_external_typed(module, name, signature, args)
    }

    /// Forward a tiering backend's managed roots to the interpreter's precise
    /// root set. `JitHook` retains none today, so this reaches the trait's
    /// no-op default; the delegation is kept so that a backend which starts
    /// retaining references reaches the collector by construction instead of
    /// by someone remembering to add this back.
    fn append_roots(&self, roots: &mut Vec<zun_gc::Obj>) {
        if let Some(jit) = &self.jit {
            jit.append_roots(roots);
        }
    }

    /// Same contract as [`append_roots`], after a compacting collection.
    fn rewrite_managed_roots(&self, relocation: &zun_gc::RelocationMap) {
        if let Some(jit) = &self.jit {
            jit.rewrite_managed_roots(relocation);
        }
    }

    fn on_backedge(&self, method_rid: u32, target_pc: usize) {
        if let Some(jit) = &self.jit {
            jit.on_backedge(method_rid, target_pc);
        }
    }

    fn try_loop_osr(
        &self,
        method_rid: u32,
        header_pc: usize,
        locals: &mut [Value],
        stack: &mut Vec<Value>,
    ) -> Option<usize> {
        self.jit
            .as_ref()?
            .try_loop_osr(method_rid, header_pc, locals, stack)
    }

    fn osr_loop_declined(&self, method_rid: u32, header_pc: usize) -> bool {
        self.jit
            .as_ref()
            .is_some_and(|jit| jit.osr_loop_declined(method_rid, header_pc))
    }
}

/// Execute the entry module selected by a validated flattened manifest.
///
/// The loader owns all dependency scopes for the lifetime of the call. The
/// current execution engine starts at the entry scope; imported member calls
/// will use this same hosting boundary when multi-module dispatch is enabled.
pub fn execute_manifest(
    loader: &zun_loader::ModuleLoader,
    manifest: &zun_loader::ModuleManifest,
    output: &mut dyn Output,
) -> Result<Value, VmError> {
    verify_manifest(loader, manifest)?;
    let scope = loader.get(&manifest.entry).ok_or_else(|| {
        VmError::Load(zun_loader::LoadError::UnresolvedModule(
            manifest.entry.clone(),
        ))
    })?;
    let module = scope.module();
    let entry = module
        .entry_point
        .ok_or(RunError::NoEntryPoint)
        .map_err(VmError::Run)?;
    zun_interp::run_method_loaded(scope, loader, entry.rid(), Vec::new(), output)
        .map_err(VmError::Run)
}

/// Execute a manifest after validating the prelude identity used to compile
/// it. This is the cache-safe entry point for packaged modules; callers that
/// intentionally support legacy manifests may continue using
/// [`execute_manifest`].
pub fn execute_manifest_with_prelude(
    loader: &zun_loader::ModuleLoader,
    manifest: &zun_loader::ModuleManifest,
    expected_prelude: u64,
    output: &mut dyn Output,
) -> Result<Value, VmError> {
    manifest
        .validate_prelude_fingerprint(expected_prelude)
        .map_err(VmError::Load)?;
    execute_manifest(loader, manifest, output)
}

/// Validate every module selected by a manifest before any code executes.
pub fn verify_manifest(
    loader: &zun_loader::ModuleLoader,
    manifest: &zun_loader::ModuleManifest,
) -> Result<(), VmError> {
    loader
        .validate_member_refs(manifest)
        .map_err(VmError::Load)?;
    for name in manifest.load_order(loader).map_err(VmError::Load)? {
        let scope = loader
            .get(name)
            .ok_or_else(|| VmError::Load(zun_loader::LoadError::UnresolvedModule(name.into())))?;
        verify_loaded_module(scope, loader).map_err(VmError::Verify)?;
    }
    Ok(())
}

/// Invoke an exported method from a loaded module by source-level name.
///
/// This is the host-side cross-module call path. Compiler-emitted `MemberRef`
/// calls will be routed through the same resolution contract once module-aware
/// frames are enabled in the interpreter.
pub fn invoke_export(
    loader: &zun_loader::ModuleLoader,
    manifest: &zun_loader::ModuleManifest,
    module: &str,
    export: &str,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, VmError> {
    verify_manifest(loader, manifest)?;
    let (scope, token) = loader
        .resolve_export(module, export)
        .map_err(VmError::Load)?;
    let zun_loader::Export::Method(token) = token else {
        return Err(VmError::Load(zun_loader::LoadError::UnresolvedModule(
            format!("{module}::{export} is not a method"),
        )));
    };
    if let Ok(jit) = zun_codegen::Jit::new(scope.module()) {
        let hook = JitHook::with_threshold(jit, scope.module(), 0);
        if let Some(result) = zun_interp::CallHook::try_call(&hook, token.rid(), &args) {
            return Ok(result);
        }
    }
    zun_interp::run_method(scope.module(), token.rid(), args, output).map_err(VmError::Run)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_runtime_hook_returns_scalar_tier0_results() {
        let module = zun_compiler::compile("function main(): int { return 23; }").unwrap();
        let bytes = module.write();
        let result = unsafe { zun_rt_run_embedded_i64(bytes.as_ptr(), bytes.len() as u64) };
        assert_eq!(result, 23);
        assert_eq!(unsafe { zun_rt_run_embedded_i64(std::ptr::null(), 0) }, -1);
    }

    #[test]
    fn embedded_runtime_lifecycle_hooks_are_callable() {
        zun_rt_init();
        zun_rt_shutdown();
    }

    #[test]
    fn embedded_runtime_hook_preserves_negative_signed_results() {
        let module = zun_compiler::compile("function main(): int { return -7; }").unwrap();
        let bytes = module.write();
        assert_eq!(
            unsafe { zun_rt_run_embedded_i64(bytes.as_ptr(), bytes.len() as u64) },
            -7
        );
    }

    #[test]
    fn embedded_runtime_hook_accepts_non_scalar_results_for_aot_fallback() {
        let module =
            zun_compiler::compile("function main(): string { return \"managed\"; }").unwrap();
        let bytes = module.write();
        assert_eq!(
            unsafe { zun_rt_run_embedded_print(bytes.as_ptr(), bytes.len() as u64) },
            0
        );
        assert_eq!(
            unsafe { zun_rt_run_embedded_print(std::ptr::null(), 0) },
            -1
        );
    }

    #[test]
    fn executes_manifest_entry_scope() {
        let module = zun_compiler::compile("function main(): int { return 23; }").unwrap();
        let scope = zun_loader::ModuleScope::from_bytes("app", &module.write()).unwrap();
        let mut loader = zun_loader::ModuleLoader::new();
        loader.insert(scope).unwrap();
        let manifest = zun_loader::ModuleManifest::new("app", Vec::<String>::new());
        let mut output = zun_interp::CaptureOutput::default();
        assert!(matches!(
            execute_manifest(&loader, &manifest, &mut output).unwrap(),
            zun_interp::value::Value::Int(23, zun_il::NumKind::I32)
        ));
    }

    #[test]
    fn cache_safe_manifest_execution_rejects_a_stale_prelude() {
        let manifest = zun_loader::ModuleManifest::new("app", Vec::<String>::new())
            .with_prelude_fingerprint(1);
        let loader = zun_loader::ModuleLoader::new();
        let mut output = zun_interp::CaptureOutput::default();
        let error = execute_manifest_with_prelude(&loader, &manifest, 2, &mut output)
            .expect_err("stale prelude must fail before execution");
        assert!(
            matches!(error, VmError::Load(zun_loader::LoadError::InvalidManifest(detail)) if detail.contains("fingerprint"))
        );
    }

    #[test]
    fn native_execution_keeps_the_jit_hook_when_no_native_call_is_used() {
        let bytes = zun_compiler::compile("function main(): int { return 31; }")
            .unwrap()
            .write();
        let native = NativeCallHook::new();
        let mut output = zun_interp::CaptureOutput::default();
        assert!(matches!(
            execute_with_native(&bytes, &mut output, &native).unwrap(),
            zun_interp::value::Value::Int(31, zun_il::NumKind::I32)
        ));
    }

    #[test]
    fn collection_size_builtins_match_interpreter_and_jit() {
        let source = "import { mapNew, mapSet, mapSize, setNew, setAdd, setSize } from \"zun:core\"; function map_size(map: Map): u64 { return mapSize(map); } function set_size(set: Set): u64 { return setSize(set); } function main(): u64 { let map = mapNew(); mapSet(map, 1.0, 2.0); let set = setNew(); setAdd(set, 3.0); return map_size(map) + set_size(set); }";
        let bytes = zun_compiler::compile(source).unwrap().write();
        let module = load(&bytes).expect("load collection-size module");
        let map_size_rid = module
            .tables
            .method_defs
            .iter()
            .position(|method| module.strings.get(method.name) == "map_size")
            .map(|index| index as u32 + 1)
            .expect("map_size method");
        let set_size_rid = module
            .tables
            .method_defs
            .iter()
            .position(|method| module.strings.get(method.name) == "set_size")
            .map(|index| index as u32 + 1)
            .expect("set_size method");
        let jit = zun_codegen::Jit::new(&module).expect("compile collection-size methods");
        assert!(jit.is_compiled(map_size_rid));
        assert!(jit.is_compiled(set_size_rid));
        let mut interpreter_output = zun_interp::CaptureOutput::default();
        let interpreter =
            zun_interp::run(&module, &mut interpreter_output).expect("interpreter run");
        let mut jit_output = zun_interp::CaptureOutput::default();
        let jit = execute_with(&bytes, &mut jit_output).expect("JIT run");
        assert!(matches!(interpreter, Value::Int(2, zun_il::NumKind::U64)));
        assert!(matches!(jit, Value::Int(2, zun_il::NumKind::U64)));
    }

    /// The back-edge poll is an inline load of `ZUN_JIT_POLL_FLAG`. If Cranelift
    /// ever hoists or merges that load out of the loop, the poll still compiles
    /// and looks right but never sees a later change, so this test sets the flag
    /// from another thread while a compiled loop runs and requires the loop to
    /// observe it. A hoisted load fails the lower bound (never observed) or the
    /// upper bound (observed the stale `1` on every iteration); it cannot hang
    /// because the loop count is fixed.
    #[test]
    fn jit_backedge_poll_observes_a_flag_set_while_the_loop_runs() {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::sync::Arc;
        // Nested so both an inner and an outer back-edge carry a poll.
        let source = "function spin(): int { let s: int = 0; for (let a: int = 0; a < 40; a = a + 1) { for (let i: int = 0; i < 25000000; i = i + 1) { s = s + (i & 7); } } return s; } function main(): int { return spin(); }";
        let bytes = zun_compiler::compile(source).unwrap().write();
        let hits_before = zun_codegen::backedge_poll_hits();
        let done = Arc::new(AtomicBool::new(false));
        let sets = Arc::new(AtomicU64::new(0));
        let setter = {
            let (done, sets) = (done.clone(), sets.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    zun_codegen::request_backedge_poll();
                    sets.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        let mut output = zun_interp::CaptureOutput::default();
        let result = execute_with(&bytes, &mut output).expect("JIT spin loop");
        done.store(true, Ordering::SeqCst);
        setter.join().unwrap();
        assert!(matches!(result, Value::Int(_, zun_il::NumKind::I32)));
        let hits = zun_codegen::backedge_poll_hits() - hits_before;
        let sets = sets.load(Ordering::SeqCst);
        assert!(
            hits >= 3,
            "the loop observed the poll flag {hits} times; the flag load was hoisted or removed"
        );
        assert!(
            hits <= sets,
            "the loop took the poll path {hits} times for {sets} requests; a stale flag value is being reused"
        );
    }

    #[test]
    fn jit_allocation_safepoint_preserves_interpreter_jit_equivalence() {
        let source = "class Box { value: int; } function allocate(): int { let index: int = 0; while (index < 300) { let item = new Box(0); item.value = index; index = index + 1; } return index; } function main(): int { return allocate(); }";
        let bytes = zun_compiler::compile(source).unwrap().write();
        let module = load(&bytes).expect("load allocation module");

        let mut interpreter_output = zun_interp::CaptureOutput::default();
        let interpreted =
            zun_interp::run(&module, &mut interpreter_output).expect("interpreter allocation loop");
        let mut jit_output = zun_interp::CaptureOutput::default();
        let jitted = execute_with(&bytes, &mut jit_output).expect("JIT allocation loop");

        assert!(matches!(interpreted, Value::Int(300, zun_il::NumKind::I32)));
        assert!(matches!(jitted, Value::Int(300, zun_il::NumKind::I32)));
    }

    #[test]
    fn jit_allocation_safepoint_keeps_live_object_local() {
        let source = "class Box { value: int; } function allocate(): int { let root = new Box(7); let index: int = 0; while (index < 300) { let temporary = new Box(index); index = index + 1; } return root.value; } function main(): int { return allocate(); }";
        let bytes = zun_compiler::compile(source).unwrap().write();
        let module = load(&bytes).expect("load live-root module");

        let mut interpreter_output = zun_interp::CaptureOutput::default();
        let interpreted =
            zun_interp::run(&module, &mut interpreter_output).expect("interpreter live-root loop");
        let mut jit_output = zun_interp::CaptureOutput::default();
        let jitted = execute_with(&bytes, &mut jit_output).expect("JIT live-root loop");

        assert!(matches!(interpreted, Value::Int(7, zun_il::NumKind::I32)));
        assert!(matches!(jitted, Value::Int(7, zun_il::NumKind::I32)));
    }

    #[test]
    fn jit_allocation_safepoint_keeps_interpreter_argument_rooted() {
        let source = "class Box { value: int; } function consume(root: Box): int { let index: int = 0; while (index < 300) { let temporary = new Box(index); index = index + 1; } return root.value; } function main(): int { let root = new Box(9); return consume(root); }";
        let bytes = zun_compiler::compile(source).unwrap().write();
        let module = load(&bytes).expect("load interpreter-root module");

        let mut interpreter_output = zun_interp::CaptureOutput::default();
        let interpreted = zun_interp::run(&module, &mut interpreter_output)
            .expect("interpreter argument-root loop");
        let mut jit_output = zun_interp::CaptureOutput::default();
        let jitted = execute_with(&bytes, &mut jit_output).expect("JIT argument-root loop");

        assert!(matches!(interpreted, Value::Int(9, zun_il::NumKind::I32)));
        assert!(matches!(jitted, Value::Int(9, zun_il::NumKind::I32)));
    }

    #[test]
    fn jit_managed_object_return_matches_interpreter() {
        let source = "class Box { value: int; } function make(): Box { return new Box(42); } function main(): int { let item = make(); return item.value; }";
        let bytes = zun_compiler::compile(source).unwrap().write();
        let module = load(&bytes).expect("load managed-return module");

        let mut interpreter_output = zun_interp::CaptureOutput::default();
        let interpreted =
            zun_interp::run(&module, &mut interpreter_output).expect("interpreter managed return");
        let mut jit_output = zun_interp::CaptureOutput::default();
        let jitted = execute_with(&bytes, &mut jit_output).expect("JIT managed return");

        assert!(matches!(interpreted, Value::Int(42, zun_il::NumKind::I32)));
        assert!(matches!(jitted, Value::Int(42, zun_il::NumKind::I32)));
    }

    #[test]
    fn jit_managed_reference_field_matches_interpreter() {
        let source = "class Leaf { value: int; } class Node { child: Leaf; value: int; constructor(child: Leaf, value: int) { this.child = child; this.value = value; } } function make(): Node { let leaf = new Leaf(7); return new Node(leaf, 0); } function main(): int { let root = make(); return root.child.value; }";
        let bytes = zun_compiler::compile(source).unwrap().write();
        let module = load(&bytes).expect("load managed-reference module");

        let mut interpreter_output = zun_interp::CaptureOutput::default();
        let interpreted = zun_interp::run(&module, &mut interpreter_output)
            .expect("interpreter managed reference");
        let mut jit_output = zun_interp::CaptureOutput::default();
        let jitted = execute_with(&bytes, &mut jit_output).expect("JIT managed reference");

        assert!(matches!(interpreted, Value::Int(7, zun_il::NumKind::I32)));
        assert!(matches!(jitted, Value::Int(7, zun_il::NumKind::I32)));
    }

    #[cfg(windows)]
    #[test]
    fn native_execution_routes_external_member_ref_to_the_registered_hook() {
        let bytes = zun_compiler::compile_with_externals(
            "import { GetCurrentProcessId } from \"kernel32\"; function main(): i64 { return GetCurrentProcessId(); }",
            &[zun_sema::check::ExternalFunction {
                module: "kernel32".into(),
                name: "GetCurrentProcessId".into(),
                params: Vec::new(),
                return_ty: zun_sema::Ty::Int(zun_sema::hir::IntKind::I64),
            }],
        )
        .expect("compile native member reference")
        .write();
        let mut native = NativeCallHook::new();
        native.register(
            "kernel32",
            "GetCurrentProcessId",
            FfiSignature::new([], FfiScalar::I64),
        );
        let mut output = zun_interp::CaptureOutput::default();
        let result =
            execute_with_native(&bytes, &mut output, &native).expect("run native member reference");
        assert!(matches!(result, Value::Int(pid, zun_il::NumKind::I64) if pid > 0));
    }

    #[cfg(windows)]
    #[test]
    fn native_execution_routes_source_extern_function_to_the_registered_hook() {
        let bytes = zun_compiler::compile_with_externals(
            "extern function GetCurrentProcessId(): i64 from \"kernel32\"; function main(): i64 { return GetCurrentProcessId(); }",
            &[zun_sema::check::ExternalFunction {
                module: "kernel32".into(),
                name: "GetCurrentProcessId".into(),
                params: Vec::new(),
                return_ty: zun_sema::Ty::Int(zun_sema::hir::IntKind::I64),
            }],
        )
        .expect("compile source extern function")
        .write();
        let mut native = NativeCallHook::new();
        native.register(
            "kernel32",
            "GetCurrentProcessId",
            FfiSignature::new([], FfiScalar::I64),
        );
        let mut output = zun_interp::CaptureOutput::default();
        let result =
            execute_with_native(&bytes, &mut output, &native).expect("run source extern function");
        assert!(matches!(result, Value::Int(pid, zun_il::NumKind::I64) if pid > 0));
    }

    #[cfg(windows)]
    #[test]
    fn native_execution_routes_f64_external_member_ref() {
        let bytes = zun_compiler::compile_with_externals(
            "import { sqrt } from \"msvcrt\"; function main(): number { return sqrt(9.0); }",
            &[zun_sema::check::ExternalFunction {
                module: "msvcrt".into(),
                name: "sqrt".into(),
                params: vec![zun_sema::Ty::F64],
                return_ty: zun_sema::Ty::F64,
            }],
        )
        .expect("compile f64 native member reference")
        .write();
        let mut native = NativeCallHook::new();
        native.register(
            "msvcrt",
            "sqrt",
            FfiSignature::new([FfiScalar::F64], FfiScalar::F64),
        );
        let mut output = zun_interp::CaptureOutput::default();
        let result = execute_with_native(&bytes, &mut output, &native)
            .expect("run f64 native member reference");
        assert!(matches!(result, Value::Float(value, _) if (value - 3.0).abs() < f64::EPSILON));
    }

    #[cfg(windows)]
    #[test]
    fn native_execution_routes_bool_external_member_ref() {
        let bytes = zun_compiler::compile_with_externals(
            "import { IsDebuggerPresent } from \"kernel32\"; function main(): boolean { return IsDebuggerPresent(); }",
            &[zun_sema::check::ExternalFunction {
                module: "kernel32".into(),
                name: "IsDebuggerPresent".into(),
                params: Vec::new(),
                return_ty: zun_sema::Ty::Boolean,
            }],
        )
        .expect("compile bool native member reference")
        .write();
        let mut native = NativeCallHook::new();
        native.register(
            "kernel32",
            "IsDebuggerPresent",
            FfiSignature::new([], FfiScalar::Bool),
        );
        let mut output = zun_interp::CaptureOutput::default();
        let result = execute_with_native(&bytes, &mut output, &native)
            .expect("run bool native member reference");
        assert!(matches!(result, Value::Bool(_)));
    }

    #[test]
    fn verifies_all_manifest_scopes_before_execution() {
        let dependency = zun_module::Module::new();
        let entry = zun_compiler::compile("function main(): int { return 23; }").unwrap();
        let dependency = zun_loader::ModuleScope::from_bytes("core", &dependency.write()).unwrap();
        let entry = zun_loader::ModuleScope::from_bytes("app", &entry.write()).unwrap();
        let mut loader = zun_loader::ModuleLoader::new();
        loader.insert(dependency).unwrap();
        loader.insert(entry).unwrap();
        let manifest = zun_loader::ModuleManifest::new("app", vec!["core".into()]);
        verify_manifest(&loader, &manifest).expect("all modules verify");
    }

    #[test]
    fn verifies_loaded_binary_callback_tokens() {
        let module = zun_compiler::compile(
            "class Array { reduce(callback: Reducer, initial: any): any { let accumulator: any = initial; let index: u64 = 0; while (index < this.length) { accumulator = callback(accumulator, this[index]); index = index + 1; } return accumulator; } }\n\
             function add(accumulator: any, value: any): any { return (accumulator as number) + (value as number); }\n\
             function main(): any { let values = new Array(1); values[0] = 41.0; return values.reduce(add, 1.0); }",
        )
        .expect("compile binary callback module");
        let scope = zun_loader::ModuleScope::from_bytes("app", &module.write()).unwrap();
        let mut loader = zun_loader::ModuleLoader::new();
        loader.insert(scope).unwrap();
        let manifest = zun_loader::ModuleManifest::new("app", Vec::<String>::new());
        verify_manifest(&loader, &manifest).expect("binary callback token verifies");
    }

    #[test]
    fn invokes_exported_method_from_loaded_module() {
        let module = zun_compiler::compile(
            "function answer(value: int): int { return value + 1; } function main(): int { return 0; }",
        )
        .unwrap();
        let scope = zun_loader::ModuleScope::from_bytes("core", &module.write()).unwrap();
        let mut loader = zun_loader::ModuleLoader::new();
        loader.insert(scope).unwrap();
        let manifest = zun_loader::ModuleManifest::new("core", Vec::<String>::new());
        let mut output = zun_interp::CaptureOutput::default();
        let result = invoke_export(
            &loader,
            &manifest,
            "core",
            "answer",
            vec![zun_interp::value::Value::Int(41, zun_il::NumKind::I32)],
            &mut output,
        )
        .unwrap();
        assert!(matches!(
            result,
            zun_interp::value::Value::Int(42, zun_il::NumKind::I32)
        ));
    }

    #[test]
    fn executes_linked_member_reference_call() {
        let loader = zun_compiler::compile_linked_modules([
            (
                "core",
                "function answer(value: int): int { return value + 1; }",
            ),
            (
                "app",
                "import { answer } from \"core\"; function main(): int { return answer(41); }",
            ),
        ])
        .expect("linked modules compile");
        let manifest = zun_loader::ModuleManifest::new("app", vec!["core".into()]);
        let mut output = zun_interp::CaptureOutput::default();
        let result = execute_manifest(&loader, &manifest, &mut output).unwrap();
        assert!(matches!(
            result,
            zun_interp::value::Value::Int(42, zun_il::NumKind::I32)
        ));
    }

    #[test]
    fn executes_a_module_linked_against_the_cached_prelude() {
        let (fingerprint, prelude) = zun_compiler::compile_prelude().expect("compile prelude");
        let loader = zun_compiler::compile_with_cached_prelude(
            "function main(): int { return abs(-7); }",
            &prelude,
        )
        .expect("link cached prelude");
        let manifest = zun_loader::ModuleManifest::new("app", vec!["zun:prelude".into()])
            .with_prelude_fingerprint(fingerprint);
        let mut output = zun_interp::CaptureOutput::default();
        let result = execute_manifest_with_prelude(&loader, &manifest, fingerprint, &mut output)
            .expect("execute linked prelude");
        assert!(matches!(
            result,
            zun_interp::value::Value::Int(7, zun_il::NumKind::I32)
        ));
    }
}
