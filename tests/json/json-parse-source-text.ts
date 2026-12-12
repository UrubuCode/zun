// The reviver's third argument carries the source text of a primitive still as it was parsed.
const rows: string[] = [];
JSON.parse(' {"a": 1.0, "b": [2e0, "s\\u0041", "q\\"]", true, null, -0], "c": {"d": 12345678901234567890}, "a": 7, "e": {}, "f": []} ', function (key: string, value: any, context: any) {
  rows.push(key + "=" + ("source" in context ? context.source : "-"));
  return value;
} as any);
console.log(rows.join("|"));
console.log((JSON.parse('{"id":9007199254740993}', ((k: string, v: any, c: any) => (k === "id" ? BigInt(c.source) : v)) as any) as any).id);
const changed: string[] = [];
JSON.parse('[1,2,[3]]', function (this: any, key: string, value: any, context: any) {
  if (key === "0") { this[1] = 9; this[2] = [3, 4]; }
  changed.push(key + ":" + String(context.source));
  return value;
} as any);
console.log(changed.join());
