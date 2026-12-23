// Cross-runtime: searching for one half of a surrogate pair. The half is found
// inside the pair by every string-pattern method, and by a regular expression
// without the u flag, with and without a position argument.
// Output is ASCII-only: every non-ASCII value is printed as hex code units.

function units(s: string): string {
  const out: string[] = [];
  for (let i = 0; i < s.length; i++) out.push(s.charCodeAt(i).toString(16));
  return out.join(",");
}

function pieces(parts: string[]): string {
  return parts.map(units).join("|");
}

const HI = String.fromCharCode(0xd83d);
const LO = String.fromCharCode(0xde00);
const GRIN = HI + LO;
const S = "a" + GRIN + "b" + GRIN + "c"; // a HI LO b HI LO c

console.log("includes=" + S.includes(HI) + " " + S.includes(LO) + " " + S.includes("a" + HI) + " " + S.includes("b" + LO));
console.log("includes-hi-from=" + [0, 1, 2, 4, 5].map((p) => S.includes(HI, p)).join(","));
console.log("includes-lo-from=" + [0, 2, 3, 5, 6].map((p) => S.includes(LO, p)).join(","));
console.log("indexOf-hi-from=" + [0, 1, 2, 4, 5].map((p) => S.indexOf(HI, p)).join(","));
console.log("lastIndexOf-lo-from=" + [6, 5, 4, 2, 1].map((p) => S.lastIndexOf(LO, p)).join(","));
console.log("startsWith=" + S.startsWith("a" + HI) + " " + S.startsWith(HI) + " " + S.startsWith(HI, 1) + " " + S.startsWith(LO, 2) + " " + S.startsWith(LO + "b" + HI, 2) + " " + S.startsWith(HI, 2));
console.log("endsWith=" + S.endsWith(LO + "c") + " " + S.endsWith(LO) + " " + S.endsWith(HI, 2) + " " + S.endsWith(LO, 3) + " " + S.endsWith(LO + "b" + HI, 5) + " " + S.endsWith(HI, 3));

console.log("replace-hi=" + units(S.replace(HI, "X")));
console.log("replace-lo-context=" + units(S.replace(LO, "[$`|$&|$']")));
console.log("replace-restored=" + (S.replace(HI, "$&") === S) + " " + (S.replaceAll(LO, "$&") === S));
console.log("replace-absent=" + (S.replace("z" + HI, "X") === S));
console.log("replaceAll-hi=" + units(S.replaceAll(HI, "X")));
console.log("replaceAll-head=" + units(S.replaceAll("a" + HI, "Y")));

console.log("split-hi=" + pieces(S.split(HI)));
console.log("split-lo=" + pieces(S.split(LO)));
console.log("split-lo-limit=" + pieces(S.split(LO, 2)));

console.log("search=" + S.search(new RegExp(HI)) + " " + S.search(new RegExp(LO)) + " u=" + S.search(new RegExp(HI, "u")) + " " + S.search(new RegExp(LO, "u")));
console.log("test=" + new RegExp(HI).test(S) + " " + new RegExp(LO).test(S) + " u=" + new RegExp(HI, "u").test(S) + " " + new RegExp(LO, "u").test(S));

// The same operations on an untyped receiver.
const d: any = S;
console.log("any-includes=" + d.includes(HI) + " " + d.includes(LO, 3) + " startsWith=" + d.startsWith("a" + HI) + " endsWith=" + d.endsWith(LO + "c"));
console.log("any-replace=" + units(d.replace(HI, "X")) + " all=" + units(d.replaceAll(LO, "Y")));
console.log("any-split=" + pieces(d.split(HI)));
