import { dirname, resolve } from "node:path";
// Bun does not rewrite `new Worker(new URL(…))`, so the stand page and the
// workers are separate entries: `page` is the stand page, `worker` is the web
// app's own engine worker, and `helper` reads and writes OPFS for the tests. The engine glue keeps fetching its `.wasm`
// beside the worker bundle, as wasm-bindgen generated it.
const fixtures = dirname(new URL(import.meta.url).pathname);
const entries = {
  page: resolve(fixtures, "webEngine.ts"),
  worker: resolve(fixtures, "../../../apps/web-frontend/src/lib/engine/worker.ts"),
  helper: resolve(fixtures, "opfsHelper.ts"),
};
const entry = entries[process.argv[2]];
if (!entry) throw new Error("Usage: bun webEngine.bundle.mjs <page|worker|helper>");
const bundle = await Bun.build({ entrypoints: [entry], target: "browser", format: "esm" });
if (!bundle.success) throw new AggregateError(bundle.logs, "Web engine stand build failed");
process.stdout.write(await bundle.outputs[0].text());
