//! What `hostHooks` from `zun:core` shows a library of the engine: proxies,
//! hidden keys, collections and the event loop.

use zun_interp::CaptureOutput;

/// The printed lines of a program that must not fail.
fn lines(src: &str) -> Vec<String> {
    let src = &zun_prelude::with_prelude(&format!(
        "import {{ hostHooks }} from \"zun:core\";\n{src}"
    ));
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true).expect("parses");
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&zun_ilgen::lower(&hir).write(), &mut out).expect("runs");
    out.lines
}

#[test]
fn a_proxy_shows_its_target_and_handler_and_runs_no_trap() {
    assert_eq!(
        lines(
            r#"const target = { a: 1 };
            const handler: any = { get() { console.log("trap"); }, ownKeys() { console.log("trap"); return []; } };
            const details: any = hostHooks.proxyDetails(new Proxy(target, handler));
            console.log(details.length, details[0] === target, details[1] === handler);
            const gone = Proxy.revocable({}, {}); gone.revoke();
            console.log(JSON.stringify(hostHooks.proxyDetails(gone.proxy)));
            console.log(hostHooks.proxyDetails(target), hostHooks.proxyDetails(1), hostHooks.proxyDetails(undefined));"#
        ),
        ["2 true true", "[null,null]", "undefined undefined undefined"]
    );
}

#[test]
fn a_private_symbol_keys_what_no_listing_shows() {
    assert_eq!(
        lines(
            r#"const hidden: any = hostHooks.privateSymbol("hidden");
            const o: any = { x: 1 }; o[hidden] = "v"; o[Symbol("public")] = 2;
            console.log(o[hidden], hidden in o, String(hidden));
            console.log(Reflect.ownKeys(o).length, Object.getOwnPropertySymbols(o).length);
            console.log(({ ...o })[hidden], (Object.assign({}, o) as any)[hidden]);"#
        ),
        ["v true Symbol(hidden)", "2 1", "undefined undefined"]
    );
}

#[test]
fn a_collection_runs_before_the_call_returns_and_is_logged() {
    assert_eq!(
        lines(
            r#"const before: any = hostHooks.heapStatistics();
            hostHooks.garbageCollections();
            const dead = (() => new WeakRef({ a: 1 }))();
            const kept = { deep: [1, { b: 2 }] }; const live = new WeakRef(kept);
            setTimeout(() => {
                hostHooks.collectGarbage();
                console.log(dead.deref(), live.deref() === kept, JSON.stringify(kept));
                const log: any = hostHooks.garbageCollections(); const last = log[log.length - 1];
                console.log(last.length, last[0], last[1] >= 0, last[2] >= 0, (hostHooks.garbageCollections() as any).length);
                const after: any = hostHooks.heapStatistics();
                console.log(after[0] > 0, after[1] > 0, after[2] > before[2]);
            }, 1);"#
        ),
        [
            "undefined true {\"deep\":[1,{\"b\":2}]}",
            "3 true true true 0",
            "true true true",
        ]
    );
}

#[test]
fn finalizers_run_in_the_next_turn_of_a_loop_that_goes_on() {
    assert_eq!(
        lines(
            r#"const registry = new FinalizationRegistry((held: any) => { hostHooks.collectGarbage(); console.log("freed", held.name); });
            (() => { for (const name of ["a", "b"]) registry.register({ name }, { name }); })();
            let ticks = 0;
            const timer = setInterval(() => {
                console.log("tick", ++ticks);
                if (ticks === 1) hostHooks.collectGarbage();
                if (ticks === 2) clearInterval(timer);
            }, 1);"#
        ),
        ["tick 1", "freed a", "freed b", "tick 2"]
    );
}

#[test]
fn the_event_loop_counts_its_iterations_and_tasks() {
    assert_eq!(
        lines(
            r#"const show = () => { const [loops, idle, ran, waiting]: any = hostHooks.eventLoopMetrics(); console.log(loops, idle >= 0, ran, waiting); };
            show();
            setImmediate(() => { show(); setImmediate(show); });
            setImmediate(show);"#
        ),
        ["0 true 0 0", "1 true 1 1", "1 true 2 1", "2 true 3 0"]
    );
}
