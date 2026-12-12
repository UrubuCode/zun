// TypeScript parameter properties: `constructor(public x: T)` declares a field
// and stores the argument before the rest of the constructor runs.
class Point {
  sum = 1;
  constructor(public x: number, readonly y: number = 2, private tag: string = "p", plain: number = 0) {
    this.x += plain;
  }
  show() { return this.tag + this.x + "," + this.y + "," + this.sum; }
}
console.log(new Point(1).show(), new Point(1, 5, "q", 10).show(), Object.keys(new Point(1)).length);
class Named extends Point {
  label = "!";
  constructor(public name: string, protected items: string[] = []) { super(3); this.items.push(name); }
  all() { return this.label + this.items.join() + this.show(); }
}
console.log(new Named("n").all());
class Svc { constructor(private readonly repo: { get(): number }, public cb: (n: number) => number) {} run() { return this.cb(this.repo.get()); } }
console.log(new Svc({ get: () => 20 }, (n) => n + 1).run());
class Empty { constructor(public a?: any) {} }
const e: any = new Empty(); console.log(e.a, "a" in e, new Empty(null).a);
