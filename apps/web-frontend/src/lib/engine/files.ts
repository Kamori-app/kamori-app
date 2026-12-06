// The engine's files of an account: its cache in the origin's private file
// system (OPFS), in `kamori-web/<scope>/<generation>`, beside the file naming
// the current generation. Only an explicit "delete local data" removes them.
import { engineChannelName } from "./protocol";

/** The engine's directory in OPFS (`ROOT` in the core's `web_api.rs`). */
export const ENGINE_ROOT = "kamori-web";
/** How long a removal waits for the tab that owns the engine to let go of its files. */
export const RELEASE_TIMEOUT_MS = 10_000;
/** A worker that has just ended may hold a file a moment longer. */
const REMOVE_ATTEMPTS = 30;
const REMOVE_RETRY_MS = 100;

const notFound = (error: unknown) => (error as DOMException | null)?.name === "NotFoundError";

/** Removes `kamori-web/<scope>` with every generation in it; nothing to remove is no error. */
async function removeDirectory(storage: StorageManager, scope: string): Promise<void> {
  let root: FileSystemDirectoryHandle;
  try {
    root = await (await storage.getDirectory()).getDirectoryHandle(ENGINE_ROOT);
  } catch (error) {
    if (notFound(error)) return;
    throw error;
  }
  for (let attempt = 1; ; attempt++) {
    try {
      await root.removeEntry(scope, { recursive: true });
      return;
    } catch (error) {
      if (notFound(error)) return;
      if (attempt >= REMOVE_ATTEMPTS) throw error;
      await new Promise((resolve) => setTimeout(resolve, REMOVE_RETRY_MS));
    }
  }
}

/**
 * Removes the account's engine files. The caller stops the account's engine
 * first (`signOutEngine`): a worker that holds the files open makes the removal
 * fail. The removal runs under the account's lock, which the owner's worker
 * holds while it lives, so it starts once that worker has ended, and no tab
 * opens the engine again meanwhile. If the lock does not come within
 * {@link RELEASE_TIMEOUT_MS}, the files are removed without it, if they can be.
 */
export async function removeEngineFiles(scope: string): Promise<void> {
  const storage = globalThis.navigator?.storage;
  // Without OPFS the engine never ran here.
  if (!storage?.getDirectory) return;
  const locks = globalThis.navigator.locks;
  if (!locks) return removeDirectory(storage, scope);
  let entered = false;
  try {
    await locks.request(engineChannelName(scope), { signal: AbortSignal.timeout(RELEASE_TIMEOUT_MS) }, async () => {
      entered = true;
      await removeDirectory(storage, scope);
    });
  } catch (error) {
    const name = (error as DOMException | null)?.name;
    if (entered || (name !== "TimeoutError" && name !== "AbortError")) throw error;
    await removeDirectory(storage, scope);
  }
}

// --- Files a removal left behind ----------------------------------------------------

/**
 * The `localStorage` key of the accounts whose engine files a removal could not
 * delete: a list of scopes (hashes), nothing else. The next start removes them.
 */
export const PENDING_REMOVALS_KEY = "kamori-web-engine:pending-removals";

/** The part of `localStorage` the pending removals use. */
export interface RemovalStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

const SCOPE_PATTERN = /^[0-9a-f]{64}$/;

const browserStorage = (): RemovalStorage | null => {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    // Storage is blocked for this page.
    return null;
  }
};

function pendingScopes(storage: RemovalStorage): string[] {
  let value: unknown;
  try {
    value = JSON.parse(storage.getItem(PENDING_REMOVALS_KEY) ?? "[]");
  } catch {
    return [];
  }
  return Array.isArray(value)
    ? [...new Set(value.filter((scope): scope is string => typeof scope === "string" && SCOPE_PATTERN.test(scope)))]
    : [];
}

function keepPendingScopes(storage: RemovalStorage, scopes: string[]): void {
  if (scopes.length === 0) storage.removeItem(PENDING_REMOVALS_KEY);
  else storage.setItem(PENDING_REMOVALS_KEY, JSON.stringify(scopes));
}

/** Records that `scope`'s engine files are still there, for the next start to remove. */
export function rememberPendingRemoval(scope: string, storage: RemovalStorage | null = browserStorage()): void {
  if (!storage) return;
  try {
    const scopes = pendingScopes(storage);
    if (!scopes.includes(scope)) keepPendingScopes(storage, [...scopes, scope]);
  } catch {
    // Storage is full or blocked: the files stay until the account's data is deleted again.
  }
}

/**
 * Removes the engine files a removal left behind, one account after another, and
 * forgets each one it removed; the others wait for the next start.
 */
export async function retryPendingRemovals(
  remove: (scope: string) => Promise<void> = removeEngineFiles,
  storage: RemovalStorage | null = browserStorage(),
): Promise<void> {
  if (!storage) return;
  let scopes: string[];
  try {
    scopes = pendingScopes(storage);
    // Drop what is not a list of scopes.
    keepPendingScopes(storage, scopes);
  } catch {
    return;
  }
  for (const scope of scopes) {
    try {
      await remove(scope);
    } catch {
      continue;
    }
    try {
      keepPendingScopes(storage, pendingScopes(storage).filter((pending) => pending !== scope));
    } catch {
      return;
    }
  }
}

let retried: Promise<void> | null = null;

/** The removal of what an earlier removal left, once per page: the app's start runs it before any engine. */
export function retryPendingRemovalsOnce(): Promise<void> {
  retried ??= retryPendingRemovals().catch(() => {});
  return retried;
}
