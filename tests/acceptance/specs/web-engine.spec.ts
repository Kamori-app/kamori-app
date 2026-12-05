import { expect, test as base, type Page } from "@playwright/test";
import { spawnSync } from "node:child_process";
import { generateKeyPairSync, hkdfSync, randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { decode, encode } from "@msgpack/msgpack";

// The web engine stand: the real engine WASM module in the web app's real
// engine worker, served from `localhost` (a secure context, so OPFS works).
// No CSP here: the first run under the real CSP is the acceptance smoke.
//
// Every test has a profile of its own on disk. WebKit gives an ephemeral
// context no private file system (as Safari does in a private window), so the
// storage tests run where a user's data lives: in a persistent profile.
const test = base.extend({
  context: async ({ playwright, browserName }, use) => {
    const profile = mkdtempSync(join(tmpdir(), "kamori-web-engine-profile-"));
    const context = await playwright[browserName].launchPersistentContext(profile);
    try {
      await use(context);
    } finally {
      await context.close();
      rmSync(profile, { recursive: true, force: true });
    }
  },
  page: async ({ context }, use) => {
    await use(context.pages()[0] ?? (await context.newPage()));
  },
});

const repository = new URL("../../../", import.meta.url);
const wasm = "apps/web-frontend/src/lib/wasm";
const coreVersion = /^version\s*=\s*"([^"]+)"/m.exec(
  readFileSync(new URL("packages/crypto-core-lib/Cargo.toml", repository), "utf8"),
)![1];

let server: ReturnType<typeof createServer>;
let origin: string;
let served: string[];
type StandFile = { type: string; body: string | Buffer };
// A test may replace a file for itself; `beforeEach` clears the replacements.
let replaced: Record<string, StandFile>;
let engineWorker: string;

// The part of the Kamori server the engine uses, for one test at a time. It takes
// only the bearer `accepted`; `answer` may take a request over before it.
type StoredOperation = { space_seq: number; received_at_unix_ms: number; envelope: Record<string, unknown> };
let cloud: {
  devices: { device_id: string; signing_public_key: Uint8Array }[];
  operations: StoredOperation[];
  accepted: string;
  answer?: (request: IncomingMessage, response: ServerResponse, url: URL) => boolean;
};
// Every request the stand got, with what it carried.
type Seen = { method: string; path: string; bearer: string | null; cookie: string | null };
let requests: Seen[];

function bundle(kind: "page" | "worker" | "helper") {
  const compiled = spawnSync("bun", [new URL("../fixtures/webEngine.bundle.mjs", import.meta.url).pathname, kind], {
    encoding: "utf8", maxBuffer: 16 * 1024 * 1024,
  });
  if (compiled.status !== 0) throw new Error(compiled.stderr || compiled.stdout);
  return compiled.stdout;
}

// Stand errors use Kamori's error body, so the engine reads them as it reads the server's.
function fail(response: ServerResponse, status: number, code: string, message: string) {
  response.writeHead(status, { "content-type": "application/msgpack" });
  response.end(encode({ code, message, request_id: randomUUID() }));
}

function answer(response: ServerResponse, body: unknown) {
  response.writeHead(200, { "content-type": "application/msgpack" });
  response.end(encode(body));
}

async function body(request: IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const chunk of request) chunks.push(chunk as Buffer);
  return Buffer.concat(chunks);
}

const cloudPath = (path: string) => path === "/operations" || /^\/spaces\/[^/]+\/devices$/.test(path);

async function serveCloud(request: IncomingMessage, response: ServerResponse, url: URL): Promise<boolean> {
  if (!cloudPath(url.pathname)) return false;
  if (cloud.answer?.(request, response, url)) return true;
  if (request.headers.authorization !== `Bearer ${cloud.accepted}`) {
    fail(response, 401, "unauthenticated", "The access token is not valid");
    return true;
  }
  if (request.method === "GET" && /^\/spaces\/[^/]+\/devices$/.test(url.pathname)) {
    answer(response, { devices: cloud.devices });
    return true;
  }
  if (url.pathname !== "/operations") return false;
  if (request.method === "GET") {
    const space = url.searchParams.get("space_id");
    const since = Number(url.searchParams.get("since") ?? 0);
    const operations = cloud.operations.filter(stored => stored.envelope.space_id === space && stored.space_seq > since);
    answer(response, { operations, next_cursor: operations.at(-1)?.space_seq ?? since });
    return true;
  }
  if (request.method === "POST") {
    const { envelope } = decode(await body(request)) as { envelope: Record<string, unknown> };
    const known = cloud.operations.find(stored => stored.envelope.client_op_id === envelope.client_op_id);
    const stored = known ?? { space_seq: cloud.operations.length + 1, received_at_unix_ms: Date.now(), envelope };
    if (!known) cloud.operations.push(stored);
    answer(response, { accepted: true, duplicate: Boolean(known), space_seq: stored.space_seq });
    return true;
  }
  return false;
}

test.beforeAll(async () => {
  engineWorker = bundle("worker");
  const files: Record<string, StandFile> = {
    "/": { type: "text/html", body: readFileSync(new URL("../fixtures/webEngine.html", import.meta.url)) },
    "/stand.js": { type: "text/javascript", body: bundle("page") },
    "/engine-worker.js": { type: "text/javascript", body: engineWorker },
    "/opfs-helper.js": { type: "text/javascript", body: bundle("helper") },
    "/kamori_engine_bg.wasm": {
      type: "application/wasm", body: readFileSync(new URL(`${wasm}/kamori-engine/kamori_engine_bg.wasm`, repository)),
    },
    "/crypto_core_lib_bg.wasm": {
      type: "application/wasm", body: readFileSync(new URL(`${wasm}/crypto-core-lib/crypto_core_lib_bg.wasm`, repository)),
    },
  };
  server = createServer(async (request, response) => {
    try {
      const url = new URL(request.url!, origin);
      served.push(url.pathname);
      const bearer = request.headers.authorization?.replace(/^Bearer /, "") ?? null;
      requests.push({ method: request.method!, path: url.pathname, bearer, cookie: request.headers.cookie ?? null });
      if (await serveCloud(request, response, url)) return;
      const file = replaced[url.pathname] ?? files[url.pathname];
      if (!file || request.method !== "GET") { fail(response, 404, "not_found", `The stand has no ${request.method} ${url.pathname}`); return; }
      response.writeHead(200, { "content-type": file.type, "cache-control": "no-store" });
      response.end(file.body);
    } catch (error) {
      fail(response, 500, "internal_error", String(error));
    }
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  origin = `http://localhost:${(server.address() as AddressInfo).port}`;
});

test.beforeEach(() => {
  served = [];
  requests = [];
  replaced = {};
  cloud = { devices: [], operations: [], accepted: "stand-access" };
});

test.afterAll(async () => {
  if (!server) return;
  server.closeAllConnections();
  await new Promise<void>((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
});

// --- Talking to the stand page --------------------------------------------------

type EngineError = { code: string; message: string; details?: Record<string, unknown> };
type Outcome = { ok: true; value: unknown } | { ok: false; error: EngineError };
type Then = "terminate" | "reload";

const bytes = (data: Uint8Array) => ({ $bytes: Array.from(data) });

function outcome(page: Page, method: string, args: unknown[] = [], then?: Then): Promise<Outcome> {
  return page.evaluate(
    ([method, args, then]) => (globalThis as any).stand.call(method, args, then),
    [method, args, then] as const,
  );
}

async function call<T = unknown>(page: Page, method: string, ...args: unknown[]): Promise<T> {
  const result = await outcome(page, method, args);
  if (!result.ok) throw new Error(`${method} failed: ${JSON.stringify(result.error)}`);
  return result.value as T;
}

async function refusal(page: Page, method: string, ...args: unknown[]): Promise<EngineError> {
  const result = await outcome(page, method, args);
  if (result.ok) throw new Error(`${method} answered ${JSON.stringify(result.value)}, not an error`);
  return result.error;
}

function files<T = unknown>(page: Page, op: string, ...args: unknown[]): Promise<T> {
  return page.evaluate(([op, args]) => (globalThis as any).stand.files(op, ...args), [op, args] as const) as Promise<T>;
}

/** Reloads the page; the engine worker of the old page ends with it. */
async function reload(page: Page) {
  await page.reload();
  await page.waitForFunction(() => (globalThis as any).stand);
}

// --- Accounts, spaces and items ---------------------------------------------------

type Device = { deviceId: string; signingPrivateKey: Uint8Array; signingPublicKey: Uint8Array };

function device(): Device {
  const { privateKey } = generateKeyPairSync("ed25519");
  const jwk = privateKey.export({ format: "jwk" });
  return {
    deviceId: randomUUID(),
    signingPrivateKey: Buffer.from(jwk.d!, "base64url"),
    signingPublicKey: Buffer.from(jwk.x!, "base64url"),
  };
}

type Account = { scope: string; masterKey: Uint8Array; device: Device };

function account(): Account {
  return { scope: randomBytes(32).toString("hex"), masterKey: randomBytes(32), device: device() };
}

function openOptions(account: Account, masterKey = account.masterKey) {
  return {
    scope: account.scope,
    masterKey: bytes(masterKey),
    cloudBaseUrl: origin,
    deviceIdentity: { deviceId: account.device.deviceId, signingPrivateKey: bytes(account.device.signingPrivateKey) },
    account: "alice@example.test",
  };
}

const open = (page: Page, account: Account, masterKey?: Uint8Array) => call(page, "open", openOptions(account, masterKey));
const setAside = (page: Page, account: Account, masterKey = account.masterKey) =>
  call<{ generation: string }>(page, "setAsideUnreadable", { scope: account.scope, masterKey: bytes(masterKey) });

type Space = { spaceId: string; key: Uint8Array };
const space = (): Space => ({ spaceId: randomUUID(), key: randomBytes(32) });
const register = (page: Page, space: Space) => call(page, "registerSpaceKey", space.spaceId, 1, bytes(space.key), "0");

const task = (title: string) => ({ kind: "task", fields: { title: { type: "text", value: title } } });
type Saved = { operationId: string; itemId: string; projectionId: string };
const save = (page: Page, space: Space, title: string, clientOpId = randomUUID()) =>
  call<Saved>(page, "upsertItem", space.spaceId, task(title), clientOpId);

type Item = { spaceId: string; itemId: string; payload: string | null };
async function titles(page: Page, space?: Space): Promise<string[]> {
  const items = await call<Item[]>(page, "listItems", ...(space ? [space.spaceId] : []));
  return items
    .map(item => /^SUMMARY:(.*)$/m.exec(item.payload ?? "")?.[1]?.trim() ?? "")
    .sort();
}

type Status = { spaceId: string; stopped: string | null; pending: number; blocked: number };
const statuses = (page: Page) => call<Status[]>(page, "spaceStatuses");

const generation = (account: Account, generation: number) => `kamori-web/${account.scope}/${generation}`;
const snapshot = (page: Page, path: string) => files<Record<string, string>>(page, "snapshot", path);

/** An account with one saved item in generation 0, and the engine closed. */
async function accountWithAnItem(page: Page, title = "Water the plants") {
  const owner = account();
  const home = space();
  await page.goto(origin);
  await open(page, owner);
  await register(page, home);
  await save(page, home, title);
  await call(page, "close");
  return { owner, home };
}

// --- The engine module ------------------------------------------------------------

test("the engine worker loads the engine module", async ({ page }) => {
  await page.goto(origin);
  expect(await page.evaluate(() => isSecureContext)).toBe(true);
  expect(await call(page, "version")).toBe(coreVersion);
  expect(served).toContain("/kamori_engine_bg.wasm");
  expect(served).not.toContain("/crypto_core_lib_bg.wasm");
});

test("an engine module that fails to load is a worker error", async ({ page }) => {
  replaced["/kamori_engine_bg.wasm"] = { type: "application/wasm", body: "not wasm" };
  await page.goto(origin);
  await expect(outcome(page, "version")).rejects.toThrow(/The engine worker failed/);
});

test("an unknown method is answered with protocol_mismatch", async ({ page }) => {
  await page.goto(origin);
  for (const method of ["noSuchMethod", "toString", "__proto__"]) {
    expect((await refusal(page, method)).code).toBe("protocol_mismatch");
  }
  expect(await call(page, "version")).toBe(coreVersion);
});

test("stand errors carry the Kamori error body", async ({ request }) => {
  const response = await request.get(`${origin}/missing`);
  expect(response.status()).toBe(404);
  expect(response.headers()["content-type"]).toBe("application/msgpack");
  const body = decode(await response.body()) as Record<string, unknown>;
  expect(body).toEqual({ code: "not_found", message: "The stand has no GET /missing", request_id: expect.any(String) });
});

// --- The encrypted cache in OPFS ---------------------------------------------------

test("engine_cache_survives_a_reload", async ({ page }) => {
  const owner = account();
  const home = space();
  await page.goto(origin);
  await open(page, owner);
  await register(page, home);
  const saved = await save(page, home, "Water the plants");
  expect(await titles(page, home)).toEqual(["Water the plants"]);

  // No close: the page goes away with its worker, as a closed tab does.
  await reload(page);
  await open(page, owner);
  await register(page, home);
  expect(await titles(page, home)).toEqual(["Water the plants"]);
  expect(await titles(page)).toEqual(["Water the plants"]);
  const [item] = await call<Item[]>(page, "listItems", home.spaceId);
  expect(item).toMatchObject({ spaceId: home.spaceId, itemId: saved.itemId });
  expect(await files(page, "read", `kamori-web/${owner.scope}/generation`)).toBeNull();
});

test("wrong_key_is_cache_unreadable", async ({ page }) => {
  const { owner, home } = await accountWithAnItem(page);
  const before = await snapshot(page, generation(owner, 0));

  const error = await refusal(page, "open", openOptions(owner, randomBytes(32)));
  expect(error.code).toBe("cache_unreadable");
  expect(await snapshot(page, generation(owner, 0))).toEqual(before);

  // The cache stays as it was: the right key still opens it, here with the
  // identity named as the web app stores it.
  const options = openOptions(owner);
  await call(page, "open", {
    ...options,
    deviceIdentity: {
      device_id: owner.device.deviceId,
      signing_private_key: options.deviceIdentity.signingPrivateKey,
    },
  });
  await register(page, home);
  expect(await titles(page, home)).toEqual(["Water the plants"]);
});

test("the_file_holds_no_plaintext", async ({ page }) => {
  const canary = `kamori-plaintext-canary-${randomUUID()}`;
  const { owner } = await accountWithAnItem(page, canary);
  for (const text of [canary, "SQLite format 3", "BEGIN:VCALENDAR"]) {
    const { found, files: read } = await files<{ found: boolean; files: number }>(
      page, "contains", generation(owner, 0), text,
    );
    expect(read).toBeGreaterThan(0);
    expect(found, `the cache files hold "${text}"`).toBe(false);
  }
});

test("salt_is_not_zero", async ({ page }) => {
  const { owner } = await accountWithAnItem(page);
  const salt = await files<number[]>(page, "slotData", generation(owner, 0), "cache.sqlite3", 0, 16);
  expect(salt.some(byte => byte !== 0)).toBe(true);
  const expected = Buffer.from(hkdfSync("sha256", owner.masterKey, Buffer.alloc(0), "kamori-web-cache-salt-v1", 16));
  expect(Buffer.from(salt).toString("hex")).toBe(expected.toString("hex"));
});

test("unreadable_cache_with_a_hot_journal_is_set_aside", async ({ page }) => {
  const { owner, home } = await accountWithAnItem(page);
  // A cache the key opens is not set aside.
  expect(await setAside(page, owner)).toEqual({ generation: "0" });

  await files(page, "addHotJournal", generation(owner, 0), "cache.sqlite3");
  const slots = await files<{ name: string }[]>(page, "slots", generation(owner, 0));
  expect(slots.map(slot => slot.name.replace(/^\//, ""))).toContain("cache.sqlite3-journal");
  const before = await snapshot(page, generation(owner, 0));

  const otherKey = randomBytes(32);
  expect((await refusal(page, "open", openOptions(owner, otherKey))).code).toBe("cache_unreadable");
  expect(await snapshot(page, generation(owner, 0))).toEqual(before);

  expect(await setAside(page, owner, otherKey)).toEqual({ generation: "1" });
  expect(await files(page, "read", `kamori-web/${owner.scope}/generation`)).toBe("00000000000000000001");
  // The old generation is byte for byte as it was, its journal included.
  expect(await snapshot(page, generation(owner, 0))).toEqual(before);

  await open(page, owner, otherKey);
  await register(page, home);
  expect(await titles(page, home)).toEqual([]);
  await save(page, home, "Start again");
  expect(await titles(page, home)).toEqual(["Start again"]);
  await call(page, "close");
  expect(await snapshot(page, generation(owner, 0))).toEqual(before);
});

test("a_damaged_slot_header_is_set_aside", async ({ page }) => {
  const { owner, home } = await accountWithAnItem(page);
  await files(page, "damageSlotHeader", generation(owner, 0), "cache.sqlite3");
  const before = await snapshot(page, generation(owner, 0));

  // The pool cannot be read, whatever the key: the cache is unreadable, not the browser.
  expect((await refusal(page, "open", openOptions(owner))).code).toBe("cache_unreadable");
  expect(await snapshot(page, generation(owner, 0))).toEqual(before);

  expect(await setAside(page, owner)).toEqual({ generation: "1" });
  expect(await snapshot(page, generation(owner, 0))).toEqual(before);
  await open(page, owner);
  await register(page, home);
  expect(await titles(page, home)).toEqual([]);
  await save(page, home, "Start again");
  await call(page, "close");
  expect(await snapshot(page, generation(owner, 0))).toEqual(before);
});

test("set_aside_twice_keeps_both", async ({ page }) => {
  const { owner, home } = await accountWithAnItem(page);
  const first = await snapshot(page, generation(owner, 0));

  const second = randomBytes(32);
  expect((await refusal(page, "open", openOptions(owner, second))).code).toBe("cache_unreadable");
  expect(await setAside(page, owner, second)).toEqual({ generation: "1" });
  await open(page, owner, second);
  await register(page, home);
  await save(page, home, "Second generation");
  await call(page, "close");
  const secondFiles = await snapshot(page, generation(owner, 1));

  const third = randomBytes(32);
  expect((await refusal(page, "open", openOptions(owner, third))).code).toBe("cache_unreadable");
  expect(await setAside(page, owner, third)).toEqual({ generation: "2" });
  await open(page, owner, third);
  await register(page, home);
  expect(await titles(page, home)).toEqual([]);
  await call(page, "close");

  expect(await snapshot(page, generation(owner, 0))).toEqual(first);
  expect(await snapshot(page, generation(owner, 1))).toEqual(secondFiles);
  expect(Object.keys(first).length).toBeGreaterThan(0);
  expect(Object.keys(secondFiles).length).toBeGreaterThan(0);
});

test("a_reload_between_the_steps_of_set_aside_loses_nothing", async ({ page }) => {
  const { owner, home } = await accountWithAnItem(page);
  const first = await snapshot(page, generation(owner, 0));
  const generationFile = `kamori-web/${owner.scope}/generation`;
  const second = randomBytes(32);

  // Ended after the old pool was let go, before the generation was written: on
  // disk nothing has changed, and the next set-aside does it all.
  expect((await refusal(page, "open", openOptions(owner, second))).code).toBe("cache_unreadable");
  await reload(page);
  expect(await snapshot(page, generation(owner, 0))).toEqual(first);
  expect(await files(page, "exists", generation(owner, 1))).toBe(false);

  // Ended after the generation was written, before its directory was made.
  await files(page, "write", generationFile, "00000000000000000001");
  await reload(page);
  await open(page, owner, second);
  await register(page, home);
  expect(await titles(page, home)).toEqual([]);
  await save(page, home, "Second generation");
  await call(page, "close");
  expect(await snapshot(page, generation(owner, 0))).toEqual(first);

  // A write of the generation that was cut off: the newest generation is used.
  await files(page, "write", generationFile, "");
  await reload(page);
  await open(page, owner, second);
  await register(page, home);
  expect(await titles(page, home)).toEqual(["Second generation"]);
  await call(page, "close");
  const secondFiles = await snapshot(page, generation(owner, 1));

  // A real reload at once, wherever the set-aside has got to.
  const third = randomBytes(32);
  expect((await refusal(page, "open", openOptions(owner, third))).code).toBe("cache_unreadable");
  const loaded = page.waitForEvent("load");
  await page.evaluate(options => {
    void (globalThis as any).stand.call("setAsideUnreadable", [options]);
    location.reload();
  }, { scope: owner.scope, masterKey: bytes(third) }).catch(() => {});
  await loaded;
  await page.waitForFunction(() => (globalThis as any).stand);
  const reopened = await outcome(page, "open", [openOptions(owner, third)]);
  if (!reopened.ok) {
    expect(reopened.error.code).toBe("cache_unreadable");
    expect(await setAside(page, owner, third)).toEqual({ generation: "2" });
    await open(page, owner, third);
  }
  await register(page, home);
  expect(await titles(page, home)).toEqual([]);
  await call(page, "close");
  expect(await snapshot(page, generation(owner, 0))).toEqual(first);
  expect(await snapshot(page, generation(owner, 1))).toEqual(secondFiles);
});

test("a_repeated_save_of_a_new_item_is_one_item", async ({ page }) => {
  const owner = account();
  const home = space();
  await page.goto(origin);
  await open(page, owner);
  await register(page, home);
  const clientOpId = randomUUID();
  // No `itemId`: the engine names the item from the operation id.
  const first = await call<Saved>(page, "upsertItem", home.spaceId, task("Only once"), clientOpId);
  const again = await call<Saved>(page, "upsertItem", home.spaceId, task("Only once"), clientOpId);
  expect(again).toEqual(first);
  expect(first.operationId).toBe(clientOpId);
  expect(await titles(page, home)).toEqual(["Only once"]);
  expect((await statuses(page)).map(status => status.pending)).toEqual([1]);
});

test("interrupted_save_loses_nothing", async ({ page }) => {
  const owner = account();
  const home = space();
  await page.goto(origin);
  await open(page, owner);
  await register(page, home);

  // The worker ends in the same task in which its answer arrives.
  const answered = await outcome(page, "upsertItem", [home.spaceId, task("Saved before the end"), randomUUID()], "terminate");
  expect(answered.ok).toBe(true);
  await page.evaluate(() => (globalThis as any).stand.restart());
  await open(page, owner);
  await register(page, home);
  expect(await titles(page, home)).toEqual(["Saved before the end"]);
  expect((await statuses(page)).map(status => status.pending)).toEqual([1]);

  // The page goes away in the same task in which the answer arrives.
  const loaded = page.waitForEvent("load");
  await outcome(page, "upsertItem", [home.spaceId, task("Saved before the reload"), randomUUID()], "reload").catch(() => null);
  await loaded;
  await page.waitForFunction(() => (globalThis as any).stand);
  await open(page, owner);
  await register(page, home);
  expect(await titles(page, home)).toEqual(["Saved before the end", "Saved before the reload"]);
  expect((await statuses(page)).map(status => status.pending)).toEqual([2]);
});

test("no_opfs_is_storage_unavailable", async ({ page }) => {
  // A browser without a private file system.
  replaced["/engine-worker.js"] = {
    type: "text/javascript", body: `delete StorageManager.prototype.getDirectory;\n${engineWorker}`,
  };
  await page.goto(origin);
  const owner = account();
  expect((await refusal(page, "open", openOptions(owner))).code).toBe("storage_unavailable");
  expect((await refusal(page, "setAsideUnreadable", { scope: owner.scope, masterKey: bytes(owner.masterKey) })).code)
    .toBe("storage_unavailable");
});

test("a private WebKit window is storage_unavailable", async ({ browser, browserName }) => {
  test.skip(browserName !== "webkit", "Chromium and Firefox keep OPFS in a private context");
  const context = await browser.newContext();
  try {
    const page = await context.newPage();
    await page.goto(origin);
    expect((await refusal(page, "open", openOptions(account()))).code).toBe("storage_unavailable");
  } finally {
    await context.close();
  }
});

test("a_quarantined_operation_does_not_stop_the_engine", async ({ page }) => {
  const owner = account();
  const other = device();
  const home = space();
  cloud.devices = [owner.device, other].map(listed => ({
    device_id: listed.deviceId, signing_public_key: listed.signingPublicKey,
  }));
  await page.goto(origin);
  // Signed by a device of the space, sealed under a key that is not the space's:
  // the engine can verify it but not read it, so it is quarantined.
  const sealed = await page.evaluate(fields => (globalThis as any).stand.seal(fields), {
    spaceId: home.spaceId, streamId: randomUUID(), clientOpId: randomUUID(), authorDeviceId: other.deviceId,
    keyEpoch: 1, plaintext: bytes(Buffer.from("not for this key")), spaceKey: bytes(randomBytes(32)),
    signingPrivateKey: bytes(other.signingPrivateKey),
  }) as Record<string, unknown>;
  const envelope = Object.fromEntries(Object.entries(sealed).map(([key, value]) =>
    [key, value && typeof value === "object" && "$bytes" in value ? Uint8Array.from((value as { $bytes: number[] }).$bytes) : value]));
  cloud.operations.push({ space_seq: 1, received_at_unix_ms: Date.now(), envelope });

  await open(page, owner);
  await register(page, home);
  const received = await call<{ applied: string; stopped: unknown; sendAgain: boolean }>(page, "syncSpace", home.spaceId);
  expect(received.stopped).toBeNull();
  expect(received.applied).toBe("0");
  expect((await statuses(page))[0]).toMatchObject({ stopped: null, blocked: 0 });

  // The engine goes on: an edit is saved, sent and received back.
  await save(page, home, "After the quarantine");
  const sent = await call<{ applied: string; stopped: unknown }>(page, "syncSpace", home.spaceId);
  expect(sent.stopped).toBeNull();
  expect(cloud.operations).toHaveLength(2);
  expect((await statuses(page))[0]).toMatchObject({ stopped: null, pending: 0 });
  expect(await titles(page, home)).toEqual(["After the quarantine"]);
});

// --- Requests, tokens and the session ------------------------------------------------

type Report = { applied: string; stopped: { reason: string; message: string } | null; sendAgain: boolean };
const sync = (page: Page, space: Space) => call<Report>(page, "syncSpace", space.spaceId);

type Session = { token: string | null; refreshed: number; asked: (string | null)[] };
const session = (page: Page) => page.evaluate(() => (globalThis as any).stand.session()) as Promise<Session>;
const pageTokens = (page: Page, token: string | null, refreshes: unknown[] = []) =>
  page.evaluate(([token, refreshes]) => (globalThis as any).stand.tokens(token, refreshes), [token, refreshes] as const);

/** The engine's requests to the cloud, in order. */
const engineRequests = () => requests.filter(seen => cloudPath(seen.path));

/** An open engine of a new account with one registered space. */
async function engineWithASpace(page: Page) {
  const owner = account();
  const home = space();
  await page.goto(origin);
  await open(page, owner);
  await register(page, home);
  return { owner, home };
}

/** A port on which nothing listens. */
async function closedPort(): Promise<number> {
  const probe = createServer();
  await new Promise<void>(resolve => probe.listen(0, "127.0.0.1", resolve));
  const { port } = probe.address() as AddressInfo;
  await new Promise<void>(resolve => probe.close(() => resolve()));
  return port;
}

test("a_hanging_engine_request_times_out_after_20_seconds", async ({ page }) => {
  test.setTimeout(60_000);
  const { home } = await engineWithASpace(page);
  // The server takes the request and never answers it.
  cloud.answer = () => true;
  const started = Date.now();
  const report = await sync(page, home);
  const waited = Date.now() - started;
  expect(report.stopped?.reason).toBe("unavailable");
  expect(waited).toBeGreaterThanOrEqual(19_500);
  expect(waited).toBeLessThan(30_000);
  expect(engineRequests()).toHaveLength(1);
});

test("html_404_is_unavailable", async ({ page }) => {
  const { home } = await engineWithASpace(page);
  cloud.answer = (_request, response) => {
    response.writeHead(404, { "content-type": "text/html" });
    response.end("<html><body>Not Found</body></html>");
    return true;
  };
  expect((await sync(page, home)).stopped?.reason).toBe("unavailable");
});

test("offline_is_reported_only_when_the_browser_is_offline", async ({ page, context, browserName }) => {
  const owner = account();
  const home = space();
  await page.goto(origin);
  // Nothing answers, but the browser has a network: the server is unavailable.
  await call(page, "open", { ...openOptions(owner), cloudBaseUrl: `http://localhost:${await closedPort()}` });
  await register(page, home);
  expect((await sync(page, home)).stopped?.reason).toBe("unavailable");
  await call(page, "close");

  if (browserName === "firefox") {
    // Playwright's Firefox takes the page offline but leaves `navigator.onLine` of its
    // workers true (Chromium and WebKit change both), so the worker gets the page's flag.
    replaced["/engine-worker.js"] = {
      type: "text/javascript",
      body: `Object.defineProperty(WorkerNavigator.prototype, "onLine", { get: () => false });\n${engineWorker}`,
    };
    await page.evaluate(() => (globalThis as any).stand.restart());
  }
  await open(page, owner);
  await register(page, home);
  await context.setOffline(true);
  try {
    expect((await sync(page, home)).stopped?.reason).toBe("offline");
  } finally {
    await context.setOffline(false);
  }
  expect((await sync(page, home)).stopped).toBeNull();
});

test("401_asks_the_page_for_a_token_once", async ({ page }) => {
  const owner = account();
  const [first, second] = [space(), space()];
  await page.goto(origin);
  // The page's token has expired; its refresh gives the one the server takes.
  cloud.accepted = "fresh";
  await pageTokens(page, "stale", [{ access_token: "fresh" }]);
  await open(page, owner);
  await register(page, first);
  await register(page, second);

  const reports = await Promise.all([sync(page, first), sync(page, second)]);
  expect(reports.map(report => report.stopped)).toEqual([null, null]);
  // The first request takes the page's token; the 401 to it asks once more.
  expect(await session(page)).toEqual({ token: "fresh", refreshed: 1, asked: [null, "stale"] });
  const [refused, ...rest] = engineRequests();
  expect(refused.bearer).toBe("stale");
  expect(rest.length).toBeGreaterThan(1);
  expect(rest.map(seen => seen.bearer)).toEqual(rest.map(() => "fresh"));
});

test("only_the_page_ends_the_engine_session", async ({ page }) => {
  const owner = account();
  const home = space();
  await page.goto(origin);
  cloud.accepted = "fresh";
  // The refresh is lost: the session stays, and the next refresh gives a token.
  await pageTokens(page, "stale");
  await open(page, owner);
  await register(page, home);
  expect((await sync(page, home)).stopped?.reason).toBe("unavailable");
  await pageTokens(page, "stale", [{ access_token: "fresh" }]);
  expect((await sync(page, home)).stopped).toBeNull();

  // Kamori refuses the refresh with its own 401: the session has ended.
  cloud.accepted = "newer";
  const ended = { status: 401, code: "unauthenticated", message: "Session expired.", request_id: "stand" };
  await pageTokens(page, "fresh", [{ error: ended }]);
  expect((await sync(page, home)).stopped?.reason).toBe("session_ended");
});

test("a_refused_new_token_is_access_refused_not_session_ended", async ({ page }) => {
  const owner = account();
  const first = space();
  await page.goto(origin);
  // The page's refresh works, but the server refuses the token it gives as well.
  cloud.accepted = "newer";
  await pageTokens(page, "stale", [{ access_token: "fresh" }]);
  await open(page, owner);
  await register(page, first);
  expect((await sync(page, first)).stopped?.reason).toBe("access_refused");
  expect(await session(page)).toEqual({ token: "fresh", refreshed: 1, asked: [null, "stale"] });
  expect((await statuses(page)).find(status => status.spaceId === first.spaceId)?.stopped).toBe("access_refused");

  // The session goes on: the next token is taken, and the stop is gone.
  await pageTokens(page, "fresh", [{ access_token: "newer" }]);
  expect((await sync(page, first)).stopped).toBeNull();
  expect((await statuses(page)).find(status => status.spaceId === first.spaceId)?.stopped).toBeNull();
});

test("engine_requests_carry_no_cookies", async ({ page, context }) => {
  await context.addCookies([{ name: "kamori_refresh", value: "page-session", url: origin }]);
  const owner = account();
  const home = space();
  await page.goto(origin);
  // The page's own request to the same origin carries the cookie.
  await page.evaluate(url => fetch(url).then(() => undefined), `${origin}/spaces/${home.spaceId}/devices`);
  expect(requests.map(seen => seen.cookie)).toContain("kamori_refresh=page-session");

  requests = [];
  // The engine checks its own edit when the log gives it back.
  cloud.devices = [{ device_id: owner.device.deviceId, signing_public_key: owner.device.signingPublicKey }];
  await open(page, owner);
  await register(page, home);
  await save(page, home, "Sent without cookies");
  expect((await sync(page, home)).stopped).toBeNull();
  expect(cloud.operations).toHaveLength(1);
  const sent = engineRequests();
  expect(sent.map(seen => seen.method)).toEqual(expect.arrayContaining(["GET", "POST"]));
  expect(sent.filter(seen => seen.cookie !== null)).toEqual([]);
});

// --- The rest of the engine API --------------------------------------------------------

const text = (value: string) => ({ type: "text", value });
const utc = (value: string) => ({ type: "record", value: { kind: "utc", utc: value } });

type Branch = {
  spaceId: string; itemId: string; projectionId: string; headOperationId: string; kind: string;
  fields: Record<string, unknown> | null; payload: string | null; conflict: boolean;
};
type Deleted = {
  spaceId: string; itemId: string; projectionId: string; kind: string; tombstoneOperationId: string;
  restorable: boolean; fields: Record<string, unknown> | null; deletedAtMs: string | null;
};

/** The engine's own device and `others` are the devices of every space. */
function devicesOfTheSpace(owner: Account, ...others: Device[]) {
  cloud.devices = [owner.device, ...others].map(listed => ({
    device_id: listed.deviceId, signing_public_key: listed.signingPublicKey,
  }));
}

/** Refuses every edit sent, as the server does for a space the account may only read. */
function refuseEdits(code = "space_read_only") {
  cloud.answer = (request, response, url) => {
    if (request.method !== "POST" || url.pathname !== "/operations") return false;
    fail(response, 403, code, "The space is read-only");
    return true;
  };
}

/** An operation of `author`, sealed under the space's key, in the stand's log. */
async function remoteOperation(page: Page, home: Space, author: Device, operation: Record<string, unknown>) {
  const clientOpId = randomUUID();
  const sealed = await page.evaluate(fields => (globalThis as any).stand.seal(fields), {
    spaceId: home.spaceId, streamId: operation.resource_id as string, clientOpId, authorDeviceId: author.deviceId,
    keyEpoch: 1, plaintext: bytes(encode(operation)), spaceKey: bytes(home.key),
    signingPrivateKey: bytes(author.signingPrivateKey),
  }) as Record<string, unknown>;
  const envelope = Object.fromEntries(Object.entries(sealed).map(([key, value]) =>
    [key, value && typeof value === "object" && "$bytes" in value ? Uint8Array.from((value as { $bytes: number[] }).$bytes) : value]));
  cloud.operations.push({ space_seq: cloud.operations.length + 1, received_at_unix_ms: Date.now(), envelope });
  return clientOpId;
}

test("save_then_list_round_trips_fields", async ({ page }) => {
  const { owner, home } = await engineWithASpace(page);
  const saved = {
    task: await call<Saved>(page, "upsertItem", home.spaceId, {
      kind: "task",
      fields: {
        title: text("Water the plants"),
        notes: text("The ferns, too"),
        due_at: utc("20270105T170000Z"),
        priority: { type: "integer", value: 3 },
        categories: { type: "text_list", value: ["home", "garden"] },
      },
    }, randomUUID()),
    event: await call<Saved>(page, "upsertItem", home.spaceId, {
      kind: "calendar_event",
      fields: {
        title: text("Dentist"),
        starts_at: {
          type: "record",
          value: { kind: "zoned_datetime", local: "20270104T090000", timezone: "Europe/Berlin", utc: "20270104T080000Z" },
        },
        ends_at: {
          type: "record",
          value: { kind: "zoned_datetime", local: "20270104T093000", timezone: "Europe/Berlin", utc: "20270104T083000Z" },
        },
        location: text("Main street 1"),
        recurrence_rule: text("FREQ=WEEKLY;COUNT=3"),
      },
    }, randomUUID()),
    contact: await call<Saved>(page, "upsertItem", home.spaceId, {
      kind: "contact",
      fields: { title: text("Ada Lovelace"), organization: text("Analytical Engines") },
    }, randomUUID()),
  };

  const items = await call<Branch[]>(page, "listItems", home.spaceId);

  expect(items).toHaveLength(3);
  const item = (saved: Saved) => items.find(listed => listed.itemId === saved.itemId)!;
  expect(item(saved.task)).toEqual({
    spaceId: home.spaceId,
    itemId: saved.task.itemId,
    projectionId: saved.task.projectionId,
    headOperationId: saved.task.operationId,
    kind: "task",
    fields: expect.objectContaining({
      title: text("Water the plants"),
      notes: text("The ferns, too"),
      due_at: utc("20270105T170000Z"),
      priority: { type: "integer", value: 3 },
      categories: { type: "text_list", value: ["home", "garden"] },
      completed: { type: "boolean", value: false },
    }),
    payload: expect.stringContaining("BEGIN:VTODO"),
    conflict: false,
  });
  expect(item(saved.event).kind).toBe("calendar_event");
  expect(item(saved.event).fields).toMatchObject({
    title: text("Dentist"),
    starts_at: { type: "record", value: { kind: "zoned_datetime", local: "20270104T090000", timezone: "Europe/Berlin" } },
    location: text("Main street 1"),
    recurrence_rule: text("FREQ=WEEKLY;COUNT=3"),
  });
  expect(item(saved.contact).kind).toBe("contact");
  expect(item(saved.contact).fields).toMatchObject({
    title: text("Ada Lovelace"), organization: text("Analytical Engines"),
  });
  expect(await call(page, "itemCounts")).toEqual([{ spaceId: home.spaceId, items: 3, deleted: 0 }]);

  // Signing out deletes nothing: the next sign-in finds the items as they were.
  expect(await call(page, "signOut")).toBeNull();
  expect((await refusal(page, "listItems", home.spaceId)).code).toBe("internal");
  await open(page, owner);
  await register(page, home);
  expect(await call(page, "listItems", home.spaceId)).toEqual(items);
});

test("the_trash_lists_and_restores_through_the_worker", async ({ page }) => {
  const { home } = await engineWithASpace(page);
  const created = await save(page, home, "Milk");
  const deletion = randomUUID();
  const deleted = await call<Saved>(page, "deleteItem", home.spaceId, {
    itemId: created.itemId, kind: "task", projectionId: created.projectionId,
    expectedHeadOperationId: created.operationId,
  }, deletion);
  expect(deleted).toEqual({ operationId: deletion, itemId: created.itemId, projectionId: created.projectionId });
  expect(await titles(page, home)).toEqual([]);

  const trash = await call<Deleted[]>(page, "listDeletedItems");
  expect(trash).toEqual([{
    spaceId: home.spaceId,
    itemId: created.itemId,
    projectionId: created.projectionId,
    kind: "task",
    tombstoneOperationId: deletion,
    restorable: true,
    fields: expect.objectContaining({ title: text("Milk") }),
    deletedAtMs: expect.stringMatching(/^\d+$/),
  }]);
  expect(await call(page, "itemCounts")).toEqual([{ spaceId: home.spaceId, items: 0, deleted: 1 }]);

  const restore = randomUUID();
  const restored = await call<Saved>(page, "restoreItem", home.spaceId, deletion, restore);
  expect(restored).toEqual({ operationId: restore, itemId: created.itemId, projectionId: created.projectionId });
  // A repeat answers alike and writes nothing.
  expect(await call(page, "restoreItem", home.spaceId, deletion, restore)).toEqual(restored);
  expect(await titles(page, home)).toEqual(["Milk"]);
  expect(await call(page, "listDeletedItems", home.spaceId)).toEqual([]);
  expect((await statuses(page))[0].pending).toBe(3);
});

test("statuses_and_held_edits_have_the_documented_shape", async ({ page }) => {
  const { owner, home } = await engineWithASpace(page);
  devicesOfTheSpace(owner);
  await call(page, "rememberSpaces", [{
    spaceId: home.spaceId, name: "Home", keyEpoch: 1, key: bytes(home.key), syncStartSeq: "0", readOnly: false,
  }]);
  const root = await save(page, home, "Milk");
  const child = await call<Saved>(page, "upsertItem", home.spaceId, {
    itemId: root.itemId, kind: "task", projectionId: root.projectionId,
    expectedHeadOperationId: root.operationId, fields: { title: text("Oat milk") },
  }, randomUUID());
  refuseEdits();

  const reports = await call<Record<string, Report>>(page, "syncSpaces");

  expect(reports).toEqual({ [home.spaceId]: { applied: "0", stopped: null, sendAgain: false } });
  expect(await statuses(page)).toEqual([{
    spaceId: home.spaceId, available: true, syncedAtMs: expect.stringMatching(/^\d+$/), stopped: null,
    pending: 0, blocked: 2, waitingForKeys: 0,
  }]);
  const held = [{
    spaceId: home.spaceId, operationId: root.operationId, title: "Milk", deletesItem: false,
    state: "blocked", reasonCode: "space_read_only", dependents: 1,
  }];
  expect(await call(page, "heldEdits")).toEqual(held);
  expect(await call(page, "spaceCursor", home.spaceId)).toBe("0");

  // Released, sent again, and refused again.
  expect(await call(page, "releaseBlockedEdits", home.spaceId)).toBeNull();
  expect((await statuses(page))[0]).toMatchObject({ pending: 2, blocked: 0 });
  expect(await call(page, "sendPending")).toEqual({ [home.spaceId]: { applied: "0", stopped: null, sendAgain: false } });
  expect(await call(page, "heldEdits")).toEqual(held);

  // The user was shown no edit made from it, but there is one.
  const shownNone = await refusal(page, "discardBlockedEdit", home.spaceId, root.operationId, 0, randomUUID());
  expect(shownNone).toMatchObject({ code: "edit_changed", details: { shown: 0, found: 1 } });
  const discard = randomUUID();
  expect(await call(page, "discardBlockedEdit", home.spaceId, root.operationId, 1, discard)).toBe(2);
  // A repeat answers the first count.
  expect(await call(page, "discardBlockedEdit", home.spaceId, root.operationId, 1, discard)).toBe(2);
  expect(await call(page, "heldEdits")).toEqual([]);
  expect(await titles(page, home)).toEqual([]);
  expect(child.operationId).not.toBe(root.operationId);

  // A space the server does not list any more: its unsent edits are held, not lost.
  cloud.answer = undefined;
  await save(page, home, "Bread");
  expect(await call(page, "holdEditsOfMissingSpaces", [])).toBeNull();
  expect(await call(page, "heldEdits")).toEqual([expect.objectContaining({
    spaceId: home.spaceId, title: "Bread", state: "blocked", reasonCode: "forbidden",
  })]);
  expect(await call(page, "unregisterSpaceKey", home.spaceId)).toBeNull();
  expect((await statuses(page))[0]).toMatchObject({ spaceId: home.spaceId, available: false, blocked: 1 });
  // A key that is not registered, as after a reload, has nothing to forget.
  expect(await call(page, "unregisterSpaceKey", home.spaceId)).toBeNull();
  expect(await call(page, "unregisterSpaceKey", randomUUID())).toBeNull();
  // A malformed id is still refused.
  expect((await refusal(page, "unregisterSpaceKey", "not-a-space")).code).toBe("internal");
});

test("rotation_snapshots_are_what_the_server_takes", async ({ page }) => {
  const { owner, home } = await engineWithASpace(page);
  devicesOfTheSpace(owner);
  const saved = await save(page, home, "Milk");
  expect((await sync(page, home)).stopped).toBeNull();
  const base = await call<string>(page, "spaceCursor", home.spaceId);
  expect(base).toBe("1");

  const snapshots = await call<Record<string, unknown>[]>(
    page, "buildRotationSnapshots", home.spaceId, 2, bytes(randomBytes(32)), base,
  );

  expect(snapshots).toEqual([{
    space_id: home.spaceId,
    stream_id: saved.itemId,
    client_op_id: expect.stringMatching(/^[0-9a-f-]{36}$/),
    author_device_id: owner.device.deviceId,
    key_epoch: 2,
    envelope_kind: "snapshot",
    cipher_suite: "xchacha20_poly1305",
    nonce: expect.any(Object),
    ciphertext: expect.any(Object),
    signature: expect.any(Object),
  }]);
  expect(await call(page, "quarantinedStreamIds", home.spaceId, base)).toEqual([]);
});

test("a_branch_can_be_deleted_alone", async ({ page }) => {
  const { owner, home } = await engineWithASpace(page);
  const other = device();
  devicesOfTheSpace(owner, other);
  const first = await save(page, home, "Milk");
  expect((await sync(page, home)).stopped).toBeNull();
  // This device and another one each change the first version.
  await call<Saved>(page, "upsertItem", home.spaceId, {
    itemId: first.itemId, kind: "task", projectionId: first.projectionId,
    expectedHeadOperationId: first.operationId, fields: { title: text("Oat milk") },
  }, randomUUID());
  await remoteOperation(page, home, other, {
    operation: "upsert", schema_version: 2, resource_kind: "task", resource_id: first.itemId,
    dependencies: [first.operationId],
    fields: { title: text("Almond milk"), dtstamp: text("20270101T000000Z") },
    raw_projection: new Uint8Array(),
  });
  expect((await sync(page, home)).stopped).toBeNull();
  const branches = await call<Branch[]>(page, "listItems", home.spaceId);
  expect(branches).toHaveLength(2);
  expect(branches.every(branch => branch.conflict && branch.itemId === first.itemId)).toBe(true);
  const title = (branch: Branch) => (branch.fields?.title as { value: string }).value;
  const [gone, kept] = branches;

  await call(page, "deleteItem", home.spaceId, {
    itemId: gone.itemId, kind: "task", projectionId: gone.projectionId, expectedHeadOperationId: gone.headOperationId,
  }, randomUUID());

  const left = await call<Branch[]>(page, "listItems", home.spaceId);
  expect(left.map(branch => [branch.projectionId, title(branch)])).toEqual([[kept.projectionId, title(kept)]]);
  // The deleted branch is in the trash, not beside the other one.
  expect(left[0].conflict).toBe(false);
  const trash = await call<Deleted[]>(page, "listDeletedItems", home.spaceId);
  expect(trash.map(item => [item.projectionId, item.restorable, (item.fields?.title as { value: string }).value]))
    .toEqual([[gone.projectionId, true, title(gone)]]);
  expect(await call(page, "itemCounts")).toEqual([{ spaceId: home.spaceId, items: 1, deleted: 1 }]);
});

test("a_number_javascript_cannot_hold_leaves_the_item_listed", async ({ page }) => {
  const { owner, home } = await engineWithASpace(page);
  const other = device();
  devicesOfTheSpace(owner, other);
  await save(page, home, "Milk");
  // Another client wrote a priority beyond 2^53, which no JavaScript number holds.
  const item = randomUUID();
  const projection = [
    "BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//Other//EN", "BEGIN:VTODO", `UID:${item}`,
    "DTSTAMP:20270101T000000Z", "SUMMARY:Bread", "PRIORITY:9007199254740993", "END:VTODO", "END:VCALENDAR", "",
  ].join("\r\n");
  await remoteOperation(page, home, other, {
    operation: "upsert", schema_version: 2, resource_kind: "task", resource_id: item, dependencies: [],
    fields: {}, raw_projection: new TextEncoder().encode(projection),
  });
  expect((await sync(page, home)).stopped).toBeNull();

  const items = await call<Branch[]>(page, "listItems", home.spaceId);

  expect(items.map(listed => (listed.fields?.title as { value: string }).value).sort()).toEqual(["Bread", "Milk"]);
  const bread = items.find(listed => listed.itemId === item)!;
  expect(bread.fields).not.toHaveProperty("priority");
  expect(bread.payload).toContain("PRIORITY:9007199254740993");
});

// --- The worker of the owner tab ------------------------------------------------------

const post = (page: Page, message: unknown) =>
  page.evaluate(message => (globalThis as any).stand.post(message), message);
const notices = (page: Page) => page.evaluate(() => (globalThis as any).stand.notices() as { type: string }[]);
/** The stand's hook: the engine's next encryption panics, and the panic is a WebAssembly trap. */
const breakRandomness = (page: Page) => post(page, { type: "stand:breakRandomness" });

test("a_trapped_worker_answers_engine_restarted_and_says_so", async ({ page }) => {
  const owner = account();
  const home = space();
  await page.goto(origin);
  await open(page, owner);
  await register(page, home);
  await save(page, home, "Milk");

  await breakRandomness(page);
  // The panic happens while the engine's future runs, outside the call's own promise.
  const trapped = await refusal(page, "upsertItem", home.spaceId, task("Bread"), randomUUID());
  expect(trapped.code).toBe("engine_restarted");
  expect(await notices(page)).toEqual([{ type: "trapped" }]);
  // The trapped instance serves nothing more: the page ends the worker instead.
  expect((await refusal(page, "listItems", home.spaceId)).code).toBe("engine_restarted");
});

test("the_worker_holds_the_account_lock_while_it_lives", async ({ page, context }) => {
  const lock = `kamori-web-engine:${randomBytes(32).toString("hex")}`;
  const second = await context.newPage();
  await page.goto(origin);
  await second.goto(origin);

  await post(page, { type: "lead", lock });
  await expect.poll(() => notices(page)).toEqual([{ type: "leading" }]);
  await post(second, { type: "lead", lock });
  await second.waitForTimeout(500);
  expect(await notices(second)).toEqual([]);
  // A worker that waits for the lock, or holds it without a call, loads no engine module.
  expect(served).not.toContain("/kamori_engine_bg.wasm");

  // The worker ends, as with a closed tab: the lock goes to the waiting one.
  await page.evaluate(() => (globalThis as any).stand.restart());
  await expect.poll(() => notices(second)).toEqual([{ type: "leading" }]);
});
