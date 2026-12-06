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
});
