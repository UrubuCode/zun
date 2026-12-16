// An object returned by a tiny callee is an allocation in the *caller's* frame
// once the callee is inlined, so `zun_sema::scalar_literals` may prove it local
// and replace it by one local per property -- but only when nothing observes it.
//
// Why this fixture exists: widening the proof from "a literal written here" to
// "an object a callee built" is exactly where an object could be wrongly proved
// local. Every section below is one way to observe the object or make it
// reachable from outside the frame; each must still behave as node does. The
// printed answers are the check, not the optimisation.
export {};

function mk(x: number) {
  return { x: x, y: x * 2 };
}

// --- Read by name only: the case that is allowed to disappear ---
let sum = 0;
for (let i = 0; i < 5; i++) {
  const p = mk(i);
  sum += p.x + p.y;
}
console.log("read_by_name=" + String(sum));

// --- Written by name, then read ---
const w = mk(3);
w.x = 10;
console.log("written=" + String(w.x + w.y));

// --- Identity: two calls are two objects, an alias is the same object ---
const a = mk(1);
const b = mk(1);
const alias = a;
console.log("distinct=" + (a === b));
console.log("alias=" + (alias === a));
alias.x = 99;
console.log("alias_write=" + String(a.x));

// --- Enumeration and serialisation need the object ---
const e = mk(2);
console.log("keys=" + Object.keys(e).join(","));
console.log("json=" + JSON.stringify(e));
let order = "";
for (const k in mk(4)) {
  order += k;
}
console.log("for_in=" + order);
console.log("typeof=" + typeof mk(5));
console.log("in_array=" + JSON.stringify([mk(6)]));

// --- Escapes: returned, stored, captured, thrown, passed ---
function relay(n: number) {
  const r = mk(n);
  return r;
}
console.log("returned=" + String(relay(7).y));
const store: any[] = [];
function keep(n: number): void {
  const s = mk(n);
  store.push(s);
}
keep(8);
keep(9);
console.log("stored=" + String(store.length) + String(store[0].x) + String(store[1].y));
function capture(n: number) {
  const c = mk(n);
  return () => c.x + c.y;
}
console.log("captured=" + String(capture(3)()));
function boom(n: number): void {
  const t = mk(n);
  throw t;
}
try {
  boom(5);
} catch (err) {
  console.log("thrown=" + String((err as any).x));
}
function take(v: any): number {
  return v.y;
}
const handed = mk(6);
console.log("passed=" + String(take(handed)));

// --- A proxy and a getter observe reads the pass would remove ---
const seen: string[] = [];
const proxied = new Proxy(mk(2), {
  get(target: any, prop: any) {
    seen.push(String(prop));
    return target[prop];
  },
});
console.log("proxy=" + String(proxied.x) + String(proxied.y) + seen.join(""));
function withGetter(n: number) {
  return {
    get x() {
      seen.push("get");
      return n;
    },
    y: n,
  };
}
const g = withGetter(4);
console.log("getter=" + String(g.x) + String(g.y) + seen.join(""));

// --- Live across a try/catch boundary ---
function across(n: number): string {
  const o = mk(n);
  let log = "";
  try {
    o.x = o.x + 1;
    if (n > 0) {
      throw new Error("x");
    }
    o.y = 0;
  } catch (_e) {
    log += "caught";
  }
  return log + String(o.x) + String(o.y);
}
console.log("across=" + across(2));
console.log("across_none=" + across(0));

// --- Evaluation order of the arguments the callee's literal reads ---
let trace = "";
function note(tag: string, v: number): number {
  trace += tag;
  return v;
}
const ordered = mk(note("a", 3));
console.log("order=" + trace + String(ordered.x + ordered.y));
