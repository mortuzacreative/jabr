// Runs one compiled program off the page's main thread, so a long loop can be stopped.
import { runModule } from "./host.mjs";

onmessage = async ({ data }) => {
  let buffered = "";
  let last = performance.now();
  const flush = () => {
    if (buffered) postMessage({ out: buffered });
    buffered = "";
    last = performance.now();
  };
  const code = await runModule(
    data,
    (text) => {
      buffered += text;
      if (buffered.length > 8192 || performance.now() - last > 50) flush();
    },
    (text) => {
      flush();
      postMessage({ err: text });
    },
  );
  flush();
  postMessage({ done: code });
};
