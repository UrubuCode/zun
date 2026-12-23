// `super` in the methods of an object literal (§13.3.7): the home object is
// the literal itself, so the lookup starts at the literal's prototype, with the
// current `this` as the receiver.

const base: any = {
  hello(): string {
    return "hello from " + (this as any).name;
  },
  get kind(): string {
    return "kind of " + (this as any).name;
  },
};

const child: any = {
  name: "child",
  seen: "",
  hello(): string {
    return "method: " + super.hello();
  },
  get kind(): string {
    return "getter: " + super.kind;
  },
  set note(value: string) {
    (this as any).seen = value + " / " + super.hello();
  },
  pick(key: string): any {
    return super[key];
  },
  send(key: string): string {
    return super[key]();
  },
  later(): string {
    const run = () => super.hello();
    return run();
  },
};
Object.setPrototypeOf(child, base);

console.log(child.hello());
console.log(child.kind);
child.note = "set";
console.log(child.seen);
console.log(child.pick("kind"));
console.log(child.send("hello"));
console.log(child.later());

// The lookup follows the home object's prototype as it is at call time.
Object.setPrototypeOf(child, {
  hello(): string {
    return "re-parented " + (this as any).name;
  },
  kind: "plain",
});
console.log(child.hello());
console.log(child.kind);

// A borrowed method keeps its home object and takes the new receiver.
const borrower: any = { name: "borrower", hello: child.hello };
console.log(borrower.hello());

// Each evaluation of the literal is its own home object.
function make(name: string, parent: any): any {
  const made: any = {
    name,
    hello(): string {
      return super.hello();
    },
  };
  Object.setPrototypeOf(made, parent);
  return made;
}
const first = make("first", base);
const second = make("second", { hello: () => "other parent" });
console.log(first.hello());
console.log(second.hello());
