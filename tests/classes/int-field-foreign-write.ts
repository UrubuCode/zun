// A string written through `as any` into a field whose annotation names an
// *integer* machine type.
//
// Isolated in its own fixture on purpose: Zun's integer slot holds one exact
// integer, so a string has no representative in it and the write is a
// `TypeError` (`zun_interp::value::slot_fit`), where node and Bun strip the
// annotation and store the string. The fixture therefore diverges by design,
// and it is kept apart so the divergence does not hide later probes.
//
// It used to *abort the engine* here ("expected int, found Str" in
// `Value::as_int`); the refusal is what replaced that.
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
