"use strict";
// A `return` inside a `catch` must answer the returned value when the protected block
// calls a function that throws a non-object (`throw "boom"`), including once the
// enclosing function has been called often enough to be compiled. Shapes: return in
// try, catch, finally and combinations, nested try, loops with return, continue and
// break out of a catch, a void function with a bare return, and the assignment form.
// Each shape is called many times and a wrong answer throws, so the exit code is the
// verdict as well as the printed log.

function g(n: number): number {
  if (n > 0) {
    throw "boom";
  }
  return 1;
}
let log: number = 0;

function s1(n: number): number { try { return g(n); } catch (e) { return -1; } }
function s2(n: number): number { try { g(n); } catch (e) { return -2; } return 7; }
function s3(n: number): number { try { return g(n); } catch (e) { return -3; } finally { log += 1; } }
function s4(n: number): number { try { g(n); return 5; } catch (e) { log += 10; } finally { return 9; } }
function s5(n: number): number { try { try { return g(n); } catch (e) { return -5; } } catch (e2) { return -55; } }
function s6(n: number): number { try { try { g(n); } catch (e) { throw "again"; } return 1; } catch (e2) { return -6; } }
function s7(n: number): number { for (let i = 0; i < 3; i++) { try { return g(n) + i; } catch (e) { return -7 - i; } } return 0; }
function s8(n: number): number { let t = 0; for (let i = 0; i < 3; i++) { try { t += g(n); } catch (e) { t += 100; continue; } t += 1000; } return t; }
function s9(n: number): number { let t = 0; for (let i = 0; i < 3; i++) { try { t += g(n); } catch (e) { break; } t += 10; } return t; }
function s10(n: number): void { try { g(n); } catch (e) { log += 100; return; } log += 1; }
function s12(n: number): number { try { if (n > 0) { return g(n); } return 2; } catch (e) { return -12; } }
function s13(n: number): number { let r: number = 0; try { r = g(n); } catch (e) { r = -13; } return r; }
function s16(n: number): number { try { g(n); } catch (e) { return -16; } finally { log += 5; } return 16; }
function s17(n: number): number { return g(n); }

function check(name: string, got: string, want: string): void {
  console.log(name + "=" + got);
  if (got !== want) {
    throw new Error(name + " expected " + want + " got " + got);
  }
}

function run(f: (n: number) => number): string {
  let out = "";
  for (let i = 0; i < 6; i++) {
    out += f(i % 2) + " ";
  }
  return out;
}

check("s1", run(s1), "1 -1 1 -1 1 -1 ");
check("s2", run(s2), "7 -2 7 -2 7 -2 ");
check("s3", run(s3), "1 -3 1 -3 1 -3 ");
check("s4", run(s4), "9 9 9 9 9 9 ");
check("s5", run(s5), "1 -5 1 -5 1 -5 ");
check("s6", run(s6), "1 -6 1 -6 1 -6 ");
check("s7", run(s7), "1 -7 1 -7 1 -7 ");
check("s8", run(s8), "3003 300 3003 300 3003 300 ");
check("s9", run(s9), "33 0 33 0 33 0 ");
check("s12", run(s12), "2 -12 2 -12 2 -12 ");
check("s13", run(s13), "1 -13 1 -13 1 -13 ");
check("s16", run(s16), "16 -16 16 -16 16 -16 ");

for (let i = 0; i < 6; i++) {
  s10(i % 2);
}
check("log", String(log), "369");

let u = "";
for (let i = 0; i < 6; i++) {
  try {
    u += s17(i % 2) + " ";
  } catch (e) {
    u += "T ";
  }
}
check("s17", u, "1 T 1 T 1 T ");
