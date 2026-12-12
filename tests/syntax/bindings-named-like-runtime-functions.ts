// A program may reuse the name of any function the runtime defines for itself.
const max = 3; let sum = 0; const clamp: any = (a: any) => "mine" + a; const min = { k: 1 }; let abs: any = [1, 2];
function go() { let n = 0; for (let i = 0; i < max; ++i) n++; sum += n; return n + "," + sum + "," + clamp(1) + "," + min.k + "," + abs.length + "," + typeof max + "," + typeof clamp; }
console.log(go());
let count = 0; const f: any = function () { for (let i = 0; i < max; ++i) request(i); };
function request(i: any) { count++; if (count === max) console.log("done", count); } f();
const g = () => { abs = 7; return abs + max; }; console.log(g(), abs, Math.max(1, 2), [3, 1].map((x) => x * max).join());
class K { m() { return max + min.k; } } console.log(new K().m(), (() => () => clamp(max))()());
