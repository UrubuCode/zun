// An own property hides a method replaced on the prototype, when read as when called.
class A { emit(t: any): any { return "A"; } }
class B extends A {}
class C extends B { emit(t: any): any { return "C" + super.emit(t); } }
(A as any).prototype.emit = function (): any { return "patched"; };
const noop: any = () => "noop";
for (const K of [A, B, C] as any[]) {
  const o: any = new K();
  const before = o.emit;
  o.emit = noop;
  console.log(K.name, o.emit === noop, o["emit"] === noop, o.emit("x"), before === K.prototype.emit);
  o.emit = undefined;
  console.log(o.emit, "emit" in o);
  delete o.emit;
  console.log(o.emit === K.prototype.emit, o.emit("y"));
  const key: any = "emit";
  console.log(o[key] === o.emit, typeof o[key]);
}
