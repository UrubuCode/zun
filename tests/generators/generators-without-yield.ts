// A generator without a yield is still a generator, wherever it is written.
function* top() { console.log("ran top"); } const t: any = top(); console.log("made", typeof t.next, JSON.stringify(t.next()));
function o() { function* inner() { console.log("ran inner"); } const t: any = inner(); console.log("made", typeof t, JSON.stringify(t.next())); function* r() { return 5; } console.log(JSON.stringify((r() as any).next())); } o();
const ob: any = { *g() { return 3; }, async *ag() { return 4; } }; console.log(JSON.stringify(ob.g().next()), [...ob.g()].length); ob.ag().next().then((v: any) => console.log(JSON.stringify(v)));
class C { *m() { } static *s() { return 1; } } console.log([...new C().m()].length, JSON.stringify(C.s().next()));
let turns = 0; for (const v of { *[Symbol.iterator]() {} } as any) turns++; console.log("turns", turns);
