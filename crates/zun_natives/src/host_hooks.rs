//! `zun:core` `hostHooks` namespace: callbacks a library registers to see the
//! failures no script code catches, as Node's `process` does.
//!
//! Serviced on the interpreter floor: the handlers live on the managed heap and
//! the event loop calls them.

use crate::{Effects, NativeFn, NativeTy::*};

unavailable_stub!(unavailable, "hostHooks intrinsic requires an interpreter heap");

const fn hook(name: &'static str) -> NativeFn {
    NativeFn {
        name,
        params: &[Opaque],
        ret: Opaque,
        effects: Effects::DEFAULT,
        imp: unavailable,
    }
}

/// Appended last in [`crate::MODULES`] so every existing dispatch id stays
/// stable.
pub const MODULE: crate::Module = crate::Module {
    name: "hostHooks",
    functions: &[
        // `onUncaughtException(handler)`: `handler(error)` runs when an
        // exception escapes the main script or a macrotask. Answering `true`
        // keeps the program running; anything else ends it as without a
        // handler. `undefined` removes the handler.
        hook("onUncaughtException"),
        // `onUnhandledRejection(handler)`: `handler(reason, promise)` runs for
        // each promise still rejected without a handler once the microtasks
        // have drained; `true` means handled.
        hook("onUnhandledRejection"),
        // `takeNewTarget()`: first statement of a function that reads
        // `new.target`; the function `new` is running it for, or `undefined`.
        NativeFn {
            name: "takeNewTarget",
            params: &[],
            ret: Opaque,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        // `replacedMethod(name)`: emitted by the compiler for each method name
        // the program assigns over, so a call by name looks for a replacement
        // on the prototype chain before it takes the class's own method.
        NativeFn {
            name: "replacedMethod",
            params: &[Str],
            ret: Void,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        // `asyncContextGet()` / `asyncContextSet(value)`: the one value every
        // promise reaction, `await` and microtask carries from where it was
        // registered to where it runs (what `AsyncLocalStorage` is built on).
        NativeFn {
            name: "asyncContextGet",
            params: &[],
            ret: Opaque,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        hook("asyncContextSet"),
        // `dynamicArithmetic(operator, left, right)`: an arithmetic or bitwise
        // operator whose operands may both be BigInts at run time. A unary one
        // (`numeric`, `neg`, `~`, `++`, `--`) takes its operand on the left.
        NativeFn {
            name: "dynamicArithmetic",
            params: &[Str, Opaque, Opaque],
            ret: Opaque,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        // `proxyDetails(value)`: `undefined` for anything but a Proxy, else
        // `[target, handler]`, both `null` once it is revoked.
        hook("proxyDetails"),
        // `privateSymbol(description)`: a symbol whose properties are read and
        // written like any other's and listed by nothing.
        hook("privateSymbol"),
        // `collectGarbage()`: a full collection before the call returns.
        NativeFn {
            name: "collectGarbage",
            params: &[],
            ret: Void,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        // `garbageCollections()`: the collections since the last call, as
        // `[full, startedMsAgo, durationMs]` each. The first call starts the log.
        NativeFn {
            name: "garbageCollections",
            params: &[],
            ret: Opaque,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        // `heapStatistics()`: `[objectBytes, stringBytes, collections]`. The
        // first is what the heap reserved for objects, live or not.
        NativeFn {
            name: "heapStatistics",
            params: &[],
            ret: Opaque,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        // `eventLoopMetrics()`: `[iterations, idleMs, tasksRun, tasksWaiting]`.
        // An iteration ends when the loop waits for a timer or has fired every
        // one that was due when it began.
        NativeFn {
            name: "eventLoopMetrics",
            params: &[],
            ret: Opaque,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
    ],
};
