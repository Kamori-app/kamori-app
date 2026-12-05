import { expect, test } from "@playwright/test";
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { decode, encode } from "@msgpack/msgpack";

// The web engine stand: the real engine WASM module in the web app's real
// engine worker, served from `localhost` (a secure context, so OPFS works).
// No CSP here: the first run under the real CSP is the acceptance smoke.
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

function bundle(kind: "page" | "worker") {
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

test.beforeAll(async () => {
  const files: Record<string, StandFile> = {
    "/": { type: "text/html", body: readFileSync(new URL("../fixtures/webEngine.html", import.meta.url)) },
    "/stand.js": { type: "text/javascript", body: bundle("page") },
    "/engine-worker.js": { type: "text/javascript", body: bundle("worker") },
    "/kamori_engine_bg.wasm": {
      type: "application/wasm", body: readFileSync(new URL(`${wasm}/kamori-engine/kamori_engine_bg.wasm`, repository)),
    },
    "/crypto_core_lib_bg.wasm": {
      type: "application/wasm", body: readFileSync(new URL(`${wasm}/crypto-core-lib/crypto_core_lib_bg.wasm`, repository)),
    },
  };
  server = createServer((request, response) => {
    try {
      const { pathname } = new URL(request.url!, origin);
      served.push(pathname);
      const file = replaced[pathname] ?? files[pathname];
      if (!file || request.method !== "GET") { fail(response, 404, "not_found", `The stand has no ${request.method} ${pathname}`); return; }
      response.writeHead(200, { "content-type": file.type, "cache-control": "no-store" });
      response.end(file.body);
    } catch (error) {
      fail(response, 500, "internal_error", String(error));
    }
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  origin = `http://localhost:${(server.address() as AddressInfo).port}`;
});

test.beforeEach(() => { served = []; replaced = {}; });

test.afterAll(async () => {
  if (!server) return;
  server.closeAllConnections();
  await new Promise<void>((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
});

test("the engine worker loads the engine module", async ({ page }) => {
  await page.goto(origin);
  expect(await page.evaluate(() => isSecureContext)).toBe(true);
  const reply = await page.evaluate(() => (globalThis as any).stand.request({ type: "version" }));
  expect(reply).toEqual({ type: "version", version: coreVersion });
  expect(served).toContain("/kamori_engine_bg.wasm");
  expect(served).not.toContain("/crypto_core_lib_bg.wasm");
});

test("an engine module that fails to load is a worker error", async ({ page }) => {
  replaced["/kamori_engine_bg.wasm"] = { type: "application/wasm", body: "not wasm" };
  await page.goto(origin);
  await expect(page.evaluate(() => (globalThis as any).stand.request({ type: "version" })))
    .rejects.toThrow(/The engine worker failed/);
});

test("stand errors carry the Kamori error body", async ({ request }) => {
  const response = await request.get(`${origin}/missing`);
  expect(response.status()).toBe(404);
  expect(response.headers()["content-type"]).toBe("application/msgpack");
  const body = decode(await response.body()) as Record<string, unknown>;
  expect(body).toEqual({ code: "not_found", message: "The stand has no GET /missing", request_id: expect.any(String) });
});
