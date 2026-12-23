// Runs a Jabr program compiled to WebAssembly (`jabr build FILE --wasm`):
//   node jabrc/wasm/run.mjs program.wasm
// The host functions are in host.mjs. JABR_GC_STRESS=1 collects garbage at every safe point.
import { readFileSync, writeSync } from "node:fs";
import { Worker, isMainThread, workerData, parentPort } from "node:worker_threads";
import { setFlagsFromString } from "node:v8";
import { runModule } from "./host.mjs";

// Compile with V8's optimizing compiler from the start: a function that is one long loop would
// otherwise run in the baseline compiler's code to its end.
setFlagsFromString("--no-liftoff");

// The program runs in a worker with a big stack, so deep recursion (up to the 100000 nested
// calls Jabr allows) fits; the main thread only waits for its exit code.
if (isMainThread) {
  const w = new Worker(new URL(import.meta.url), { workerData: process.argv[2], resourceLimits: { stackSizeMb: 1024 } });
  w.on("message", (code) => process.exit(code));
  w.on("error", (e) => {
    writeSync(2, `error: ${e.message}\n`);
    process.exit(1);
  });
} else {
  let buffered = "";
  const flush = () => {
    if (buffered) writeSync(1, buffered);
    buffered = "";
  };
  const code = await runModule(
    readFileSync(workerData),
    (text) => {
      buffered += text;
      if (buffered.length > 1 << 16) flush();
    },
    (text) => {
      flush();
      writeSync(2, text + "\n\n");
    },
    { stress: process.env.JABR_GC_STRESS === "1" },
  );
  flush();
  parentPort.postMessage(code);
}
