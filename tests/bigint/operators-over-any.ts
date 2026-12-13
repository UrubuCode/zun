// Arithmetic and bitwise operators over BigInts held in `any`.
const t = (n: string, g: () => any) => { try { const v = g(); console.log(n, typeof v, String(v)); } catch (e) { console.log(n, String(e)); } };
const a: any = 10n, b: any = 3n, n: any = 2, s: any = "x"; const c = 7n;
t("add", () => a + b); t("sub", () => a - b); t("mul", () => a * b); t("div", () => a / b); t("rem", () => a % b); t("pow", () => a ** b);
t("typed+any", () => c + a); t("any-typed", () => a - c); t("typed*any", () => c * a);
t("mix+", () => a + n); t("mix*", () => n * a); t("str", () => a + s); t("neg", () => -a); t("plus", () => +a); t("not", () => ~a);
t("and", () => a & b); t("or", () => a | b); t("xor", () => a ^ b); t("shl", () => a << b); t("shr", () => a >> b); t("ushr", () => a >>> b);
t("lt", () => a < n); t("eq", () => a == 10); t("seq", () => a === 10n); t("div0", () => a / (0n as any)); t("inc", () => { let x: any = 1n; x++; ++x; x += 2n; x--; return x; });
t("typed/any", () => c / b); t("typed%any", () => c % b); t("typed**any", () => c ** b); t("typed&any", () => c & a); t("typed<<any", () => c << b); t("typed+num", () => (c as any) + 1); t("typedmix", () => c - n);
t("loop", () => { let f: any = 1n; for (let i: any = 1n; i <= 25n; i++) f *= i; return f; });
let i: any = 5n; const r: any[] = []; r.push(i++, i--, ++i, -i); console.log(r.map(String).join(), typeof i);
const o: any = { v: 3n, n: 4 }; o.v *= 2n; o.v -= 1n; o.n /= 8; o.n -= "1"; console.log(String(o.v), o.n, o.v ** 2n === 25n);
const w: any = Object(7n); console.log(String(w * w), typeof (w - 1n));
const x: any = 7, y: any = "3"; console.log(x - y, x * y, x % y, x ** y, x << y, -y, ~y, x >>> 1, null as any - (undefined as any), [5] as any - ([2] as any));
const num: number = x - y; console.log(num.toFixed(2), [10, 20, 30, 40][x - y - 1], Math.max(x - y, 2));
try { console.log((Symbol() as any) - x); } catch (e: any) { console.log(e.name); }
function div(a: any) { return typeof a === "bigint" ? a / BigInt(1000000) : a / 1000000; } console.log(String(div(5000000n)), div(5000000));
t("post", () => { let i: any = 5n; const a = i++; return a; });
t("postval", () => { let i: any = 5n; const a = i++; return i; });
t("postdec", () => { let i: any = 5n; return i--; });
t("poststr", () => { let i: any = "5"; return i++; });
t("prop", () => { const o: any = { v: 3n }; o.v++; return o.v; });
t("propr", () => { const o: any = { v: 3n }; return o.v++; });
t("typedpost", () => { let i: bigint = 5n; const a = i++; return a + i; }); t("typedbig", () => { let i = 5n; const a = i--; return a * i; });
