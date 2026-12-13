// Keys of an array that name no element, and `delete` and `register` in forms the checker refused.
const a: any[] = [1, 2]; const k = Symbol("k"); (a as any)[k] = true; console.log((a as any)[k], a.length);
const b = [1, 2]; b[-1] = 5; console.log(Object.keys(b).join(), b[-1], b.length, b);
const c = [1, 2, 3]; c[1.5] = 9; console.log(c[1.5], c.join(), Object.keys(c).join()); c[NaN] = 4; console.log(c[NaN], c[0]);
function read(list: number[], i: number) { return list[i]; }
function write(list: number[], i: number, v: number) { list[i] = v; }
const d = [10, 20, 30];
for (let i = 0; i < 3000; i++) { read(d, i % 3); write(d, i % 3, (i % 3) * 10); }
console.log(read(d, 1), read(d, 1.5), read(d, NaN), read(d, -1), read(d, Infinity), read(d, -0), read(d, 2 ** 40));
write(d, NaN, 7); write(d, 0.5, 7); write(d, Infinity, 7); console.log(d.join(), d.length); write(d, -1, 8); console.log(read(d, -1), d.length, "-1" in d);
const h = Number("1.5"); console.log(d[h], d[h - 0.5]); d[h] = 99; console.log(d.join());
const u = new Uint8Array([1, 2, 3]); u[h] = 9; console.log(u[h], u.join(), u[-1]);
for (let i = -1; i < 2; i++) console.log(d[i]);
const r = new FinalizationRegistry(() => {}); r.register({}); console.log("ok");
const m = new Map<string, number>([["a", 1]]) as Map<string, number>; console.log(delete (m as any).zz, m.size);
const date = new Date(0); (date as any).extra = 1; console.log(delete (date as any).extra, (date as any).extra);
class P { x: any = 1; y = 2; } const p = new P(); (p as any).z = 3; console.log(delete (p as any).z, (p as any).z);
