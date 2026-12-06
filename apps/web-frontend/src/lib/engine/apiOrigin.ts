// The API the engine may reach. The page gives the engine its `cloudBaseUrl`, which
// the page keeps in `localStorage`: the worker opens only for the API origin of its
// own build, so a page whose stored address was changed cannot point the engine,
// with its tokens and keys, at another server.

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
