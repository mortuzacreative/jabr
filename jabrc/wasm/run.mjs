// Runs a Jabr program compiled to WebAssembly (`jabr build FILE --wasm`):
//   node jabrc/wasm/run.mjs program.wasm
// The host functions are in host.mjs.
import { readFileSync, writeSync } from "node:fs";
import { Worker, isMainThread, workerData, parentPort } from "node:worker_threads";
import { runModule } from "./host.mjs";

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
  );
  flush();
  parentPort.postMessage(code);
}
