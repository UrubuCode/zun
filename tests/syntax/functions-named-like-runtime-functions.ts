// The same, with functions.
function max(a: any, b: any) { return "my max " + a + b; } function clamp() { return "my clamp"; } function setTimeoutX() {} function sign(n: number) { return n * 100; }
console.log(max(1, 2), clamp(), sign(2), Math.max(4, 5), Math.sign(-3)); const f: any = max; console.log(f(3, 4), [1].map(sign)[0], max.name, typeof max, (max as any).call(null, 5, 6)); function inner() { return max("i", "n") + clamp(); } console.log(inner());
const floor = (x: any) => "fl" + x; console.log(floor(2.5), Math.floor(2.5)); function useFloor() { return floor(1) + Math.floor(1.5); } console.log(useFloor()); const parseInt2 = parseInt; console.log(parseInt2("12px"));
{ const min = 5; console.log(min); } const { abs, pow } = { abs: 1, pow: 2 }; function dd() { return abs + pow; } console.log(dd()); let sum: any = 0; sum += 1;
