// Accessors on array indexes, and arrays read by object patterns.
const a: any = ["a", "b"];
a[3] = "d";
let runs = 0;
Object.defineProperty(a, 2, { enumerable: true, get() { runs++; return "c" + this.length; } });
console.log(a[2], a["2"], runs);
const b: any = ["a", "b"];
Object.defineProperty(b, 2, { enumerable: true, get: () => "c" });
console.log(b.length, b[2], b.join(), [...b].length, JSON.stringify(b));
Object.defineProperty(b, 0, { get() { throw new RangeError("r"); } });
try { console.log(b[0]); } catch (e: any) { console.log(e.name); }
const { 0: x, 1: y, length } = ["x", "y"] as any;
console.log(x, y, length);
const { 0: first, length: size, ...rest } = [7, 8, 9];
console.log(first, size, JSON.stringify(rest));
const { length: letters, 0: letter, 5: missing = "none" } = "hey" as any;
console.log(letters, letter, missing);
const { size: entries } = new Map([[1, 2]]);
const { toFixed } = 5;
function count({ length }: any[]) { return length; }
console.log(entries, typeof toFixed, count([1, 2, 3]));
