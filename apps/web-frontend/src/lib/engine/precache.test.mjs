import { describe, expect, test } from "bun:test";
import { isEngineAsset } from "./precache.ts";

describe("service worker precache", () => {
  test("leaves the engine module and its worker out", () => {
    for (const path of [
      "/_app/immutable/workers/worker-B9x2kQ1a.js",
      "/_app/immutable/workers/chunks/Dk3n0P2z.js",
      "/_app/immutable/workers/assets/kamori_engine_bg-Ab12Cd34.wasm",
      "/_app/immutable/assets/kamori_engine_bg.Ab12Cd34.wasm",
    ]) expect(isEngineAsset(path)).toBe(true);
  });

  test("keeps the shell, including the crypto module of the sign-in pages", () => {
    for (const path of [
      "/_app/immutable/entry/start.Bq1x2Y3z.js",
      "/_app/immutable/chunks/Dk3n0P2z.js",
      "/_app/immutable/assets/crypto_core_lib_bg.Ab12Cd34.wasm",
      "/_app/immutable/assets/0.Cx9y8Z7w.css",
      "/favicon.svg",
      "/app/kamori_engine",
    ]) expect(isEngineAsset(path)).toBe(false);
  });
});
