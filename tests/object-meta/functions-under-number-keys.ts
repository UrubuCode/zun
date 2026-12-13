// A function stored under a number key, on every kind of object.
class H { x: any = 1; } const fn: any = () => "r"; const K = 1, kv: any = 3;
const a: any = new H(); a[2] = fn; console.log(typeof a[2], Object.keys(a).join(), a[2](), a["2"] === fn); const b: any = new H(); b[2] = 9; console.log(typeof b[2]); const c: any = new H(); c["2"] = fn; console.log(typeof c["2"], typeof c[2]);
const d: any = {}; d[2] = fn; console.log(d[2](), d[2] === fn); const e: any = Object.create(null); e[2] = fn; console.log(typeof e[2], Object.keys(e).join()); d[K] = fn; d[kv] = fn; d[1.5] = fn; d[-1] = fn; console.log(Object.keys(d).join(), typeof d[kv], typeof d[1.5], d[-1]());
const l: any = []; l[2] = fn; console.log(l.length, typeof l[2], l[2]()); const m: any = new Map(); m[0] = fn; console.log(typeof m[0]); const f: any = () => 1; f[5] = fn; console.log(typeof f[5]); d[2] = 7; console.log(d[2]); d[2] = fn; console.log(typeof d[2], 2 in d, delete d[2], typeof d[2]);
const s: any = { set 4(v: any) { console.log("setter", typeof v); } }; s[4] = fn; s[4] = 1; const p: any = {}; for (let i = 0; i < 3; i++) p[i] = () => i; console.log(p[0]() + p[1]() + p[2](), [0, 1, 2].map((i) => p[i]()).join());
