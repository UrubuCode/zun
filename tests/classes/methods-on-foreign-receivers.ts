// A method called on an object of another kind reads, writes and calls by name.
class T {
  count: number = 1;
  flag: boolean = true;
  label = "t";
  bump(): any { this.count = this.count + 1; return this.count; }
  probe(): any { return [this instanceof T, (() => this instanceof T)(), this.flag, typeof this.label].join(); }
  relay(x: any): any { return this.helper(x) + "!"; }
  helper(x: any): any { return "T" + x; }
  clear(): any { if (this.flag) { this.flag = false; } return this; }
}
const proto: any = T.prototype;
console.log(proto.probe.call({}), proto.probe.call(new T()), proto.probe.call({ flag: 7, label: 1 }));
const plain: any = { count: 5 };
console.log(proto.bump.call(plain), plain.count);
const empty: any = {};
console.log(Number.isNaN(proto.bump.call(empty)), Object.keys(empty).join());
console.log(proto.relay.call({ helper: (x: any) => "plain" + x }, 1), proto.relay.call(new T(), 3));
try { proto.relay.call({}, 4); } catch (e: any) { console.log(e.name); }
const unbound: any = proto.clear.bind({});
console.log(Object.keys(unbound()).length);
let total = 0;
for (let i = 0; i < 3000; i++) total += proto.bump.call(i % 2 ? { count: i } : new T());
console.log(total);
console.log(Buffer.isBuffer(new Uint8Array(2)), (new Uint8Array(2) as any) instanceof Buffer, Buffer.alloc(1) instanceof Buffer, Buffer.isBuffer(Buffer.from(new ArrayBuffer(4), 0, 4)));
