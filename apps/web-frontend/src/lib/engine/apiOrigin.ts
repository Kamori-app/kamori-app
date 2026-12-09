// The API the engine may reach. The page gives the engine its `cloudBaseUrl`, which
// the page keeps in `localStorage`: the worker opens only for the API origin of its
// own build, so a page whose stored address was changed cannot point the engine,
// with its tokens and keys, at another server.

import { normalizeCloudBaseUrl } from "../endpoint";

/** The API of this build (`VITE_KAMORI_API_BASE_URL`), as the page's state starts with it. */
export const configuredCloudBaseUrl: string =
  (import.meta.env?.VITE_KAMORI_API_BASE_URL as string | undefined)?.trim() || "http://127.0.0.1:3000";

const LOOPBACK = new Set(["127.0.0.1", "localhost", "[::1]"]);

const originOf = (url: string): URL | null => {
  try {
    const parsed = new URL(url);
    return parsed.protocol === "https:" || parsed.protocol === "http:" ? parsed : null;
  } catch {
    return null;
  }
};

/**
 * Whether the engine may reach `cloudBaseUrl`: only the build's API origin. A build
 * for an API on this machine's loopback (development and the test stands, whose
 * servers and proxies take free ports) may also reach any loopback origin; a build
 * for a real API never does.
 */
export function engineMayReach(cloudBaseUrl: string, buildBaseUrl: string = configuredCloudBaseUrl): boolean {
  const asked = originOf(cloudBaseUrl);
  const build = originOf(buildBaseUrl);
  if (!asked || !build) return false;
  if (asked.origin === build.origin) return true;
  return LOOPBACK.has(build.hostname) && asked.protocol === "http:" && LOOPBACK.has(asked.hostname);
}

/**
 * The API address the page keeps (`localStorage`), if the engine may reach it, and
 * otherwise the build's: a stored address that the engine would refuse never leaves
 * the page with an engine that does not open, even after a reload. The address it
 * replaces is kept ({@link previousCloudBaseUrls}): edits left unsent under it
 * belong to another scope, and the page names that address at the next sign-in.
 */
export function storedCloudBaseUrl(
  stored: unknown,
  buildBaseUrl: string = configuredCloudBaseUrl,
  storage: AddressStorage | null = browserStorage(),
): string {
  const build = normalizeCloudBaseUrl(buildBaseUrl);
  if (typeof stored !== "string" || !stored) return build;
  let url: string;
  try {
    url = normalizeCloudBaseUrl(stored);
  } catch {
    return build;
  }
  if (engineMayReach(url, build)) return url;
  rememberPreviousCloudBaseUrl(url, storage);
  return build;
}

// --- API addresses this browser used before -----------------------------------------

/**
 * The `localStorage` key of the API addresses the page used before the current one:
 * a list of normalized addresses, newest first, nothing else.
 */
export const PREVIOUS_API_KEY = "kamori-web:previous-api";
/** How many earlier addresses are kept. */
export const PREVIOUS_API_LIMIT = 5;

/** The part of `localStorage` the earlier addresses use. */
export interface AddressStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

// Read only when called: the engine worker, which imports this module, has no `localStorage`.
const browserStorage = (): AddressStorage | null => {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    // Storage is blocked for this page.
    return null;
  }
};

const normalizedOrNull = (value: unknown): string | null => {
  if (typeof value !== "string") return null;
  try {
    return normalizeCloudBaseUrl(value);
  } catch {
    return null;
  }
};

/** The API addresses the page used before, newest first; what is not one is left out. */
export function previousCloudBaseUrls(storage: AddressStorage | null = browserStorage()): string[] {
  if (!storage) return [];
  let value: unknown;
  try {
    value = JSON.parse(storage.getItem(PREVIOUS_API_KEY) ?? "[]");
  } catch {
    return [];
  }
  if (!Array.isArray(value)) return [];
  const addresses = value.map(normalizedOrNull).filter((address): address is string => address !== null);
  return [...new Set(addresses)].slice(0, PREVIOUS_API_LIMIT);
}

/**
 * Keeps `address` as one the page used before: it was replaced by the build's
 * address, or changed in the settings. Newest first, once each, at most
 * {@link PREVIOUS_API_LIMIT}.
 */
export function rememberPreviousCloudBaseUrl(address: string, storage: AddressStorage | null = browserStorage()): void {
  const normalized = normalizedOrNull(address);
  if (!normalized || !storage) return;
  try {
    const kept = [normalized, ...previousCloudBaseUrls(storage).filter((previous) => previous !== normalized)];
    storage.setItem(PREVIOUS_API_KEY, JSON.stringify(kept.slice(0, PREVIOUS_API_LIMIT)));
  } catch {
    // Storage is full or blocked: the address is not named later.
  }
}
