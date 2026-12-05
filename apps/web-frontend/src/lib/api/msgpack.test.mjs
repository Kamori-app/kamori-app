import { afterEach, expect, test } from "bun:test";
import { encode } from "@msgpack/msgpack";

import {
  deleteMsgpack,
  getMsgpack,
  HttpStatusError,
  isKamoriError,
  postMsgpack,
  REQUEST_TIMEOUT_MS,
} from "./msgpack.ts";

const originalFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = originalFetch;
});

const msgpack = (body, status = 200) =>
  new Response(encode(body), { status, headers: { "content-type": "application/msgpack" } });

/** Timers that run only when the test says so. */
function manualTimers() {
  const pending = new Map();
  let next = 1;
  return {
    setTimeout: (callback, ms) => {
      const handle = next++;
      pending.set(handle, { callback, ms });
      return handle;
    },
    clearTimeout: (handle) => {
      pending.delete(handle);
    },
    pending,
    fire() {
      for (const [handle, { callback }] of pending) {
        pending.delete(handle);
        callback();
      }
    },
  };
}

/** A server that never answers; the request ends only when it is aborted. */
function hangingFetch() {
  const signals = [];
  globalThis.fetch = (_url, init) =>
    new Promise((_resolve, reject) => {
      signals.push(init.signal);
      init.signal.addEventListener("abort", () => reject(init.signal.reason));
    });
  return signals;
}

test("a_catalog_request_is_aborted_after_20_seconds", async () => {
  expect(REQUEST_TIMEOUT_MS).toBe(20_000);
  const requests = [
    (timers) => getMsgpack("https://cloud.example", "/spaces", "token", { timers }),
    (timers) => postMsgpack("https://cloud.example", "/spaces", {}, "token", { timers }),
    (timers) => deleteMsgpack("https://cloud.example", "/spaces/1", "token", { timers }),
  ];
  for (const request of requests) {
    const signals = hangingFetch();
    const timers = manualTimers();
    let settled = false;
    const answer = request(timers).finally(() => {
      settled = true;
    });
    await Promise.resolve();
    expect([...timers.pending.values()].map((timer) => timer.ms)).toEqual([20_000]);
    expect(signals).toHaveLength(1);
    expect(signals[0].aborted).toBe(false);
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(settled).toBe(false);

    timers.fire();
    const error = await answer.then(() => null, (failure) => failure);
    expect(signals[0].aborted).toBe(true);
    expect(error?.name).toBe("RequestTimeoutError");
    // A timeout is no refusal: it carries no status that could end the session.
    expect(error?.status).toBeUndefined();
  }
});

test("a_request_that_is_answered_clears_its_timer", async () => {
  globalThis.fetch = async () => msgpack({ ok: true });
  const timers = manualTimers();
  expect(await getMsgpack("https://cloud.example", "/spaces", "token", { timers })).toEqual({ ok: true });
  expect(timers.pending.size).toBe(0);
});

test("the_timer_covers_the_body_too", async () => {
  // Headers arrive, the body never does.
  globalThis.fetch = (_url, init) =>
    Promise.resolve(
      new Response(
        new ReadableStream({
          start(controller) {
            init.signal.addEventListener("abort", () => controller.error(init.signal.reason));
          },
        }),
        { status: 200, headers: { "content-type": "application/msgpack" } },
      ),
    );
  const timers = manualTimers();
  const answer = getMsgpack("https://cloud.example", "/spaces", "token", { timers });
  await new Promise((resolve) => setTimeout(resolve, 5));
  expect(timers.pending.size).toBe(1);
  timers.fire();
  await expect(answer).rejects.toMatchObject({ name: "RequestTimeoutError" });
});

test("errors_keep_their_code", async () => {
  globalThis.fetch = async () =>
    msgpack({ code: "space_read_only", message: "This space is read-only.", request_id: "req-1" }, 403);
  const error = await getMsgpack("https://cloud.example", "/spaces", "token").catch((failure) => failure);
  expect(error).toBeInstanceOf(HttpStatusError);
  expect(error.status).toBe(403);
  expect(error.code).toBe("space_read_only");
  expect(error.message).toBe("This space is read-only.");
  expect(error.request_id).toBe("req-1");
  expect(isKamoriError(error)).toBe(true);
});

test("an_error_without_the_kamori_body_has_no_code", async () => {
  const bodies = [
    // A proxy's page.
    new Response("<html>Unauthorized</html>", { status: 401, headers: { "content-type": "text/html" } }),
    // A body that only resembles Kamori's.
    msgpack({ code: "unauthenticated", message: "m" }, 401),
    // Kamori sends MessagePack, never JSON.
    new Response(JSON.stringify({ code: "unauthenticated", message: "m", request_id: "r" }), {
      status: 401,
      headers: { "content-type": "application/json" },
    }),
  ];
  for (const body of bodies) {
    globalThis.fetch = async () => body;
    const error = await getMsgpack("https://cloud.example", "/spaces", "token").catch((failure) => failure);
    expect(error).toBeInstanceOf(HttpStatusError);
    expect(error.status).toBe(401);
    expect(error.code).toBeUndefined();
    expect(error.request_id).toBeUndefined();
    expect(isKamoriError(error)).toBe(false);
  }
});
