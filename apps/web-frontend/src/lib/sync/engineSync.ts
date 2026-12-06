// How the page drives the engine: what it registers from its catalog, how it
// opens the engine when its tab becomes the owner, and how the engine's items,
// trash and errors reach the view. The catalog (spaces, roles, key packages and
// names) stays in TypeScript; the engine gets the keys, as desktop's does.
import { RELOAD_TEXT } from "../engine/client";
import type { LocalEngine } from "../engine/leader";
import type {
  DeletedItem,
  EngineError,
  EngineMethod,
  EngineMethods,
  ItemBranch,
  ItemKind,
  OpenOptions,
  RememberedSpace,
} from "../engine/protocol";
import type { MaterializedPimItem } from "../pim";

/** The part of the engine client the page's sync uses. */
export interface EngineCaller {
  /** Whether this tab owns the engine and has bootstrapped it. */
  readonly isLeader: boolean;
  call<M extends EngineMethod>(method: M, args: EngineMethods[M]["args"]): Promise<EngineMethods[M]["result"]>;
}

/** The spaces of this tab's catalog the engine is to know, and every space the server listed. */
export interface EngineCatalog {
  /** The spaces this device has a key for, with their current key. */
  spaces: RememberedSpace[];
  /** Every space the server's list names, with a key here or not. */
  listedIds: string[];
}

export const isEngineError = (error: unknown): error is EngineError =>
  typeof error === "object" &&
  error !== null &&
  !(error instanceof Error) &&
  typeof (error as EngineError).code === "string";

/** How many times a call is made in all while the engine restarts under it. */
export const RESTART_ATTEMPTS = 3;

/**
 * Makes `run` again while the engine answers `engine_restarted`: the engine was
 * restarted under the call, which is safe to repeat with the same arguments (a
 * write repeats its `clientOpId`). A call that traps every time stops after
 * {@link RESTART_ATTEMPTS}, with that error.
 */
export async function callAgain<T>(run: () => Promise<T>, attempts = RESTART_ATTEMPTS): Promise<T> {
  for (let attempt = 1; ; attempt++) {
    try {
      return await run();
    } catch (error) {
      if (attempt >= attempts || !isEngineError(error) || error.code !== "engine_restarted") throw error;
    }
  }
}

/** The key epoch of each space the engine of this tab has registered. */
export class RegisteredKeys {
  readonly #epochs = new Map<string, number>();

  epochOf(spaceId: string): number | undefined {
    return this.#epochs.get(spaceId);
  }

  registered(spaceId: string, epoch: number): void {
    this.#epochs.set(spaceId, epoch);
  }

  forgotten(spaceId: string): void {
    this.#epochs.delete(spaceId);
  }

  spaceIds(): string[] {
    return [...this.#epochs.keys()];
  }

  /** A new engine knows no key. */
  clear(): void {
    this.#epochs.clear();
  }
}

/**
 * Gives the owner's engine the catalog of this tab: the new or rotated keys, the
 * spaces that are gone, the remembered spaces and the edits of spaces the server
 * no longer lists. Another tab touches no key: a call with key material would take
 * the engine from its owner, so a key waits until this tab owns it. False if this
 * tab did not (or no longer) own the engine.
 */
export async function applyCatalog(client: EngineCaller, keys: RegisteredKeys, catalog: EngineCatalog): Promise<boolean> {
  const current = new Set(catalog.spaces.map((space) => space.spaceId));
  for (const space of catalog.spaces) {
    if (keys.epochOf(space.spaceId) === space.keyEpoch) continue;
    // Asked again before every call: the tab may have let go of the engine meanwhile.
    if (!client.isLeader) return false;
    await callAgain(() =>
      client.call("registerSpaceKey", [space.spaceId, space.keyEpoch, space.key, space.syncStartSeq]),
    );
    keys.registered(space.spaceId, space.keyEpoch);
  }
  for (const spaceId of keys.spaceIds()) {
    if (current.has(spaceId)) continue;
    if (!client.isLeader) return false;
    await callAgain(() => client.call("unregisterSpaceKey", [spaceId]));
    keys.forgotten(spaceId);
  }
  if (!client.isLeader) return false;
  await callAgain(() => client.call("rememberSpaces", [catalog.spaces]));
  await callAgain(() => client.call("holdEditsOfMissingSpaces", [catalog.listedIds]));
  return true;
}

export interface BootstrapOptions {
  open: OpenOptions;
  /** This tab's catalog, if it has fetched one in this unlock lifetime. */
  catalog: EngineCatalog | null;
  keys: RegisteredKeys;
  /** The cache could not be read and was set aside; the engine starts an empty one. */
  onSetAside(): void;
}

/**
 * Opens the engine in the tab that has just become its owner and registers the
 * keys of this tab's catalog. A cache the key does not open is set aside (its
 * files stay as they are) and a new one is opened: the server's log fills it.
 */
export async function bootstrapEngine(engine: LocalEngine, options: BootstrapOptions): Promise<void> {
  options.keys.clear();
  try {
    await engine.call("open", [options.open]);
  } catch (error) {
    if (!isEngineError(error) || error.code !== "cache_unreadable") throw error;
    await engine.call("setAsideUnreadable", [{ scope: options.open.scope, masterKey: options.open.masterKey }]);
    options.onSetAside();
    await engine.call("open", [options.open]);
  }
  if (!options.catalog) return;
  for (const space of options.catalog.spaces) {
    await engine.call("registerSpaceKey", [space.spaceId, space.keyEpoch, space.key, space.syncStartSeq]);
    options.keys.registered(space.spaceId, space.keyEpoch);
  }
  await engine.call("rememberSpaces", [options.catalog.spaces]);
}

const text = (fields: ItemBranch["fields"], name: string): string => {
  const value = fields?.[name];
  return value?.type === "text" ? value.value : "";
};

/** A branch of an item as the editors show it. */
export function viewItem(branch: ItemBranch): MaterializedPimItem {
  const fields = branch.fields ?? {};
  const completed = fields.completed;
  return {
    spaceId: branch.spaceId,
    resourceId: branch.itemId,
    projectionId: branch.projectionId,
    kind: branch.kind,
    title: text(fields, "title"),
    completed: completed?.type === "boolean" ? completed.value : false,
    fields,
    headOperationId: branch.headOperationId,
    conflict: branch.conflict,
  };
}

/** A deleted branch as the trash shows it. */
export interface TrashEntry {
  spaceId: string;
  itemId: string;
  projectionId: string;
  kind: ItemKind;
  title: string;
  /** What `restoreItem` takes. */
  tombstoneOperationId: string;
  /** False if this device has no version before the deletion. */
  restorable: boolean;
}

export function trashEntry(deleted: DeletedItem): TrashEntry {
  return {
    spaceId: deleted.spaceId,
    itemId: deleted.itemId,
    projectionId: deleted.projectionId,
    kind: deleted.kind,
    title: text(deleted.fields, "title"),
    tombstoneOperationId: deleted.tombstoneOperationId,
    restorable: deleted.restorable,
  };
}

/** The entries of `spaceIds` replaced by `fresh`; the other spaces' entries stay. */
export function replaceSpaces<T extends { spaceId: string }>(current: T[], spaceIds: string[], fresh: T[]): T[] {
  const changed = new Set(spaceIds);
  return [...current.filter((entry) => !changed.has(entry.spaceId)), ...fresh];
}

/** An engine error, or any other failure, as the page says it. Task 9 adds the per-space phrases. */
export function engineErrorText(error: unknown, locale: "en" | "ru"): string {
  if (isEngineError(error)) {
    if (error.code === "protocol_mismatch") return RELOAD_TEXT[locale];
    return locale === "ru"
      ? `Kamori не удалось выполнить это действие (${error.code}).`
      : `Kamori could not finish this (${error.code}).`;
  }
  return error instanceof Error ? error.message : String(error);
}
