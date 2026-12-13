// A string written through `as any` into a field whose annotation names an
// *integer* machine type.
//
// Isolated in its own fixture on purpose: Zun's integer slot has no coercion
// for a non-integer value, and the write aborts the engine instead of throwing
// (`zun_interp::value::as_int`, "expected int, found Str"), which would hide
// every later probe in the same file. node and Bun strip the annotation and
// store the string.
//
// `i32` is one of Zun's machine integer types; to node and Bun it is a type
// name they erase, which is exactly why a program can reach this slot with a
// string and no diagnostic anywhere.
export {};

class Counter {
  n: i32 = 1;
}

const counter = new Counter();
try {
  (counter as any).n = "text";
  console.log("write=ok");
} catch (e: any) {
  console.log("write!" + e.name);
}
console.log("read=" + String(counter.n) + "|" + typeof counter.n);
console.log("plus=" + String(counter.n + 1));
console.log("json=" + JSON.stringify(counter));
