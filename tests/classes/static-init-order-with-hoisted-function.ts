// A reassigned top-level binding or function must not run the static
// initializers of earlier classes before the constants they read.
const em: any = "em";
function show() { const max = 5; return max + String(em); }
class E { static s: any = em; static t = show(); }
console.log(E.s, E.t);
let max = 1; max = 2;
function swap() { return 1; }
(swap as any) = function () { return 2; };
class F { static v = em + max; }
console.log(F.v, swap());
if (max > 1) { var late = "late"; }
class G { static w = late + em; }
console.log(G.w);
