// The other two spellings of a reference-typed array field: `string[]` and
// `Array<T>`. Both are the same slot kind as `number[]`
// (`zun_interp::value::FIELD_ARRAY`), so they must answer identically -- kept
// apart from `null-array-slot-consumers.ts` so a spelling that stops being an
// array slot shows up as its own row rather than hiding behind `number[]`.
// Each one aborted the engine the same way before this change
// (`value.rs: expected object, found Null`).
//
// Same reproducer rule: the field is declared on both ends of one class chain,
// because a single declaration is widened to a dynamic slot by
// `zun_sema::unset_fields::may_be_unset`.
//
// Only the error name is printed: node says
// `Cannot read properties of undefined (reading 'length')`, Bun says
// `undefined is not an object (evaluating 's.ys.length')`, and Zun follows
// node's wording with `null` in place of `undefined` (a reference slot decodes
// absence as the null reference -- a layout decision recorded in
// `docs/refactor-findings.md`). The exact strings are pinned by
// `crates/zun_vm/tests/equivalence_typed_slot_loads.rs`.
export {};

class SB { ys: string[]; }
class SD extends SB { ys: string[]; }
class GB { zs: Array<number>; }
class GD extends GB { zs: Array<number>; }

const probe = (name: string, f: () => any) => {
  try {
    console.log(name, "=>", String(f()));
  } catch (e: any) {
    console.log(name, "!!", e.name);
  }
};

const s = new SD();
probe("string[].length", () => s.ys.length);
probe("string[][1]", () => s.ys[1]);
probe("string[].push", () => s.ys.push("a"));

const g = new GD();
probe("Array<T>.length", () => g.zs.length);
probe("Array<T>[1]", () => g.zs[1]);
probe("Array<T>.pop", () => g.zs.pop());
