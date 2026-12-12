// Operators over operands of different kinds convert as JavaScript does.
const o = { valueOf() { return 5; } }; const arr = [7]; const n = 6; const d = new Date(3); const m = new Map(); const f = () => 1; const buf = Buffer.from([1, 0, 0, 0]);
console.log(n > (o as any), n < arr, arr >= 7, n > d, n < m, n < f, n === (arr as any), arr == 7, n != m, n - (arr as any), n * d, true + 1, n > null, undefined > n, f == f, m === m);
const u = buf.readUInt32BE(0); console.log(u % 10, u > 5.5, u / 3 > 1, u === 16777216, u + 0.5, 0.5 * u, u & 255, "a" < arr, d - 1, +d, [1] + [2], m + "", u < n);
