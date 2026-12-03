// ToInt32 / ToUint32 of bitwise operands by static operand type: a plain
// number, a number converted from a narrow integer, from a 64-bit integer, and
// literals. Every operator, the operand on either side, and unary `~`.

function row(label: string, x: number): void {
  console.log(label + " " + (x & 3) + " " + (x | 3) + " " + (x ^ 3) + " " + (x << 3) + " " + (x >> 3) + " " + (x >>> 3) + " " + ~x);
  console.log(label + " r " + (3 & x) + " " + (3 | x) + " " + (3 ^ x) + " " + (3 << x) + " " + (3 >> x) + " " + (3 >>> x));
}

const a: number = -1;
row("f64_neg1", a);
row("f64_u32max", 4294967295);
row("f64_nan", NaN);
row("f64_inf", Infinity);
row("f64_ninf", -Infinity);
row("f64_1e21", 1e21);
row("f64_beyond53", 9007199254740993);
row("f64_frac", 3.9);

const n: int = -5;
row("int_neg", n as number);
const m: int = -1;
row("int_neg1", m as number);
const small: i8 = -128;
row("i8", small as number);
const wide: u32 = 4294967295;
row("u32", wide as number);

const big: i64 = 5000000000;
row("i64_big", big as number);
const nbig: i64 = -5000000001;
row("i64_nbig", nbig as number);

console.log("edges " + ((-1) >>> 0) + " " + (NaN | 0) + " " + (Infinity | 0) + " " + (9223372036854775808 | 0) + " " + (1e21 | 0));

// The conversion is inline here, so the operand reaching each operator is the
// converted integer itself rather than a number parameter.
function inline_ints(): void {
  const n: int = -5;
  const small: i8 = -128;
  const wide: u32 = 4294967295;
  const big: i64 = 5000000000;
  console.log("inl_int " + ((n as number) & 3) + " " + ((n as number) | 3) + " " + ((n as number) ^ 3) + " " + ((n as number) << 3) + " " + ((n as number) >> 1) + " " + ((n as number) >>> 0) + " " + ~(n as number));
  console.log("inl_int_r " + (3 & (n as number)) + " " + (3 | (n as number)) + " " + (3 ^ (n as number)) + " " + (3 << (n as number)) + " " + (3 >> (n as number)) + " " + (-1 >>> (n as number)));
  console.log("inl_i8 " + ((small as number) & 255) + " " + ((small as number) >>> 24) + " " + ~(small as number));
  console.log("inl_u32 " + ((wide as number) | 0) + " " + ((wide as number) >>> 0) + " " + ((wide as number) >> 4) + " " + ~(wide as number));
  console.log("inl_i64 " + ((big as number) & 255) + " " + ((big as number) | 0) + " " + ((big as number) >>> 0) + " " + ~(big as number));
}
inline_ints();
