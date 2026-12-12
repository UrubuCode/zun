// Iterating a value that is not iterable is a catchable TypeError, whatever the value.
function loop(v: any): void { try { for (const x of v) {} console.log("ran"); } catch (e: any) { console.log("loop", e.name); } }
const values: any[] = [0, 1, 731, -1, 2.5, {}, null, undefined, true, () => 1, { [Symbol.iterator]: 1 }, "", [], new Set([1])];
for (const value of values) {
  loop(value);
  try { console.log([...value].length); } catch (e: any) { console.log("spread", e.name); }
  try { console.log(Math.max(...value)); } catch (e: any) { console.log("max", e.name); }
}
function* three() { yield 3; yield 8; yield 5; }
const numbers = [4, 9, 2];
console.log(Math.max(...(three() as any)), Math.min(...new Set([6, 2])), Math.max(...numbers), Math.max(...numbers, 10), Math.min(...[]));
