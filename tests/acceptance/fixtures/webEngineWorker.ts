// The stand's engine worker: the web app's own worker, plus one hook a test
// uses to make the engine panic. It takes randomness away, so the engine's next
// encryption panics in Rust (`OsRng`), which the `panic = "abort"` build turns
// into a WebAssembly trap. The engine module itself has no hook: production
// cannot reach this path, because `crypto.getRandomValues` does not fail there.
import "../../../apps/web-frontend/src/lib/engine/worker.ts";

self.addEventListener("message", (event: MessageEvent<{ type?: string }>) => {
  if (event.data?.type !== "stand:breakRandomness") return;
  const refuse = () => {
    throw new DOMException("The stand took randomness away", "OperationError");
  };
  Object.defineProperty(Crypto.prototype, "getRandomValues", { value: refuse, configurable: true, writable: true });
  Object.defineProperty(self.crypto, "getRandomValues", { value: refuse, configurable: true, writable: true });
});
