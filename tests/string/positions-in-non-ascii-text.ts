// Positions in text that is not ASCII, near and far from its start, on and inside surrogate pairs.
const s = "olá, 😀 mundo € ".repeat(20); const a: any = s; const e: string[] = [];
for (const i of [0, 2, 5, 6, 7, 63, 64, 65, 66, 127, 128, 129, 200, s.length - 1, s.length, -1, 1.5, NaN]) {
  e.push([s.charCodeAt(i), a.charCodeAt(i), s[i] === a[i], JSON.stringify(s[i]), JSON.stringify(s.charAt(i)), a.codePointAt(i), JSON.stringify(a.at(i)), JSON.stringify(s.slice(i, i + 3)), JSON.stringify(a.substring(i, 70)), s.indexOf("mundo", i), a.indexOf("😀", i), a.indexOf("\ude00", i), a.indexOf("", i), s.startsWith("ol", i), a.startsWith("\ude00", i), a.endsWith("á", i), a.includes("€", i)].join("|"));
}
console.log(e.join("\n"));
console.log(s.indexOf("\ud83d"), a.endsWith("€ "), a.endsWith("\ud83d", 6), s.lastIndexOf("olá"), "é".indexOf("x"), ("é" as any).startsWith(""), ("" as any).endsWith("é"));
const w: any = Object("é😀"); console.log(JSON.stringify([w[0], w[1], w[2], w[3], w.length]));
