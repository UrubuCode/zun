// `arguments` in a constructor of a class that closes over variables.
const R: any = {};
(function (): void { const KK: any = "kk"; class Y { n: any; constructor(type?: any, o: any = undefined) { this.n = arguments.length; } d(a: any = KK): any { return a; } } R.Y = Y; })();
console.log(new R.Y().n, new R.Y(1).n, new R.Y(1, 2).n, new R.Y(1, 2, 3).n);
