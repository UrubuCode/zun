// Frames of a stack: function names, lines and columns of the program's own code.
function frames(text: string): string {
  return text.split("\n").slice(1).filter((l) => /\.ts:\d+:\d+\)?$/.test(l)).map((l) => {
    const place = /:(\d+):(\d+)\)?$/.exec(l)!; const named = /at (.+) \(/.exec(l);
    return (named === null || named[1].includes("anonymous") ? "-" : named[1]) + "@" + place[1];
  }).join(" ");
}
const column = (text: string) => /:(\d+)\)?$/.exec(text.split("\n")[1])![1];
function inner(): any { return new Error("x").stack; }
class K {
  m() { return inner(); }
  static s() { return new K().m(); }
  get g() { return new TypeError("g").stack; }
}
console.log(frames(inner()), column(inner()));
console.log(frames(K.s()));
console.log(frames(new K().g as any), column(new K().g as any));
const arrow = () => {
  const é = "ü"; return new Error(é).stack as any;
};
console.log(frames(arrow()), column(arrow()));
[1].forEach(() => console.log(frames(new Error("cb").stack as any)));
try { (null as any).foo; } catch (e: any) { console.log(frames(e.stack)); }
try { decodeURIComponent("%"); } catch (e: any) { console.log(frames(e.stack)); }
function deep(n: number): any { return n === 0 ? new Error("deep").stack : deep(n - 1); }
console.log(deep(30).split("\n").length);
(Error as any).prepareStackTrace = (_: any, sites: any[]) => sites;
const site: any = (function here() { return (new Error("q") as any).stack; })()[0];
console.log(site.getFunctionName(), site.getLineNumber(), site.getColumnNumber(), /stack-places\.ts$/.test(site.getFileName()));
