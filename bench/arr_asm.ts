// One function, so a `ZUN_JIT_ASM=1` dump is unambiguous. Inner loop header is
// the region to read; the outer region contains it.
function read_for(a: number[]): number {
  let s: number = 0; let k: number = 0;
  while (k < 3000) { for (let j: number = 0; j < 1000; j = j + 1) { s = s + a[j]; } k = k + 1; }
  return s;
}
const data: number[] = [];
for (let i: number = 0; i < 1000; i = i + 1) { data.push(i); }
console.log(read_for(data));
