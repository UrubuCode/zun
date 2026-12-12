// Timers wait for their delay, in due order; a zero delay counts as one.
const start = Date.now();
setTimeout(() => console.log("slow", Date.now() - start >= 119), 120);
setTimeout(() => console.log("one"), 1);
setTimeout(() => console.log("zero"), 0);
Promise.resolve().then(() => console.log("micro"));
let ticks = 0;
const every = setInterval(() => { if (++ticks === 3) { clearInterval(every); console.log("interval", Date.now() - start >= 59); } }, 20);
console.log("sync");
