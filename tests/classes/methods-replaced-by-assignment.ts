// A method assigned over, on an instance or on a prototype, is the one every call reaches.
class Stream {
  log: any[] = [];
  name = "s";
  write(chunk: any, ...rest: any[]): any { this.log.push("base:" + chunk + rest.length); return this; }
  end(): any { this.write("end"); return "ended"; }
  untouched(): string { return "u" + this.name; }
}
class File extends Stream {
  constructor(fn?: any) { super(); if (fn) this.write = fn; }
}
const plain = new Stream();
plain.write("a").write("b", 1, 2);
console.log(plain.log.join(), plain.end(), plain.untouched());
const own = new Stream();
own.write = function (this: any, chunk: any) { this.log.push("own:" + chunk); return this; };
own.write("x");
own.end();
console.log(own.log.join(), plain.write === (Stream.prototype as any).write, own.write === plain.write);
const custom = new File(function (this: any, chunk: any) { this.log.push("ctor:" + chunk); });
custom.write("y");
custom.end();
console.log(custom.log.join());
const original: any = Stream.prototype.write;
Stream.prototype.write = function (this: any, ...args: any[]): any { this.log.push("patched"); return original.apply(this, args); };
const later = new File();
later.write("z", 1);
later.end();
console.log(later.log.join());
const loose: any = new Stream();
loose.write("w");
console.log(loose.log.join(), typeof loose.write, loose.write === Stream.prototype.write);
delete (own as any).write;
own.write("back");
console.log(own.log.join());
class Sub extends Stream { write(chunk: any): any { this.log.push("sub"); return super.write(chunk); } }
const sub = new Sub();
sub.write("q");
console.log(sub.log.join());
Object.defineProperty(Stream.prototype, "end", { value: () => "redefined", configurable: true, writable: true });
console.log(new Stream().end(), new File().end());
own.write = 5 as any;
try { own.write("no"); } catch (e: any) { console.log(e.name); }
