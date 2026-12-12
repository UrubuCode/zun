// Language and builtin gaps closed together; see the issues each line names.
const source = { A: 1, deep: { list: [2, 3] } };
const { A, deep: { list: [B, ...C] } } = source;
function readInside() { return [A, B, C.join()].join("|"); }
console.log(readInside());
const obj: any = { a: 1, b: 2 }; let key: any; const seen: any = {};
for (key in obj) seen[key] = true; for (seen.last in obj) {} console.log(key, JSON.stringify(seen));
const sym: any = Symbol.for("toto"); const bag: any = { x: 1 }; bag[sym] = 1; const name: any = "x";
console.log(sym in bag, name in bag, Symbol("q") in bag, ("zz" as any) in bag);
console.log(JSON.stringify(JSON.parse('{"a":[1,2,{"b":3}],"c":null,"d":"x"}', function (this: any, k: any, v: any) { return k === "d" ? undefined : typeof v === "number" ? v * 2 : v; })));
console.log(JSON.parse("[1,2]", (k, v) => (k === "" ? v.length : v)), JSON.parse("5"));
const re: any = new RegExp("/a[/]b"); console.log(re.source, String(re), new RegExp("").source, new RegExp("\n").source, /x\/y/.source);
console.log(/und/.test(undefined as any), /^1/.test(12 as any), new RegExp("1").test(21 as any));
class W extends Error { constructor() { super(); this.name = "W"; } } const w = new W(); console.log(w.name, w.message === "", w instanceof Error);
const boxed: any[] = [(ok: any) => ok("ran")]; new Promise(boxed[0]).then((v) => console.log(v)); Promise.resolve(3).then(([(v: any) => console.log("then", v)] as any[])[0]);
