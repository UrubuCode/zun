// Array.prototype.sort: order, stability, undefined, holes and comparator errors.
let s = 7; const rnd = () => (s = (s * 1103515245 + 12345) % 2147483648); const a: any[] = []; for (let i = 0; i < 500; i++) a.push({ k: rnd() % 20, i });
const b = a.slice().sort((x, y) => x.k - y.k); let ok = true; for (let i = 1; i < b.length; i++) if (b[i - 1].k > b[i].k || (b[i - 1].k === b[i].k && b[i - 1].i > b[i].i)) ok = false; console.log("stable", ok, new Set(b).size);
console.log([10, 9, 1, 100, -5, 2.5, "b", "a", "\u{1F600}", "￿"].sort().join()); console.log([3, undefined, 1, , 2].sort().length, JSON.stringify([3, undefined, 1, , 2].sort()), JSON.stringify([3, undefined, 1, , 2].toSorted((p: any, q: any) => q - p)));
const objs = [{ toString() { return "z"; } }, { toString() { return "a"; } }, "m", null, true]; console.log(objs.sort().map(String).join()); console.log([1, 2, 3, 4, 5].sort(() => 0).join(), [1, 2, 3].sort((p, q) => q - p).join(), [5, 1, 4].sort((p: any, q: any) => (p > q) as any).join());
try { const v = [3, 1, 2]; v.sort(() => { throw new Error("stop"); }); } catch (e: any) { console.log(e.message); }
const words = "the quick brown fox jumps over the lazy dog and runs".split(" "); console.log(words.sort().join(" "), words.sort((p, q) => p.length - q.length).join(" "), words.sort((p, q) => q.localeCompare(p)).join(" "));
