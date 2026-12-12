// An async function whose body is a call without a value answers undefined.
function nothing() {}
(async () => nothing())().then((x: any) => console.log("arrow", x));
(async () => console.log(await 1))().then((x: any) => console.log("log", x));
const named = async function () { return nothing(); };
named().then((x: any) => console.log("function", x));
Promise.resolve().then(async () => console.log("then")).then((x: any) => console.log("after", x));
