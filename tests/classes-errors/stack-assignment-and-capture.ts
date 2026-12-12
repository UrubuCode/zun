// `stack` is assignable, and Error.captureStackTrace sets one on any object.
const e = new Error("m"); console.log(typeof e.stack, (e.stack as string).split("\n")[0]); e.stack = "custom"; console.log(e.stack, e.message, Object.keys(e).length, JSON.stringify(e));
const d: any = new TypeError("t"); d.stack = "dyn"; console.log(d.stack); d.stack = undefined; console.log(d.stack); class My extends Error { constructor() { super("x"); this.stack = "mine\n" + this.name; } } console.log(new My().stack);
function f(x: any) { x.stack = x.stack.replace("a", "b"); return x; } console.log(f(new Error("aa")).stack.split("\n")[0]);
const o: any = {}; Error.captureStackTrace(o); console.log(typeof o.stack, o.stack.split("\n")[0], Object.keys(o).length);
const E: any = Error; console.log(typeof E.captureStackTrace, typeof (Error as any).captureStackTrace); const p: any = { name: "N", message: "m" }; E.captureStackTrace(p, function () {}); console.log(typeof p.stack);
class Cap extends Error { constructor(m: string) { super(m); this.name = "My"; Error.captureStackTrace(this, Cap); if (E.captureStackTrace) E.captureStackTrace(this, this.constructor); } } const cap = new Cap("hi"); console.log((cap.stack as string).split("\n")[0], cap.message);
try { E.captureStackTrace(1); } catch (x: any) { console.log(x.name); }
