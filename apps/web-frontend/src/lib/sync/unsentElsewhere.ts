// Edits this browser keeps for an API address the page no longer uses (W27). The
// account's scope hashes the API address with the username, so after the address
// changes (a build for another API, or the settings) the engine opens another
// scope, and the old scope's unsent edits stay where they are. The owner tab marks
// a scope while its engine has unsent or stuck edits; at sign-in and unlock the
// page names the earlier addresses whose scope of this username is marked. Nothing
// here moves, sends, hides or deletes those edits.
import { accountScope } from "../accountScope";
import { normalizeCloudBaseUrl } from "../endpoint";

/** One key per account: its scope (a hash) follows the prefix. */
export const UNSENT_KEY_PREFIX = "kamori-web-engine:unsent:";

export const unsentKey = (scope: string): string => `${UNSENT_KEY_PREFIX}${scope}`;

/** The part of `localStorage` the marks live in. */
export interface UnsentStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

const SCOPE_PATTERN = /^[0-9a-f]{64}$/;

const browserStorage = (): UnsentStorage | null => {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    // Storage is blocked for this page.
    return null;
  }
};

/**
 * Marks `scope` while its engine has `count` unsent or stuck edits, and clears the
 * mark at none. The mark holds the API address they wait for, nothing of the edits.
 * Only the tab that owns the account's engine calls it, at each change of the statuses.
 */
export function recordUnsent(
  scope: string,
  origin: string,
  count: number,
  storage: UnsentStorage | null = browserStorage(),
): void {
  if (!storage || !SCOPE_PATTERN.test(scope)) return;
  try {
    if (count > 0) {
      const mark = JSON.stringify({ origin });
      if (storage.getItem(unsentKey(scope)) !== mark) storage.setItem(unsentKey(scope), mark);
    } else {
      storage.removeItem(unsentKey(scope));
    }
  } catch {
    // Storage is full or blocked: the address is not named later.
  }
}

/** Clears the mark of `scope`: its engine files are deleted, with every edit in them. */
export function clearUnsent(scope: string, storage: UnsentStorage | null = browserStorage()): void {
  try {
    storage?.removeItem(unsentKey(scope));
  } catch {
    // Storage is blocked: nothing was marked either.
  }
}

const normalized = (address: string): string | null => {
  try {
    return normalizeCloudBaseUrl(address);
  } catch {
    return null;
  }
};

export interface UnsentElsewhereOptions {
  storage?: UnsentStorage | null;
  /** The account's scope on an address; {@link accountScope} by default. */
  scopeOf?: (cloudBaseUrl: string, username: string) => Promise<string>;
}

/**
 * The addresses of `previous` (other than the current one) under which `username`
 * has edits left unsent in this browser: those whose scope of that username is marked.
 */
export async function unsentElsewhere(
  username: string,
  currentBaseUrl: string,
  previous: string[],
  { storage = browserStorage(), scopeOf = accountScope }: UnsentElsewhereOptions = {},
): Promise<string[]> {
  if (!storage || !username.trim()) return [];
  const current = normalized(currentBaseUrl);
  const named: string[] = [];
  for (const address of previous.map(normalized)) {
    if (!address || address === current || named.includes(address)) continue;
    let marked: boolean;
    try {
      marked = storage.getItem(unsentKey(await scopeOf(address, username))) !== null;
    } catch {
      continue;
    }
    if (marked) named.push(address);
  }
  return named;
}
