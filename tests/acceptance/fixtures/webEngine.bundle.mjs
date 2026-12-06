import { dirname, resolve } from "node:path";
// Bun does not rewrite `new Worker(new URL(…))`, so the stand pages and the
// workers are separate entries: `page` is the stand page, `tabs` the page of a
// tab with the engine client (`webEngineTabs.ts`), `worker` is the web
// app's own engine worker with the stand's panic hook (`webEngineWorker.ts`),
// `helper` reads and writes OPFS for the tests, and `app-worker` is the web
// app's engine worker as it is, for the mounted UI gates. The engine glue keeps
// fetching its `.wasm` beside the worker bundle, as wasm-bindgen generated it.
const fixtures = dirname(new URL(import.meta.url).pathname);
const entries = {
  page: resolve(fixtures, "webEngine.ts"),
  tabs: resolve(fixtures, "webEngineTabs.ts"),
  worker: resolve(fixtures, "webEngineWorker.ts"),
  helper: resolve(fixtures, "opfsHelper.ts"),
  "app-worker": resolve(fixtures, "../../../apps/web-frontend/src/lib/engine/worker.ts"),
};
const entry = entries[process.argv[2]];
if (!entry) throw new Error("Usage: bun webEngine.bundle.mjs <page|tabs|worker|helper|app-worker>");
const bundle = await Bun.build({ entrypoints: [entry], target: "browser", format: "esm" });
if (!bundle.success) throw new AggregateError(bundle.logs, "Web engine stand build failed");
process.stdout.write(await bundle.outputs[0].text());
