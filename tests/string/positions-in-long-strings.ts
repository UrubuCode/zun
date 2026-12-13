// Positions and parts of strings: every edge of the index arguments, typed and through
// `any`, for ASCII text and text that is not.
const idx: any[] = [undefined, null, NaN, -0, 0, 1, 2.9, 3, 5, 6, 7, -1, -2.5, -6, -100, 100, Infinity, -Infinity, "2", "x", true, { valueOf() { return 2; } }];
const show = (v: any) => (v === undefined ? "U" : typeof v === "string" ? JSON.stringify(v) : Object.is(v, -0) ? "-0" : String(v));
for (const s of ["abcabc", "", "aéb😀c", "a\ud800b"] as string[]) {
  const a: any = s;
  for (const name of ["charCodeAt", "codePointAt", "charAt", "at"]) console.log(name, idx.map((i) => show(a[name](i))).join(), show(a[name]()));
  for (const name of ["substring", "slice", "substr"]) { console.log(name, idx.map((i) => show(a[name](i))).join(), show(a[name]())); console.log(name + "2", idx.map((i) => idx.map((j) => a[name](i, j)).join("|")).join(";").length, idx.map((i) => show(a[name](1, i))).join()); }
  for (const name of ["indexOf", "includes", "startsWith", "endsWith", "lastIndexOf"]) for (const n of ["", "a", "bc", "c", "é", "😀", "zzzzzzzz", "\ude00"]) console.log(name, show(n), show(a[name](n)), idx.map((i) => show(a[name](n, i))).join());
  console.log(show(a.indexOf()), show(a.includes(undefined)), show(a.indexOf(1 as any)), show(s.slice(1, 3)), show(s.slice(-2)), show(s.substring(4, 1)), show(s.at(-1)), show(s.at(99)), s.indexOf("bc"), s.indexOf("q"), show(s.slice(3, 1)), s.charCodeAt(1), show(s.charAt(9)));
}
function hot(t: string) { let n = 0; for (let i = 0; i < 3000; i++) { n += t.slice(i, i + 3).length + t.substring(i, i + 2).length + t.indexOf("b") + t.charCodeAt(i); } return n; } console.log(hot("ab".repeat(2000)), hot("éb".repeat(2000)));
const b = Buffer.from("héllo wörld"); for (const e of ["utf8", "latin1", "hex", "base64", "ascii", "utf16le"] as any[]) console.log(e, b.toString(e, 1, 5), b.toString(e, 3), b.toString(e, -2, 4), b.toString(e, 5, 2), b.toString(e, 2, 999));
