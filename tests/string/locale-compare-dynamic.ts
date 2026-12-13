// localeCompare and toLocale*Case called through `any`, with locales and options.
const w = "b a".split(" "); console.log(w.sort((p, q) => p.localeCompare(q)).join());
const names: string[] = ["b", "a", "C", "ä", "B", "file10", "file2", "Z"]; console.log(names.sort((p, q) => p.localeCompare(q)).join());
console.log(names.slice().sort((p, q) => p.localeCompare(q, undefined, { numeric: true })).join(), "a".localeCompare("A", undefined, { sensitivity: "base" }), "a".localeCompare("á", "en", { sensitivity: "base" }), "a".localeCompare("á", "en", { sensitivity: "accent" }));
const d: any = "a"; console.log(d.localeCompare("b"), d.localeCompare("a"), d.localeCompare("A") < 0, d.localeCompare(1 as any), d.localeCompare(), "a".localeCompare(d), "I".toLocaleLowerCase("tr"), d.toLocaleUpperCase(), d.toLocaleUpperCase(["tr"]), "ä".localeCompare("z", "sv"), "ä".localeCompare("z", "de"));
try { d.localeCompare("b", "en", { sensitivity: "x" }); } catch (e: any) { console.log(e.name); }
console.log(typeof d.localeCompare, [3, 20, 100].sort().join(), [true, false].sort().join());
