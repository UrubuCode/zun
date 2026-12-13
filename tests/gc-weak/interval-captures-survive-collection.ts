// What an interval's callback captures outlives a collection that runs while the callback does.
function churn(): number { let n = 0; for (let i = 0; i < 60000; i++) { const o: any = { i, s: [i] }; n += o.s.length; } return n; }
function start(label: string, done: () => void) {
  const state = { label, seen: [] as number[] };
  let ticks = 0;
  const timer = setInterval((extra: any) => {
    ticks++;
    churn();
    state.seen.push(extra.step * ticks);
    if (ticks === 4) { clearInterval(timer); console.log(state.label, state.seen.join()); done(); }
  }, 1, { step: 10 });
}
start("first", () => start("second", () => console.log("end")));
