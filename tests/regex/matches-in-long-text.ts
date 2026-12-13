// Matches found one after another in a long text: positions, captures, replacements and pieces.
const sum = (list: any[]): number => list.reduce((total, x) => (total * 31 + x) % 1000003, 7);
for (const part of ["olá, mundo 12; ", "a😀b mundo 😁7 ", "plain mundo 42 "]) {
  const text = part.repeat(80);
  for (const re of [/mundo/g, /\d+/g, /(?=m)\w+/g, /(\w)(?<=u)n/g, /[^ ]+/gu, /😀|o/gu, /(?<word>\w+) (\S)/g, /x*/g]) {
    const at: number[] = []; let m: any; let n = 0; re.lastIndex = 3;
    while ((m = re.exec(text)) && n++ < 400) { at.push(m.index, m[0].length, re.lastIndex); if (m[0] === "") re.lastIndex++; }
    console.log(n, sum(at), text.replace(re, "<$&>").length, text.split(re).length, [...text.matchAll(re)].length, text.search(re), (text.match(re) || []).length);
  }
  const sticky = /\w+/y; sticky.lastIndex = part.length * 50; console.log(sticky.exec(text)?.index, sticky.lastIndex);
  const other = text.replace(/mundo/g, "murro"); console.log(/mundo/.test(text), /mundo/.test(other), /murro/.exec(other)!.index);
}
