//! `Promise.all` / `allSettled` / `race` / `any` over a source that is not
//! statically an array: the source is drained through the iteration protocol,
//! and an abrupt completion rejects the returned promise instead of throwing
//! (ECMAScript 27.2.4, IfAbruptRejectPromise).

use zun_interp::CaptureOutput;

fn run(body: &str) -> Vec<String> {
    let src = format!(
        r#"
        function report(p: Promise<any>): Promise<any> {{
          return p.then(
            (v: any) => {{ console.log("fulfilled:" + JSON.stringify(v)); }},
            (e: any) => {{ console.log("rejected:" + e.name); }},
          );
        }}
        async function main(): Promise<void> {{
          {body}
        }}
        main().catch((e: any) => console.log("UNEXPECTED " + String(e)));
    "#
    );
    let module = zun_compiler::compile_with_default_std(&src).expect("compiles");
    let mut output = CaptureOutput::default();
    zun_vm::execute_with(&module.write(), &mut output).expect("runs");
    output.lines
}

#[test]
fn a_non_iterable_rejects_without_throwing() {
    let lines = run(r#"
        const sources: any[] = [42, {}, { [Symbol.iterator]: 7 }];
        for (let i = 0; i < sources.length; i++) {
          let pending: any;
          try {
            pending = Promise.all(sources[i] as any);
          } catch (e) {
            console.log("threw");
          }
          await report(pending);
        }
    "#);
    assert_eq!(
        lines,
        ["rejected:TypeError", "rejected:TypeError", "rejected:TypeError"]
    );
}

#[test]
fn a_throwing_next_rejects_with_its_error_and_is_not_closed() {
    let lines = run(r#"
        let returned = 0;
        const source: any = {
          [Symbol.iterator]() {
            let i = 0;
            return {
              next() {
                i++;
                if (i <= 2) return { value: i, done: false };
                throw new RangeError("gave up");
              },
              return() {
                returned++;
                return { done: true, value: undefined };
              },
            };
          },
        };
        await report(Promise.all(source));
        await report(Promise.allSettled(source));
        await report(Promise.race(source));
        await report(Promise.any(source));
        console.log("returned=" + returned);
    "#);
    assert_eq!(
        lines,
        [
            "rejected:RangeError",
            "rejected:RangeError",
            "rejected:RangeError",
            "rejected:RangeError",
            "returned=0",
        ]
    );
}

#[test]
fn race_over_a_plain_object_rejects() {
    let lines = run("await report(Promise.race({} as any));");
    assert_eq!(lines, ["rejected:TypeError"]);
}

#[test]
fn an_iterable_behind_any_is_drained_in_order() {
    let lines = run(r#"
        await report(Promise.all(new Set([1, 2]) as any));
        await report(Promise.all("ab" as any));
        const list: any = [Promise.resolve(3), 4];
        await report(Promise.all(list));
    "#);
    assert_eq!(
        lines,
        [
            "fulfilled:[1,2]",
            r#"fulfilled:["a","b"]"#,
            "fulfilled:[3,4]",
        ]
    );
}
