// new.target tells `new F()` from `F()` in ordinary functions, and arrows inherit it.
const seen: any[] = [];
function F(this: any, a?: any): any { seen.push(new.target === F, new.target === undefined); if (new.target) this.a = a; }
const G: any = F;
const made = new G(3);
F.call({}, 1);
console.log(seen.join(), made.a, made instanceof G);
function Outer(this: any) { this.inner = Inner(); this.built = new (Inner as any)(); }
function Inner(this: any): any { return { target: new.target === undefined ? "none" : new.target.name }; }
const outer = new (Outer as any)();
console.log(outer.inner.target, outer.built.target);
function Silent(this: any) { this.t = Inner().target; }
console.log(new (Silent as any)().t);
const Arrowed: any = function (this: any) { const read = () => (() => new.target === Arrowed)(); this.ok = read(); };
console.log(new Arrowed().ok);
function Other() {}
const through: any = Reflect.construct(G, [5], Other as any);
console.log(seen.slice(-2).join(), through.a, through instanceof Other);
const Bound: any = G.bind(null, 8);
const bound = new Bound();
console.log(seen.slice(-2).join(), bound.a, bound instanceof G);
function Guard(this: any): any { if (!new.target) return new (Guard as any)(); this.guarded = true; }
console.log((Guard as any)().guarded, new (Guard as any)().guarded);
function Args(this: any, ...rest: any[]) { this.n = rest.length + (new.target ? 10 : 0); }
console.log(new (Args as any)(1, 2, 3).n);
const object: any = { m() { return new.target; } };
console.log(object.m());
