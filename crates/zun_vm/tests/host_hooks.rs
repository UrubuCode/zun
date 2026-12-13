//! `hostHooks` from `zun:core`: a library sees the exceptions and rejections
//! no script code catches, and decides whether the program goes on.

use zun_interp::CaptureOutput;

/// The printed lines, and whether the run ended with an error.
fn run_source(src: &str) -> (Vec<String>, bool) {
    let src = &zun_prelude::with_prelude(src);
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true).expect("parses");
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let mut out = CaptureOutput::default();
    let failed = zun_vm::execute_with(&zun_ilgen::lower(&hir).write(), &mut out).is_err();
    (out.lines, failed)
}

#[test]
fn a_handled_exception_lets_the_program_go_on() {
    let (lines, failed) = run_source(
        r#"import { hostHooks } from "zun:core";
        hostHooks.onUncaughtException((e: any) => { console.log("saw", e.name, e.message); return true; });
        let ticks = 0;
        const id: any = setInterval(() => { ticks++; if (ticks === 2) clearInterval(id); throw new RangeError("tick" + ticks); }, 1);
        queueMicrotask(() => { throw new Error("micro"); });
        setTimeout(() => { (undefined as any).x; }, 10);
        setTimeout(() => console.log("end"), 20);
        throw new Error("top");"#,
    );
    assert_eq!(
        lines,
        [
            "saw Error top",
            "saw Error micro",
            "saw RangeError tick1",
            "saw RangeError tick2",
            "saw TypeError Cannot read properties of undefined (reading 'x')",
            "end",
        ]
    );
    assert!(!failed);
}

#[test]
fn an_unhandled_exception_still_ends_the_program() {
    for answer in ["false", "undefined", "(() => { throw new TypeError('in hook'); })()"] {
        let (lines, failed) = run_source(&format!(
            r#"import {{ hostHooks }} from "zun:core";
            hostHooks.onUncaughtException((e: any) => {{ console.log("saw", e.message); return {answer}; }});
            setTimeout(() => console.log("never"), 1);
            throw new Error("top");"#
        ));
        assert_eq!(lines, ["saw top"], "{answer}");
        assert!(failed, "{answer}");
    }
}

#[test]
fn a_rejection_handler_sees_only_unhandled_rejections() {
    let (lines, failed) = run_source(
        r#"import { hostHooks } from "zun:core";
        hostHooks.onUnhandledRejection((reason: any, promise: any) => { console.log(String(reason), promise instanceof Promise); return true; });
        Promise.reject(new Error("early"));
        Promise.reject(new Error("caught")).catch(() => {});
        setTimeout(() => { Promise.reject("later"); }, 1);
        setTimeout(() => console.log("end"), 5);"#,
    );
    assert_eq!(lines, ["Error: early true", "later true", "end"]);
    assert!(!failed);
}

#[test]
fn a_context_follows_promises_and_microtasks() {
    let (lines, failed) = run_source(
        r#"import { hostHooks } from "zun:core";
        const get = () => hostHooks.asyncContextGet();
        const set = (value: any) => hostHooks.asyncContextSet(value);
        const log: string[] = [];
        console.log(get());
        set("a");
        const p = (async () => { await null; const before = get(); set("inner"); await null; return before + "," + get(); })();
        const then = Promise.resolve(1).then(() => get());
        const caught = Promise.reject(new Error("x")).catch(() => get());
        const last = Promise.resolve(1).finally(() => { log.push("finally " + get()); });
        queueMicrotask(() => { log.push("micro " + get()); set("lost"); });
        const thrown = Promise.resolve(1).then(() => { set("thrown"); throw new Error("y"); });
        set("b");
        const late = Promise.resolve(1).then(() => get());
        thrown.catch(() => log.push("after throw " + get()));
        console.log(await p, get());
        console.log(await then, await caught, await late, get());
        await last;
        console.log(log.sort().join("|"), get());
        // A store survives collections while only the engine holds it.
        const waits: any[] = [];
        for (let i = 0; i < 50; i++) {
            set({ id: i, text: "store" + i });
            waits.push((async () => { for (let k = 0; k < 20; k++) { await null; const junk: any[] = []; for (let j = 0; j < 50; j++) junk.push({ j, s: "s" + j }); } const store: any = get(); return store.id === i && store.text === "store" + i; })());
        }
        set(undefined);
        console.log((await Promise.all(waits)).every((ok: any) => ok), get());"#,
    );
    assert_eq!(
        lines,
        [
            "undefined",
            "a,inner b",
            "a a b b",
            "after throw b|finally a|micro a b",
            "true undefined",
        ]
    );
    assert!(!failed);
}

/// Nothing but the report refers to these promises, and collections run both
/// before it and inside the handler.
#[test]
fn rejections_waiting_to_be_reported_survive_collections() {
    let (lines, failed) = run_source(
        r#"import { hostHooks } from "zun:core";
        function churn(n: number): number { const junk: any[] = []; for (let i = 0; i < n; i++) junk.push({ i }); return junk.length; }
        hostHooks.onUnhandledRejection((reason: any, promise: any): boolean => { churn(60000); console.log(String(reason), promise instanceof Promise); return true; });
        for (let i = 1; i <= 3; i++) Promise.reject(new Error("e" + i));
        Promise.reject({ toString() { churn(60000); return "object"; } });
        churn(150000);
        setTimeout(() => console.log("end"), 5);"#,
    );
    assert_eq!(lines, ["Error: e1 true", "Error: e2 true", "Error: e3 true", "object true", "end"]);
    assert!(!failed);
}
