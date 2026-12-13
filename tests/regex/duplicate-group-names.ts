// One capture name in alternatives that exclude each other (Node 23 or later).
const re = /(?<y>a)|(?<y>b)/; console.log(re.source, "b".replace(re, "X"), JSON.stringify("b".match(re)!.groups), JSON.stringify("a".match(re)!.groups), "b".match(re)!.length);
const d = /(?<year>\d{4})-(?<month>\d\d)|(?<month>\d\d)\/(?<year>\d{4})/g; console.log("2024-05 06/2023".replace(d, "[$<month>.$<year>]")); for (const m of "2024-05 06/2023".matchAll(d)) console.log(m.groups!.year, m.groups!.month, Object.keys(m.groups!).join());
console.log(/(?:(?<q>')|(?<q>"))x\k<q>/.test("'x'"), /(?:(?<q>')|(?<q>"))x\k<q>/.test("\"x\""), /(?:(?<q>')|(?<q>"))x\k<q>/.test("'x\"")); console.log("b-a".replace(/(?<k>a)|(?<k>b)/g, (...args: any[]) => "<" + args[args.length - 1].k + ">"));
for (const bad of ["(?<y>a)(?<y>b)", "(?:(?<y>a)|(?<y>b))(?<y>c)", "(?<y>a(?<y>b))", "(?:(?<y>a)|x)(?<y>b)"]) { try { new RegExp(bad); console.log("ok", bad); } catch (e: any) { console.log(e.name, bad); } }
const ind = /(?<p>a)|(?<p>b)/d.exec("xb") as any; console.log(JSON.stringify(ind.indices.groups), ind.index); console.log("ab".split(/(?<s>a)|(?<s>b)/).join("|"));
