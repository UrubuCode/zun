// A spread argument works in every call shape, builtins included.
const lista: number[] = [1, 5, 3]; const outro = 9; const toSend: any[] = [1, 2, 3, 4];
function a() { return Math.max(...lista, outro); }
function b() { return String.fromCharCode(...Array.from({ length: 3 }, (_: any, i: number) => 65 + i)); }
const out: any[] = []; const w: any = function (this: any, ...x: any[]) { out.push([this.n, ...x]); };
function c() { const obj: any = { n: 1 }; w.call(obj, ...toSend); return JSON.stringify(out); }
function d() { const repeated: any[] = []; repeated.push(...toSend.slice(0, 3)); repeated.push(0, ...toSend, 1); repeated.unshift(...lista); return repeated.join(); }
console.log(a(), Math.min(...lista)); console.log(b()); console.log(c()); console.log(d());
const a9: any = [9]; a9.unshift(1,2,3); console.log(a9.join()); const b9: any[] = [9]; b9.unshift(1,2,3); console.log(b9.join()); a9.push(4,5,6); console.log(a9.join());
const any3: any = [7, 8];
console.log(Math.max(0, ...lista), Math.max(...any3, ...lista), String.fromCodePoint(...[97, 98]), Array.of(...lista).join(), [].concat(...([[1], [2]] as any)).join());
console.log(Object.assign({}, ...[{ a: 1 }, { b: 2 }]).b, "x".concat(...["y", "z"]), Date.UTC(...([2020, 0] as [number, number])));
function rj(this: any, ...r: any[]) { return this + ":" + r.join(); } console.log(rj.call("t", ...lista, 2), rj.bind("u", ...lista)(4), Reflect.apply(rj, "v", [...lista]));
const s = "abc"; console.log(s.padEnd(...([5, "-"] as [number, string])), Buffer.from(...(["hi"] as [string])).length); console.log(...lista); setTimeout(...([() => console.log("t")] as any));
const p = new Date(...([2020, 1, 1] as [number, number, number])); console.log(p.getFullYear()); console.log(Number.parseInt(...(["ff", 16] as [string, number])), parseInt(...(["10", 2] as [string, number])));
const con: any = console; con.log(1, "two", [3]);
