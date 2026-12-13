// A method or function defined under a computed key is named after it.
const nm: any = "dyn"; const s = Symbol("q"); const lit: any = { [nm]() {}, [nm + "2"]: () => 1, ["x" + 1]: function () {}, [s]() {} }; console.log(lit.dyn.name, "|", lit.dyn2.name, "|", lit.x1.name, "|", lit[s].name); const f: any = function named() {}; const o2: any = { [nm]: f }; console.log(o2.dyn.name);
