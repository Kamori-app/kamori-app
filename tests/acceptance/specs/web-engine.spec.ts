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

// The part of the Kamori server the engine uses, for one test at a time.
type StoredOperation = { space_seq: number; received_at_unix_ms: number; envelope: Record<string, unknown> };
let cloud: { devices: { device_id: string; signing_public_key: Uint8Array }[]; operations: StoredOperation[] };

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

async function serveCloud(request: IncomingMessage, response: ServerResponse, url: URL): Promise<boolean> {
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

test.beforeEach(() => { served = []; replaced = {}; cloud = { devices: [], operations: [] }; });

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
    accessToken: "stand-access",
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
