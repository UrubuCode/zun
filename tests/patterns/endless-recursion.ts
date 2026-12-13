// Endless recursion is a RangeError a program catches, as many times as it happens.
// (No call is in tail position: Bun reuses the frame of those and never ends.)
function deep(n: number): number { return deep(n + 1) + 1; }
function even(n: number): boolean { return !odd(n + 1); } function odd(n: number): boolean { return !even(n + 1); }
const o: any = { f(x: any): any { return [this.f([x])]; }, get g(): any { return [this.g]; } };
const attempts: [string, () => any][] = [["self", () => deep(0)], ["mutual", () => even(0)], ["method", () => o.f(1)], ["getter", () => o.g], ["callback", () => { const cb = (): any => [1].map(cb); return cb(); }]];
for (let round = 0; round < 1; round++) for (const [name, attempt] of attempts) { try { attempt(); console.log(name, "returned"); } catch (e: any) { console.log(round, name, e instanceof RangeError, e.message); } }
function count(n: number): number { return n === 0 ? 0 : 1 + count(n - 1); } console.log(count(5000));
let finals = 0; function withFinally(n: number): void { try { withFinally(n + 1); } finally { finals++; } } try { withFinally(0); } catch (e: any) { console.log(e.name, finals > 100); }
