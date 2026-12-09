import { afterEach, describe, expect, test } from "bun:test";

import { accountScope } from "../accountScope.ts";
import { PREVIOUS_API_KEY, previousCloudBaseUrls, rememberPreviousCloudBaseUrl, storedCloudBaseUrl } from "../engine/apiOrigin.ts";
import { removeEngineFiles } from "../engine/files.ts";
import { recordUnsent, unsentElsewhere, unsentKey } from "./unsentElsewhere.ts";

class Storage {
  values = new Map();
  getItem(key) {
    return this.values.has(key) ? this.values.get(key) : null;
  }
  setItem(key, value) {
    this.values.set(key, String(value));
  }
  removeItem(key) {
    this.values.delete(key);
  }
}

const OLD_API = "https://old-api.kamori.example";
const BUILD_API = "https://api.kamori.app";
const USERNAME = "Alice";

describe("edits left unsent under another API address", () => {
  test("a_scope_with_unsent_edits_is_marked_and_cleared", () => {
    const storage = new Storage();
    const scope = "a".repeat(64);
    recordUnsent(scope, BUILD_API, 2, storage);
    // The mark holds the API address its edits wait for, nothing of the edits or the account.
    expect([...storage.values.entries()]).toEqual([[unsentKey(scope), JSON.stringify({ origin: BUILD_API })]]);
    // The count changes, the mark stays as it was.
    recordUnsent(scope, BUILD_API, 5, storage);
    expect([...storage.values.entries()]).toEqual([[unsentKey(scope), JSON.stringify({ origin: BUILD_API })]]);
    // Everything sent: the mark goes.
    recordUnsent(scope, BUILD_API, 0, storage);
    expect(storage.values.size).toBe(0);
    // What is not a scope is never written; blocked storage neither throws nor keeps anything.
    recordUnsent("not a scope", BUILD_API, 1, storage);
    expect(storage.values.size).toBe(0);
    const blocked = { getItem() { throw new Error("blocked"); }, setItem() { throw new Error("blocked"); }, removeItem() { throw new Error("blocked"); } };
    expect(() => recordUnsent(scope, BUILD_API, 1, blocked)).not.toThrow();
    expect(() => recordUnsent(scope, BUILD_API, 1, null)).not.toThrow();
  });

  test("a_previous_api_with_unsent_edits_is_named", async () => {
    const storage = new Storage();
    recordUnsent(await accountScope(OLD_API, USERNAME), OLD_API, 1, storage);
    expect(await unsentElsewhere(USERNAME, BUILD_API, [OLD_API, "https://other.kamori.example"], { storage })).toEqual([OLD_API]);
    // The username is compared as the scope takes it: without case and spaces around it.
    expect(await unsentElsewhere(" alice ", BUILD_API, [`${OLD_API}/`], { storage })).toEqual([OLD_API]);
    // Without a mark, nothing is named.
    expect(await unsentElsewhere(USERNAME, BUILD_API, [OLD_API], { storage: new Storage() })).toEqual([]);
  });

  test("the_current_api_is_not_named", async () => {
    const storage = new Storage();
    recordUnsent(await accountScope(BUILD_API, USERNAME), BUILD_API, 3, storage);
    recordUnsent(await accountScope(OLD_API, USERNAME), OLD_API, 1, storage);
    // The current address may be in the list after a switch back to it: its engine sends its own edits.
    expect(await unsentElsewhere(USERNAME, BUILD_API, [BUILD_API, OLD_API], { storage })).toEqual([OLD_API]);
    expect(await unsentElsewhere(USERNAME, `${BUILD_API}/`, [BUILD_API], { storage })).toEqual([]);
  });

  test("another_account_is_not_named", async () => {
    const storage = new Storage();
    recordUnsent(await accountScope(OLD_API, "bob"), OLD_API, 1, storage);
    expect(await unsentElsewhere(USERNAME, BUILD_API, [OLD_API], { storage })).toEqual([]);
    expect(await unsentElsewhere("bob", BUILD_API, [OLD_API], { storage })).toEqual([OLD_API]);
  });

  test("the_previous_api_address_is_kept", () => {
    const storage = new Storage();
    // A build for another API replaces the stored address with its own, and keeps the one it replaced.
    expect(storedCloudBaseUrl(`${OLD_API}/`, BUILD_API, storage)).toBe(BUILD_API);
    expect(previousCloudBaseUrls(storage)).toEqual([OLD_API]);
    // An address the build keeps is no previous one; nor is what is not an address.
    expect(storedCloudBaseUrl(BUILD_API, BUILD_API, storage)).toBe(BUILD_API);
    expect(storedCloudBaseUrl("not a url", BUILD_API, storage)).toBe(BUILD_API);
    expect(storedCloudBaseUrl("http://evil.example", BUILD_API, storage)).toBe(BUILD_API);
    expect(previousCloudBaseUrls(storage)).toEqual([OLD_API]);
    // A change of address in the settings keeps the one it left: newest first, no repeats, five at most.
    for (let n = 1; n <= 6; n++) rememberPreviousCloudBaseUrl(`https://api${n}.kamori.example`, storage);
    rememberPreviousCloudBaseUrl(`https://api5.kamori.example/`, storage);
    expect(previousCloudBaseUrls(storage)).toEqual([
      "https://api5.kamori.example",
      "https://api6.kamori.example",
      "https://api4.kamori.example",
      "https://api3.kamori.example",
      "https://api2.kamori.example",
    ]);
    // A list that is not one of addresses reads as empty; blocked storage neither throws nor keeps anything.
    storage.setItem(PREVIOUS_API_KEY, "{broken");
    expect(previousCloudBaseUrls(storage)).toEqual([]);
    storage.setItem(PREVIOUS_API_KEY, JSON.stringify([7, "not a url", OLD_API]));
    expect(previousCloudBaseUrls(storage)).toEqual([OLD_API]);
    const blocked = { getItem() { throw new Error("blocked"); }, setItem() { throw new Error("blocked"); }, removeItem() { throw new Error("blocked"); } };
    expect(() => rememberPreviousCloudBaseUrl(OLD_API, blocked)).not.toThrow();
    expect(previousCloudBaseUrls(blocked)).toEqual([]);
    expect(storedCloudBaseUrl(OLD_API, BUILD_API, blocked)).toBe(BUILD_API);
  });
});

describe("deleting the account's engine files", () => {
  const navigatorStorage = Object.getOwnPropertyDescriptor(globalThis.navigator, "storage");
  const localStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");

  afterEach(() => {
    if (navigatorStorage) Object.defineProperty(globalThis.navigator, "storage", navigatorStorage);
    else delete globalThis.navigator.storage;
    if (localStorage) Object.defineProperty(globalThis, "localStorage", localStorage);
    else delete globalThis.localStorage;
  });

  /** The origin's private file system with `kamori-web/` holding `scopes`, or without `kamori-web/`. */
  const opfs = (scopes, { failing = false } = {}) => {
    const notFound = () => Object.assign(new Error("not found"), { name: "NotFoundError" });
    const root = {
      async removeEntry(name) {
        if (failing) throw Object.assign(new Error("in use"), { name: "NoModificationAllowedError" });
        if (!scopes?.delete(name)) throw notFound();
      },
    };
    return {
      async getDirectory() {
        return {
          async getDirectoryHandle() {
            if (!scopes) throw notFound();
            return root;
          },
        };
      },
    };
  };

  const install = (storage, files) => {
    Object.defineProperty(globalThis.navigator, "storage", { value: files, configurable: true });
    Object.defineProperty(globalThis, "localStorage", { value: storage, configurable: true });
  };

  // A failing removal retries for about three seconds before it gives up.
  test("deleting_the_account_removes_its_unsent_mark", async () => {
    const storage = new Storage();
    const scope = "c".repeat(64);
    const other = "d".repeat(64);
    recordUnsent(scope, OLD_API, 1, storage);
    recordUnsent(other, OLD_API, 1, storage);

    // A removal that fails leaves the files, and so the mark.
    install(storage, opfs(new Set([scope]), { failing: true }));
    await expect(removeEngineFiles(scope)).rejects.toThrow();
    expect(storage.getItem(unsentKey(scope))).not.toBeNull();

    // The account's files are removed: its mark goes, another account's stays.
    install(storage, opfs(new Set([scope, other])));
    await removeEngineFiles(scope);
    expect(storage.getItem(unsentKey(scope))).toBeNull();
    expect(storage.getItem(unsentKey(other))).not.toBeNull();

    // Nothing left to remove (no `kamori-web/` at all): no edits either, the mark goes.
    install(storage, opfs(null));
    await removeEngineFiles(other);
    expect(storage.getItem(unsentKey(other))).toBeNull();
  }, 10_000);
});
