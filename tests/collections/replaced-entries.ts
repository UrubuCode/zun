// Entries replaced one by one in a Set and a Map, also during forEach.
const s = new Set<any>(); const items: any[] = []; for (let i = 0; i < 12; i++) { items.push({ i }); s.add(items[i]); }
for (let i = 0; i < 12; i++) { s.delete(items[i]); s.add({ i: i + 100 }); } console.log(s.size, [...s].map((x) => x.i).join());
for (const n of [5, 6, 12, 24, 48, 100]) { const m = new Map<any, number>(); let keys: any[] = []; for (let i = 0; i < n; i++) { const k = { i }; keys.push(k); m.set(k, i); } let sum = 0; for (let r = 0; r < 10; r++) { const next: any[] = []; for (const k of keys) { m.delete(k); const q = { i: k.i + 1 }; m.set(q, q.i); next.push(q); } keys = next; } m.forEach((v) => { sum += v; }); console.log(n, m.size, sum, m.get(keys[0])); }
const live = new Set<number>([0, 1, 2, 3, 4, 5]); let seen = 0; live.forEach((v) => { seen++; live.delete(v); if (v < 500) live.add(v + 6); }); console.log(seen, live.size);
const words = new Set<string>(); for (let i = 0; i < 200; i++) { words.add("w" + i); if (i >= 12) words.delete("w" + (i - 12)); } console.log(words.size, [...words][0]);
