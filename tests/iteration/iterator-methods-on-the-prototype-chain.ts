// Iterator methods found anywhere on the prototype chain, for for-of, for-await and spread.
const R: any = {}; const K: any = Symbol("k"); const SA: any = Symbol.asyncIterator, SI: any = Symbol.iterator;
const mk = (): any => { let n = 0; return { next() { return Promise.resolve(n++ < 1 ? { value: 5, done: false } : { done: true }); } }; }; const ms = (): any => { let n = 0; return { next() { return n++ < 2 ? { value: n, done: false } : { done: true, value: 0 }; } }; };
(function (): void { class C { [K](): any { return 1; } [Symbol.asyncIterator](): any { return mk(); } } R.C = C; class CS { [K](): any { return 1; } [Symbol.iterator](): any { return ms(); } } R.CS = CS; })();
class H { [Symbol.asyncIterator]() { return mk(); } } class HS { [Symbol.iterator]() { return ms(); } } R.H = H; R.HS = HS;
class B { [SA]() { return mk(); } } class BS { [SI]() { return ms(); } } R.B = B; R.BS = BS;
class P { } Object.defineProperty(P.prototype, Symbol.asyncIterator, { value: function () { return mk(); } }); class PS { } Object.defineProperty(PS.prototype, Symbol.iterator, { value: function () { return ms(); } }); class D extends P {}
const T = async (n: string, v: any) => { try { const r: any[] = []; for await (const x of v) r.push(x); console.log(n, r.join()); } catch (e) { console.log(n, (e as any).name); } };
const S = (n: string, v: any) => { try { const r: any[] = []; for (const x of v) r.push(x); console.log(n, r.join(), [...v].join(), Array.from(v).join()); const [q] = v; console.log(q, new Set(v).size); } catch (e) { console.log(n, (e as any).name); } };
(async () => {
  await T("C", new R.C()); await T("H", new R.H()); await T("B", new R.B()); await T("P", new P()); await T("D", new D()); await T("setproto", Object.setPrototypeOf({}, H.prototype)); await T("create", Object.create(new R.C()));
  await T("plain", { [Symbol.asyncIterator]: mk }); await T("var", { [SA]: mk }); await T("sync", new R.CS()); await T("arr", [1, Promise.resolve(2)]); await T("none", {});
  S("CS", new R.CS()); S("HS", new HS()); S("BS", new BS()); S("PS", new PS()); S("setprotoS", Object.setPrototypeOf({}, HS.prototype)); S("createS", Object.create(new R.CS())); S("none", {});
})();
class G { get [Symbol.iterator]() { return function* () { yield 1; yield 2; }; } } console.log([...(new G() as any)].join());
const obj: any = { a: 3, *[Symbol.iterator](this: any) { yield this.a; } }; const c: any = Object.create(obj); c.a = 4; console.log([...c].join());
