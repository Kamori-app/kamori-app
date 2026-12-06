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
