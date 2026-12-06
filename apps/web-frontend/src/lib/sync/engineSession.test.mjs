import { describe, expect, test } from "bun:test";

import { currentEngine, nextEngineLifetime, setCurrentEngine, signOutEngine } from "./engineSession.ts";

describe("the engine client of this page", () => {
  test("each unlock lifetime gets a new number", () => {
    const first = nextEngineLifetime();
    expect(Number.isSafeInteger(first)).toBe(true);
    expect(nextEngineLifetime()).toBe(first + 1);
  });

  test("signing out signs the engine out once and forgets it", async () => {
    const signedOut = [];
    const client = { signOut: async () => signedOut.push("signOut") };
    setCurrentEngine(client);
    await signOutEngine();
    await signOutEngine();
    expect(signedOut).toEqual(["signOut"]);
    expect(currentEngine()).toBe(null);
  });

  test("a page without an engine signs out all the same", async () => {
    setCurrentEngine(null);
    await signOutEngine();
    expect(currentEngine()).toBe(null);
  });

  test("a_page_without_an_engine_tells_the_accounts_tabs_to_sign_out", async () => {
    setCurrentEngine(null);
    const posted = [];
    const open = (name) => ({
      postMessage: (message) => posted.push([name, message]),
      addEventListener() {},
      close() {},
    });
    await signOutEngine("c".repeat(64), open);
    expect(posted).toEqual([[
      `kamori-web-engine:${"c".repeat(64)}`,
      { kind: "signOut", scope: "c".repeat(64), lifetime: 0, protocolVersion: 1, from: "sign-out" },
    ]]);
  });

  test("a_page_with_an_engine_signs_out_through_it", async () => {
    const signedOut = [];
    const posted = [];
    setCurrentEngine({ signOut: async () => signedOut.push("signOut") });
    await signOutEngine("c".repeat(64), () => ({ postMessage: (message) => posted.push(message), addEventListener() {}, close() {} }));
    expect(signedOut).toEqual(["signOut"]);
    expect(posted).toEqual([]);
  });
});
