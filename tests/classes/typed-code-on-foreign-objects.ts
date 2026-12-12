// Compiled code given an object of another class through `any` works by name, never by slot.
class T { a: number = 1; s: string = "ts"; ok: boolean = true; next: T | null = null; hit(x: number): number { return this.a + x; } say(): string { return "T" + this.s; } }
class D1 extends T { b: number = 2; hit(x: number): number { return this.b * 100 + x; } } class D2 extends D1 { c: number = 3; }
class Other { z = "z"; s: string = "other"; a: number = 7; hit(x: any): any { return "str" + x; } say(): string { return "O" + this.z; } }
class Few {}
function hit(t: T, n: number): number { return t.hit(n); } function say(t: T): string { return t.say(); } function link(t: T, n: T): void { t.next = n; } function chain(t: T): number { const n = t.next; return n === null ? -1 : n.a; } function flag(t: T): boolean { return t.ok; }
let sum = 0; for (let i = 0; i < 6000; i++) { const t = i % 3 === 0 ? new T() : i % 3 === 1 ? new D1() : new D2(); sum += hit(t, i) + say(t).length; link(t, new T()); sum += chain(t) + (flag(t) ? 1 : 0); } console.log(sum);
const o: any = new Other(); const f: any = new Few(); const p: any = { a: 5, hit: (x: any) => x * 3, say: () => "plain" };
const t = (fn: () => any) => { try { console.log(fn()); } catch (e: any) { console.log(e.name); } };
t(() => say(o)); t(() => say(p)); t(() => say(f)); t(() => hit(p, 4)); t(() => hit(f, 4)); t(() => chain({ next: { a: 6 } } as any));
link(o, o); t(() => o.next === o); t(() => chain(o)); link(f, p); t(() => chain(f)); t(() => Object.keys(f).join()); t(() => say([1] as any)); t(() => hit(null as any, 1));
function rename(t: T, s: string): void { t.s = s; }
for (let i = 0; i < 3000; i++) rename(new D2(), "x" + i);
rename(o, "renamed"); rename(f, "few"); rename(p, "plain");
t(() => [o.s, o.z, o.a, f.s, p.s].join());
