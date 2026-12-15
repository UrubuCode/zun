// `any` arithmetic whose operands are statically `number` is folded to plain
// f64 arithmetic by the compiler (`zun_sema::numeric_fold`). Every case here
// must print exactly what node prints, folded or not.

function show(label: string, v: any): void {
  console.log(label, Object.is(v, -0) ? "-0" : v, typeof v);
}

// Both operands are boxed numbers: these are the folded forms.
function add(a: number, b: number): any {
  return (a as any) + (b as any);
}
function sub(a: number, b: number): any {
  return (a as any) - (b as any);
}
function mul(a: number, b: number): any {
  return (a as any) * (b as any);
}
function div(a: number, b: number): any {
  return (a as any) / (b as any);
}
function rem(a: number, b: number): any {
  return (a as any) % (b as any);
}
function lt(a: number, b: number): boolean {
  return (a as any) < (b as any);
}
function le(a: number, b: number): boolean {
  return (a as any) <= (b as any);
}
function gt(a: number, b: number): boolean {
  return (a as any) > (b as any);
}
function ge(a: number, b: number): boolean {
  return (a as any) >= (b as any);
}
function seq(a: number, b: number): boolean {
  return (a as any) === (b as any);
}
function sne(a: number, b: number): boolean {
  return (a as any) !== (b as any);
}
function leq(a: number, b: number): boolean {
  return (a as any) == (b as any);
}
function lne(a: number, b: number): boolean {
  return (a as any) != (b as any);
}
// Chained: the inner sum is itself a boxed number.
function chain(a: number, b: number, c: number): any {
  return (a as any) + (b as any) + (c as any);
}
// Consumed as a number again.
function back(a: number, b: number): number {
  return ((a as any) + (b as any)) as number;
}

// signed zero
show("-0 + -0", add(-0, -0));
show("0 + -0", add(0, -0));
show("-0 + 0", add(-0, 0));
show("-0 - 0", sub(-0, 0));
show("0 - 0", sub(0, 0));
show("-0 * 1", mul(-0, 1));
show("0 * -1", mul(0, -1));
show("1 / -0", div(1, -0));
show("-1 / 0", div(-1, 0));
show("-0 % 5", rem(-0, 5));
show("-5 % 5", rem(-5, 5));
console.log("0 === -0", seq(0, -0), "0 == -0", leq(0, -0), "0 < -0", lt(0, -0), "0 <= -0", le(0, -0));
show("back(-0, -0)", back(-0, -0));

// NaN
const nan = 0 / 0;
show("NaN + 1", add(nan, 1));
show("1 - NaN", sub(1, nan));
show("NaN * 0", mul(nan, 0));
console.log("NaN === NaN", seq(nan, nan), "NaN !== NaN", sne(nan, nan));
console.log("NaN == NaN", leq(nan, nan), "NaN != NaN", lne(nan, nan));
console.log("NaN < 1", lt(nan, 1), "NaN <= 1", le(nan, 1), "NaN > 1", gt(nan, 1), "NaN >= 1", ge(nan, 1));
console.log("1 < NaN", lt(1, nan), "1 >= NaN", ge(1, nan));

// rounding
show("0.1 + 0.2", add(0.1, 0.2));
show("0.1 + 0.2 + 0.3", chain(0.1, 0.2, 0.3));
show("0.1 * 3", mul(0.1, 3));
show("1 / 3", div(1, 3));
show("2^53 + 1", add(9007199254740992, 1));
console.log("0.1 + 0.2 === 0.3", (add(0.1, 0.2) as number) === 0.3);

// Infinity and overflow
const inf = 1 / 0;
show("MAX + MAX", add(Number.MAX_VALUE, Number.MAX_VALUE));
show("MAX * 2", mul(Number.MAX_VALUE, 2));
show("inf + -inf", add(inf, -inf));
show("inf - inf", sub(inf, inf));
show("inf * 0", mul(inf, 0));
show("5 % inf", rem(5, inf));
show("inf % 5", rem(inf, 5));
console.log("inf === inf", seq(inf, inf), "-inf < inf", lt(-inf, inf));
show("MIN_VALUE / 2", div(Number.MIN_VALUE, 2));

// mixed integer-valued and fractional doubles stay doubles
show("1 + 0.5", add(1, 0.5));
show("3 + 4", add(3, 4));
show("7 / 2", div(7, 2));
show("7 % 2.5", rem(7, 2.5));
show("2147483647 + 1", add(2147483647, 1));
show("-2147483648 - 1", sub(-2147483648, 1));
show("65536 * 65536", mul(65536, 65536));
show("back(1.5, 2.25)", back(1.5, 2.25));
console.log("1 < 2", lt(1, 2), "2 <= 2", le(2, 2), "3 > 2", gt(3, 2), "2 >= 3", ge(2, 3));

// a loop, where the accumulated rounding error must match
let acc = 0;
for (let i = 0; i < 1000; i++) {
  acc = (acc as any) + ((i as any) * (0.1 as any)) as number;
}
show("loop", acc);

// Not provably numbers: these must keep their runtime semantics.
let calls: string[] = [];
const withValueOf: any = {
  valueOf() {
    calls.push("valueOf");
    return 5;
  },
};
const withToPrimitive: any = {
  [Symbol.toPrimitive](hint: string) {
    calls.push("toPrimitive:" + hint);
    return hint === "number" ? 7 : "seven";
  },
};
const boxedNumber: any = new Number(3);
const coercible: any = "5";

show("valueOf + 1", withValueOf + (1 as any));
show("1 + valueOf", (1 as any) + withValueOf);
show("valueOf - 1", withValueOf - (1 as any));
show("valueOf < 6", withValueOf < (6 as any));
show("toPrimitive + 1", withToPrimitive + (1 as any));
show("toPrimitive - 1", withToPrimitive - (1 as any));
show("Number(3) + 1", boxedNumber + (1 as any));
show("Number(3) * 2", boxedNumber * (2 as any));
console.log("Number(3) === 3", boxedNumber === (3 as any), "Number(3) == 3", boxedNumber == (3 as any));
show("'5' + 1", coercible + (1 as any));
show("1 + '5'", (1 as any) + coercible);
show("'5' - 1", coercible - (1 as any));
show("'5' * '2'", coercible * ("2" as any));
console.log("'5' == 5", coercible == (5 as any), "'5' === 5", coercible === (5 as any));
console.log("'5' < 10", coercible < (10 as any));
console.log(calls.join(","));

// The coercion order is left to right, and a throwing one happens first.
calls = [];
const thrower: any = {
  valueOf() {
    calls.push("thrower");
    throw new Error("boom");
  },
};
const logger: any = {
  valueOf() {
    calls.push("logger");
    return 1;
  },
};
try {
  show("order", logger + thrower + (2 as any));
} catch (e) {
  console.log("caught", (e as Error).message);
}
console.log(calls.join(","));
