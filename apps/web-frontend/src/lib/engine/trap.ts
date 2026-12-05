// What a worker counts as a trap of the engine's WebAssembly instance.

/**
 * A Rust panic aborts, and the abort is a WebAssembly trap (`RuntimeError`). A
 * stack overflow in wasm is a `RangeError` in Chromium and WebKit and an
 * `InternalError` in Firefox. After any of them the instance may be torn, so
 * the worker counts them all as traps: a new engine is always safe.
 */
export const isTrap = (error: unknown): boolean =>
  error instanceof WebAssembly.RuntimeError ||
  error instanceof RangeError ||
  (error instanceof Error && error.name === "InternalError");
