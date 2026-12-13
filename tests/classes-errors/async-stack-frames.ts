// The stack of an error that crosses an `await` names the functions that were waiting.
const waits = (e: any, name: string): boolean => new RegExp("at async " + name).test(String(e.stack));
async function inner(): Promise<any> { await null; throw new Error("boom"); }
async function outer(): Promise<any> { await inner(); }
const arrow = async () => { await outer(); };
async function all() { await Promise.all([null, inner()]); }
async function main() {
  try { await arrow(); } catch (e) { console.log(waits(e, "outer"), waits(e, "other")); }
  try { await all(); } catch (e) { console.log(waits(e, "all")); }
  const once = outer(); once.catch(() => {});
  try { await once; } catch (e) { console.log((e as any).message); }
}
main();
