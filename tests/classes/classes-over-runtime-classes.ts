// Classes over a class whose own base is a run-time value.
function make(): any { class Base { n: any = 1; hi(): any { return "base"; } static make() { return new this(); } get g() { return "g" + this.n; } } return { Base: Base }; }
const lib: any = make();
class A extends lib.Base { constructor() { super(); } hi(): any { return "a+" + super.hi(); } }
class B extends A { extra = 5; constructor() { super(); } hi(): any { return "b+" + super.hi(); } }
class C extends B { n = 7; } class D extends C { static s = "S"; hi() { return "d+" + super.hi(); } }
console.log(new B().hi(), new C().hi(), new D().hi(), new D().g, new D().extra, D.s); const d = new D(); console.log(d instanceof A, d instanceof B, d instanceof lib.Base, d instanceof D, Object.getPrototypeOf(D) === C, D.name, d.constructor === D);
function later() { const x = new B(); class In extends B { hi() { return "in+" + super.hi(); } } return new In().hi() + x.hi(); } console.log(later()); class Plain { make() { return new B(); } is(x: any) { return x instanceof B; } } console.log(new Plain().make().hi(), new Plain().is(new C()));
const E = class extends lib.Base { hi() { return "e+" + super.hi(); } }; class F extends E { hi() { return "f+" + super.hi(); } } console.log(new F().hi()); function typed(v: B): any { return v.hi(); } console.log(typed(new D())); { class G extends A { hi() { return "g+" + super.hi(); } } class H extends G { hi() { return "h+" + super.hi(); } } console.log(new H().hi()); }
class X1 extends lib.Base { v() { return "x1"; } } class X2 extends X1 { v() { return "x2" + super.v(); } } console.log(new X2().v());
