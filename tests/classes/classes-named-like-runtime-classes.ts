// A program class may share the name of a runtime one; the runtime keeps its own.
class Event { kind = "mine"; constructor(public type: string) {} describe() { return this.kind + ":" + this.type; } }
class URL { x = 1; } class Response { static make() { return new Response(); } ok = "mine"; } class MessageChannel { p = 9; } class Headers extends URL { y = 2; }
const e = new Event("t"); console.log(e.describe(), e instanceof Event, e.constructor === Event, Event.name, new URL().x, Response.make().ok, new MessageChannel().p, new Headers().x + new Headers().y);
const t = new EventTarget(); t.addEventListener("go", (ev: any) => console.log("native", ev.type, ev instanceof Event)); t.dispatchEvent(new CustomEvent("go"));
const ac = new AbortController(); ac.signal.addEventListener("abort", () => console.log("aborted")); ac.abort(); console.log(ac.signal.aborted);
function f() { class Blob { z = 3; } return new Blob().z; } console.log(f(), typeof Blob, new Blob(["a"]).size);
class Date2 extends Date {} console.log(new Date2(0).getTime()); class Node { next: any = null; constructor(public v: number) {} } const n = new Node(1); n.next = new Node(2); console.log(n.next.v);
try { null!.x; } catch (err: any) { console.log(err instanceof TypeError, err.name); }
