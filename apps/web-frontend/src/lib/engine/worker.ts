// The engine worker: a dedicated module Worker that loads the sync engine's
// WASM module (`kamori_engine`) and answers the page's calls. The engine's
// cache lives in OPFS, which only a dedicated worker can open synchronously.
import initEngine, { engine_version, WebEngine } from "#lib/wasm/kamori-engine/kamori_engine.js";
import type { EngineError, EngineMethod, EngineMethods, PageMessage, WorkerMessage } from "./protocol";
import { engineTokenRequests } from "./tokens";

// The web app type-checks with the DOM library, so name only what a dedicated
// worker scope offers here.
interface EngineScope {
  addEventListener(type: "message", listener: (event: MessageEvent<Partial<PageMessage>>) => void): void;
  postMessage(message: WorkerMessage): void;
}

const scope = self as unknown as EngineScope;
// The engine's requests never carry cookies, so the page gives it access tokens.
const accessTokens = engineTokenRequests((request) => scope.postMessage(request));
// A module that fails to load is reported as the worker's error, so the page
// sees the failure instead of waiting for an answer that never comes.
const loaded = initEngine().then(
  () => true,
  (error: unknown) => {
    reportError(error);
    return false;
  },
);

let engine: WebEngine | null = null;

function opened(): WebEngine {
  if (!engine) throw { code: "internal", message: "the engine is not open" } satisfies EngineError;
  return engine;
}

type Handlers = {
  [M in EngineMethod]: (
    ...args: EngineMethods[M]["args"]
  ) => Promise<EngineMethods[M]["result"]> | EngineMethods[M]["result"];
};

const handlers: Handlers = {
  version: () => engine_version(),
  open: async (options) => {
    if (engine) throw { code: "internal", message: "the engine is already open" } satisfies EngineError;
    engine = await WebEngine.open(options, (rejected: string | null) => accessTokens.ask(rejected));
    return null;
  },
  setAsideUnreadable: (options) => WebEngine.setAsideUnreadable(options),
  registerSpaceKey: async (spaceId, epoch, key, syncStartSeq) => {
    await opened().registerSpaceKey(spaceId, epoch, key, syncStartSeq);
    return null;
  },
  upsertItem: (spaceId, edit, clientOpId) => opened().upsertItem(spaceId, edit, clientOpId),
  listItems: (spaceId) => opened().listItems(spaceId),
  spaceStatuses: () => opened().spaceStatuses(),
  syncSpace: (spaceId) => opened().syncSpace(spaceId),
  close: async () => {
    const closing = engine;
    engine = null;
    if (closing) {
      try {
        await closing.close();
      } finally {
        closing.free();
      }
    }
    return null;
  },
};

/** The engine throws `{code, message, details?}`; anything else is a fault of its own. */
function engineError(error: unknown): EngineError {
  if (typeof error === "object" && error !== null && typeof (error as EngineError).code === "string") {
    const { code, message, details } = error as EngineError;
    return details === undefined ? { code, message: String(message) } : { code, message: String(message), details };
  }
  return { code: "internal", message: error instanceof Error ? `${error.name}: ${error.message}` : String(error) };
}

scope.addEventListener("message", (event) => {
  const call = event.data;
  if (call?.type === "accessToken") {
    accessTokens.receive(call);
    return;
  }
  if (call?.type !== "call" || typeof call.id !== "number") return;
  const { id, method } = call;
  const args = (call.args ?? []) as unknown[];
  void loaded.then(async (ok) => {
    if (!ok) return;
    // Only the engine's own methods, never what an object inherits.
    if (typeof method !== "string" || !Object.hasOwn(handlers, method)) {
      const error: EngineError = { code: "protocol_mismatch", message: `the engine has no method ${String(method)}` };
      scope.postMessage({ type: "reply", id, ok: false, error });
      return;
    }
    try {
      const handler = handlers[method] as (...args: unknown[]) => unknown;
      scope.postMessage({ type: "reply", id, ok: true, value: await handler(...args) });
    } catch (error) {
      scope.postMessage({ type: "reply", id, ok: false, error: engineError(error) });
    }
  });
});
