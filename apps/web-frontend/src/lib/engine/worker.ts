// The engine worker: a dedicated module Worker that loads the sync engine's
// WASM module (`kamori_engine`) and answers the page's requests.
import initEngine, { engine_version } from "#lib/wasm/kamori-engine/kamori_engine.js";

// The web app type-checks with the DOM library, so name only what a dedicated
// worker scope offers here.
interface EngineScope {
  addEventListener(type: "message", listener: (event: MessageEvent<{ type?: unknown }>) => void): void;
  postMessage(message: unknown): void;
}

const scope = self as unknown as EngineScope;
// A module that fails to load is reported as the worker's error, so the page
// sees the failure instead of waiting for an answer that never comes.
const loaded = initEngine().then(
  () => true,
  (error: unknown) => {
    reportError(error);
    return false;
  },
);

scope.addEventListener("message", (event) => {
  if (event.data?.type !== "version") return;
  void loaded.then((ok) => {
    if (ok) scope.postMessage({ type: "version", version: engine_version() });
  });
});
