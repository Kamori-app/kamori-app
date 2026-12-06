import { describe, expect, test } from "bun:test";

import { PENDING_REMOVALS_KEY, rememberPendingRemoval, retryPendingRemovals } from "./files.ts";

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

const SCOPE = "a".repeat(64);
const OTHER_SCOPE = "b".repeat(64);

describe("engine files left by a failed removal", () => {
  test("a_failed_removal_keeps_only_the_scope_once", () => {
    const storage = new Storage();
    rememberPendingRemoval(SCOPE, storage);
    rememberPendingRemoval(SCOPE, storage);
    rememberPendingRemoval(OTHER_SCOPE, storage);
    expect(JSON.parse(storage.getItem(PENDING_REMOVALS_KEY))).toEqual([SCOPE, OTHER_SCOPE]);
  });

  test("the_next_start_removes_what_it_can_and_keeps_the_rest", async () => {
    const storage = new Storage();
    rememberPendingRemoval(SCOPE, storage);
    rememberPendingRemoval(OTHER_SCOPE, storage);
    const tried = [];
    await retryPendingRemovals(async (scope) => {
      tried.push(scope);
      if (scope === OTHER_SCOPE) throw new Error("still held");
    }, storage);
    expect(tried).toEqual([SCOPE, OTHER_SCOPE]);
    expect(JSON.parse(storage.getItem(PENDING_REMOVALS_KEY))).toEqual([OTHER_SCOPE]);

    await retryPendingRemovals(async () => {}, storage);
    expect(storage.getItem(PENDING_REMOVALS_KEY)).toBeNull();
  });

  test("a_record_that_is_not_a_list_of_scopes_is_dropped", async () => {
    const storage = new Storage();
    storage.setItem(PENDING_REMOVALS_KEY, JSON.stringify(["not a scope", 7, SCOPE]));
    const tried = [];
    await retryPendingRemovals(async (scope) => {
      tried.push(scope);
    }, storage);
    expect(tried).toEqual([SCOPE]);
    expect(storage.getItem(PENDING_REMOVALS_KEY)).toBeNull();

    storage.setItem(PENDING_REMOVALS_KEY, "{broken");
    await retryPendingRemovals(async () => {
      throw new Error("never called");
    }, storage);
    expect(storage.getItem(PENDING_REMOVALS_KEY)).toBeNull();
  });

  test("blocked_storage_neither_records_nor_fails", async () => {
    const blocked = {
      getItem() { throw new Error("blocked"); },
      setItem() { throw new Error("blocked"); },
      removeItem() { throw new Error("blocked"); },
    };
    expect(() => rememberPendingRemoval(SCOPE, blocked)).not.toThrow();
    await retryPendingRemovals(async () => {}, blocked);
    rememberPendingRemoval(SCOPE, null);
    await retryPendingRemovals(async () => {}, null);
  });
});
