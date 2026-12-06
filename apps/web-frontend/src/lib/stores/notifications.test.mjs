import { beforeEach, describe, expect, test } from "bun:test";
import { get } from "svelte/store";

import { clearNotifications, dismissNotification, notificationStore, notify } from "./notifications.ts";

const messages = () => get(notificationStore).map((item) => item.message);

describe("the notifications", () => {
  beforeEach(() => clearNotifications());

  test("a_persistent_notice_is_never_pushed_out_by_later_ones", () => {
    notify("The edit may not have been saved", { kind: "error", persistent: true });
    notify("Waiting for the new keys", { kind: "warning", persistent: true });
    for (let index = 0; index < 8; index++) notify(`Sync completed ${index}`, { kind: "success" });
    expect(messages()).toContain("The edit may not have been saved");
    expect(messages()).toContain("Waiting for the new keys");
    // Transient notices still keep a short list.
    expect(messages().filter((message) => message.startsWith("Sync completed"))).toEqual([
      "Sync completed 3", "Sync completed 4", "Sync completed 5", "Sync completed 6", "Sync completed 7",
    ]);
  });

  test("a_persistent_notice_stays_until_it_is_dismissed", () => {
    const id = notify("Logged out on this device.", { kind: "warning", persistent: true });
    for (let index = 0; index < 10; index++) notify(`Info ${index}`);
    expect(messages()).toContain("Logged out on this device.");
    dismissNotification(id);
    expect(messages()).not.toContain("Logged out on this device.");
  });

  test("the_same_persistent_notice_again_replaces_the_older_one", () => {
    notify("Sync failed: offline", { kind: "error", persistent: true });
    notify("Sync failed: offline", { kind: "error", persistent: true });
    expect(messages()).toEqual(["Sync failed: offline"]);
  });
});
