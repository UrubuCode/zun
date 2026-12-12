// A UTF-16 search compares whole code units; an encoding is converted to a string.
const hays: any[] = [Buffer.from("abcabc", "ucs2"), Buffer.from("ff"), Buffer.from("aabbaabb"), Buffer.alloc(0)];
const needles: any[] = [Buffer.from("c", "ucs2"), "c", Buffer.from("f"), Buffer.from("aab"), Buffer.from("aa"), Buffer.alloc(0), "", Buffer.from("bc", "ucs2"), "bca"];
const offsets: any[] = [undefined, 0, 1, 2, 3, 5, 6, 11, 12, 40, -1, -2, -3, -5, -12, -40];
for (const hay of hays) for (const needle of needles) {
  const row: any[] = [];
  for (const offset of offsets) row.push(hay.indexOf(needle, offset, "ucs2"), hay.lastIndexOf(needle, offset, "utf16le"), hay.includes(needle, offset, "ucs-2") ? "y" : "n");
  console.log(row.join(" "));
}
const named: any = { toString() { return "hex"; } };
const b = Buffer.from("abc");
console.log(b.toString(named), b.indexOf("62", 0, named));
for (const bad of [5, "nope", true] as any[]) { try { console.log(b.toString(bad)); } catch (e: any) { console.log(e.name, e.code, e.message); } }
