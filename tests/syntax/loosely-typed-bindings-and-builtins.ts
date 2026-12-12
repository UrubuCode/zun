// Bindings and built-in values used more loosely than their first type.
const testCases = [{ path: "/a" }, { path: "/b" }]; (testCases as any); testCases.findByPath = function (path: any) { return this.find((t: any) => t.path === path); };
console.log(JSON.stringify(testCases.findByPath("/b")), testCases.length, typeof testCases.findByPath, testCases.missing);
let data = ["a", "b"]; data = data.join("\n"); console.log(JSON.stringify(data)); let n = 1; n = "two"; console.log(n, typeof n); let f = 5; function setF() { f = "later"; } setF(); console.log(f);
function inner() { let q = 1; const up = () => { q = { deep: true }; }; up(); let z = "s"; z = 5; z++; return [JSON.stringify(q), z].join(); } console.log(inner());
const s = "  hi  "; console.log("[" + s.trimLeft() + "]", "[" + s.trimRight() + "]", s.toString() === s, s.valueOf().length, Array(3).fill().map((_: any, i: any) => i).join());
try { "abc".nope(); } catch (e: any) { console.log(e.name); } console.log("abc".nope, (5).toString(), [3, 1].toString(), "ab".at(), [1, 2].with(0, 9).join());
let last = 0; for (const x of [1, 2]) { last = x; } last = null; console.log(last); let u; u = 1; u = "x"; console.log(u);
const anyText: any = "  hi  "; console.log("[" + anyText.trimLeft() + "][" + anyText.trimRight() + "]", ["trimLeft"].map((k: any) => anyText[k]()).join());
