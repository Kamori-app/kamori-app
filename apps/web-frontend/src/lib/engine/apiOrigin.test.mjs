import { describe, expect, test } from "bun:test";

import { engineMayReach } from "./apiOrigin.ts";

describe("the API the engine may reach", () => {
  test("a_production_build_reaches_its_own_api_origin_only", () => {
    const build = "https://api.kamori.app";
    expect(engineMayReach("https://api.kamori.app", build)).toBe(true);
    expect(engineMayReach("https://api.kamori.app/", build)).toBe(true);
    for (const other of [
      "https://evil.example",
      "http://api.kamori.app",
      "https://api.kamori.app:8443",
      "https://api.kamori.app.evil.example",
      "http://127.0.0.1:18080",
      "http://localhost:3000",
      "not a url",
      "",
      "javascript:alert(1)",
    ]) expect(engineMayReach(other, build)).toBe(false);
  });

  test("a_build_for_a_loopback_api_also_reaches_the_test_stands_on_loopback", () => {
    const build = "http://127.0.0.1:18080";
    for (const stand of ["http://127.0.0.1:18080", "http://127.0.0.1:40123", "http://localhost:51234"]) {
      expect(engineMayReach(stand, build)).toBe(true);
    }
    for (const other of ["https://api.kamori.app", "http://192.168.1.2:18080", "http://127.0.0.1.evil.example", "file:///etc"]) {
      expect(engineMayReach(other, build)).toBe(false);
    }
  });
});
