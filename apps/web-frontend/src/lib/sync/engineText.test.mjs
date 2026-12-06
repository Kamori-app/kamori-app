import { describe, expect, test } from "bun:test";

import { HttpStatusError } from "../api/msgpack.ts";
import {
  ENGINE_ERROR_TEXT,
  STOP_REASON_TEXT,
  bothLanguages,
  engineErrorText,
  heldReasonText,
  stopReasonText,
} from "./engineText.ts";

// Every code of the engine protocol (`protocol.ts`, `EngineErrorCode`) and every
// reason a space stops (`SyncStopReason::code()`).
const ENGINE_CODES = [
  "offline", "rate_limited", "unavailable", "session_ended", "access_refused",
  "access_lost", "space_trashed", "missing_key", "invalid_history", "storage",
  "cache_unreadable", "storage_unavailable", "account_changed", "protocol_mismatch",
  "not_approved", "branch_changed", "edit_changed", "not_restorable", "engine_restarted",
  "handover_failed", "internal",
];
const STOP_REASONS = [
  "offline", "rate_limited", "unavailable", "session_ended", "access_refused",
  "access_lost", "space_trashed", "missing_key", "invalid_history", "storage",
];

describe("the phrases of the engine's codes", () => {
  test("every_engine_code_has_its_own_phrase_in_both_languages", () => {
    expect(Object.keys(ENGINE_ERROR_TEXT).sort()).toEqual([...ENGINE_CODES].sort());
    const seen = { en: new Set(), ru: new Set() };
    for (const code of ENGINE_CODES) {
      for (const locale of ["en", "ru"]) {
        const text = engineErrorText({ code, message: "the engine's own words" }, locale);
        // No code is shown raw (a plain word such as "internal" may be part of a phrase).
        if (code.includes("_")) expect(text).not.toContain(code);
        expect(text).not.toContain("the engine's own words");
        expect(text).not.toContain("could not finish this (");
        expect(text).not.toContain("не удалось выполнить это действие (");
        seen[locale].add(text);
      }
      // Russian is not the English text.
      expect(engineErrorText({ code, message: "" }, "ru")).not.toBe(engineErrorText({ code, message: "" }, "en"));
    }
    expect(seen.en.size).toBe(ENGINE_CODES.length);
    expect(seen.ru.size).toBe(ENGINE_CODES.length);
  });

  test("the_carried_codes_say_what_happened", () => {
    expect(engineErrorText({ code: "not_restorable", message: "x" }, "en"))
      .toBe("This item cannot be restored: its contents are not on this device.");
    expect(engineErrorText({ code: "not_restorable", message: "x" }, "ru"))
      .toBe("Этот элемент нельзя восстановить: его содержимого нет на этом устройстве.");
    expect(engineErrorText({ code: "handover_failed", message: "x" }, "en"))
      .toBe("Another Kamori tab did not let go of the data in time. Try again, or close the other tab.");
    expect(engineErrorText({ code: "missing_key", message: "x" }, "en"))
      .toBe("This device does not have the key of the space yet. Sync and try again.");
    expect(engineErrorText({ code: "missing_key", message: "x" }, "ru"))
      .toBe("У этого устройства ещё нет ключа пространства. Синхронизируйте и повторите попытку.");
    expect(engineErrorText({ code: "storage_unavailable", message: "x" }, "ru"))
      .toBe("Это окно браузера не может хранить данные Kamori — как приватное окно. Без этого Kamori здесь не работает: откройте Kamori в обычном окне.");
  });

  test("every_stop_reason_has_its_own_phrase", () => {
    expect(Object.keys(STOP_REASON_TEXT).sort()).toEqual([...STOP_REASONS].sort());
    for (const reason of STOP_REASONS) {
      if (reason.includes("_")) expect(stopReasonText(reason, "en")).not.toContain(reason);
      expect(stopReasonText(reason, "ru")).not.toBe(stopReasonText(reason, "en"));
    }
    expect(stopReasonText("unavailable", "en")).toBe("The server is not responding");
    expect(stopReasonText("unavailable", "ru")).toBe("Сервер не отвечает");
    expect(stopReasonText("rate_limited", "ru")).toBe("Сервер просит подождать");
    expect(stopReasonText("access_refused", "en")).toBe("The server refused access");
    expect(stopReasonText("brand_new", "en")).toBe("Kamori could not finish this (brand_new).");
  });

  test("a_held_edit_says_the_servers_reason_in_words", () => {
    expect(heldReasonText("forbidden", "en")).toBe("You are not allowed to change this space");
    expect(heldReasonText("space_read_only", "ru")).toBe("Вам разрешено только читать это пространство");
    expect(heldReasonText("invalid_operation", "en")).toBe("The server did not accept the edit");
    expect(heldReasonText("teapot", "en")).toBe("The server refused the edit (code: teapot)");
    expect(heldReasonText("teapot", "ru")).toBe("Сервер отклонил правку (код: teapot)");
  });

  test("a_401_after_a_good_refresh_is_said_in_words", () => {
    // The server's own message is English; the page says it in the user's language.
    const refused = new HttpStatusError("invalid access token", 401, { code: "unauthorized", request_id: "r" });
    expect(engineErrorText(refused, "en")).toBe("The server refused access. Try again; if this repeats, sign in again.");
    expect(engineErrorText(refused, "ru")).toBe("Сервер отказал в доступе. Повторите попытку; если это повторится, войдите снова.");
    expect(engineErrorText(new HttpStatusError("Service Unavailable", 503), "ru")).toBe("Сервер не отвечает. Повторите попытку позже.");
    // A one-shot action is not retried by itself: no phrase promises that.
    for (const phrase of Object.values(ENGINE_ERROR_TEXT)) expect(phrase.en).not.toContain("will try again");
  });

  test("a_plain_error_keeps_its_message", () => {
    expect(engineErrorText(new Error("Reader access does not allow changes."), "en")).toBe("Reader access does not allow changes.");
    expect(engineErrorText("plain", "en")).toBe("plain");
  });

  test("both_languages_are_kept_for_a_later_switch", () => {
    expect(bothLanguages((locale) => stopReasonText("offline", locale))).toEqual({ en: "No connection", ru: "Нет соединения" });
  });
});
