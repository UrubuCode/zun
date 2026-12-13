// Functions as default values inside nested functions.
(function () {
  const f1 = function (x: any, s: any = () => 1): any { return { b: "obj", s: s() }; }; const f2 = (cb: any = function () { return "d"; }, n = 2) => cb() + n; const f3 = (a: any = (b: any = () => "deep") => b()) => a() + "!";
  function f4(x: any, o: any = { run: () => x * 2 }) { return o.run(); } const o: any = { m(s: any = () => 3) { return s() + 1; } }; const f5 = async (s: any = () => 4) => s() + 1; class K { v: any; constructor(s: any = () => 5) { this.v = s(); } w(s: any = () => 6) { return s(); } }
  console.log(JSON.stringify(f1(7)), f2(), f2(() => "e"), f3(), f4(4), o.m(), new K().v, new K().w(), f2.name); f5().then((v: any) => console.log(v));
})();
