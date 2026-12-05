// The sync engine (its worker and WASM module) is large and only the app needs
// it, so the service worker does not precache it: sign-in pages stay light.
// It is cached on first load instead. Stage 5 revisits this for offline start.
export function isEngineAsset(path: string): boolean {
  if (!path.startsWith("/_app/immutable/")) return false;
  return path.startsWith("/_app/immutable/workers/") || path.includes("kamori_engine");
}
