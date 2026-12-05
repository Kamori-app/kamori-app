import { expect, test, type Page } from "@playwright/test";
import { uiHost } from "./uiHost";
let host: Awaited<ReturnType<typeof uiHost>>;
test.beforeAll(async () => { host = await uiHost("desktop"); });
test.afterAll(async () => { await host?.close(); });

type Call = { command: string; payload?: any };
// Real Tauri IPC rejects with the serialized error of the command: `{code, message}`.
type IpcFailure = { code: string; message: string };
const failure = (value: string | IpcFailure): IpcFailure =>
  typeof value === "string" ? { code: "unknown", message: value } : value;
async function desktop(page: Page, restored = false, running = false, startFailure?: IpcFailure, syncProblem: string | null = null) {
  const calls: Call[] = [];
  const failures = new Map<string, string | IpcFailure>();
  const pending = new Map<string, { resolve: (value?: any) => void; reject: (error: IpcFailure) => void }>();
  const holds = new Set<string>();
  if (startFailure) failures.set("restore_session", startFailure);
  let collections = [{ id: "space-1", name: "Cached personal", synced_items: 4 }];
  await page.exposeFunction("uiIpc", async (call: Call) => {
    calls.push(call);
    if (failures.has(call.command)) throw failure(failures.get(call.command)!);
    if (holds.has(call.command)) return new Promise((resolve, reject) => pending.set(call.command, { resolve, reject }));
    switch (call.command) {
      case "configure_backend": case "apply_window_preferences": case "open_license": return;
      case "restore_session": return restored;
      case "reset_local_cache": return { suffix: ".unreadable-1764930000000", key_not_kept: false };
      case "password_login": restored = true; return { totp_verified: true };
      case "dashboard_snapshot": return { signed_in: restored, server: { running, bind_addr: "127.0.0.1:8181" }, collections_total: collections.length, synced_items_total: 4, sync_problem: syncProblem };
      case "start_local_server": running = true; return { running, bind_addr: "127.0.0.1:8181" };
      case "stop_local_server": running = false; return { running, bind_addr: "127.0.0.1:8181" };
      case "sync_now": return 3;
      case "list_collections": return collections;
      case "create_collection": {
        const collection = { id: "space-2", name: call.payload.name, synced_items: 0 };
        collections = [...collections, collection]; return collection;
      }
      default: throw new Error(`Unexpected IPC ${call.command}`);
    }
  });
  await page.goto(host.origin);
  const started = startFailure ? "restore_session" : "dashboard_snapshot";
  await expect.poll(() => calls.filter(c => c.command === started).length).toBeGreaterThan(0);
  // The server ends the session, and the background signs it out.
  const endSession = () => { restored = false; running = false; syncProblem = "session_ended"; };
  return { calls, failures, holds, pending, endSession };
}

test("desktop is sign-in-only, blocks blank credentials, and recovers after a rejected sign-in", async ({ page }) => {
  const ipc = await desktop(page);
  await expect(page.getByRole("heading", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: /register|sign up|create account/i })).toHaveCount(0);
  await expect(page.getByRole("link", { name: /register|sign up|create account/i })).toHaveCount(0);
  await page.locator("form input").nth(0).fill("   ");
  await page.locator("form input").nth(1).fill("synthetic-password");
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByText("Enter your username to continue.")).toBeVisible();
  expect(ipc.calls.filter(c => c.command === "password_login")).toEqual([]);
  await page.locator("form input").nth(0).fill("  alice  ");
  await page.locator("form input").nth(2).fill(" 123456 ");
  ipc.holds.add("password_login");
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByRole("button", { name: "Signing in…" })).toBeDisabled();
  await expect(page.getByRole("button", { name: "Continue in browser" })).toBeDisabled();
  expect(ipc.calls.at(-1)).toEqual({ command: "password_login", payload: { username: "alice", password: "synthetic-password", totpCode: "123456" } });
  ipc.pending.get("password_login")!.reject({ code: "unknown", message: "Invalid second factor" });
  await expect(page.getByText("Sign-in failed: Invalid second factor")).toBeVisible();
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeEnabled();
  ipc.holds.clear();
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Desktop control center" })).toBeVisible();
  await expect(page.getByText("Signed in with password.")).toBeVisible();
  expect(ipc.calls.filter(c => c.command === "password_login")).toHaveLength(2);
});

test("restored desktop preserves cached controls through offline sync failure and recovery", async ({ page }) => {
  const ipc = await desktop(page, true, true);
  await expect(page.getByRole("heading", { name: "Desktop control center" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Start DAV bridge", exact: true })).toBeDisabled();
  await expect(page.getByRole("button", { name: "Stop DAV bridge", exact: true })).toBeEnabled();
  ipc.failures.set("sync_now", "Synthetic offline network");
  await page.getByRole("button", { name: "Sync now", exact: true }).click();
  await expect(page.getByText("Synthetic offline network", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Sync now", exact: true })).toBeEnabled();
  await page.getByRole("button", { name: "Spaces", exact: true }).click();
  await expect(page.getByText("Cached personal", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Dashboard", exact: true }).click();
  ipc.failures.clear();
  await page.getByRole("button", { name: "Sync now", exact: true }).click();
  await expect(page.getByText("Sync complete: applied 3 encrypted operations.")).toBeVisible();
  await page.getByRole("button", { name: "Stop DAV bridge", exact: true }).click();
  await expect(page.getByRole("button", { name: "Start DAV bridge", exact: true })).toBeEnabled();
  // Only the DAV listener stops: the session syncs as long as it lasts.
  await expect(page.getByRole("button", { name: "Sync now", exact: true })).toBeEnabled();
  await expect(page.getByText("Local DAV bridge stopped. Encrypted sync goes on in the background.")).toBeVisible();
  await page.getByRole("button", { name: "Sync now", exact: true }).click();
  await expect(page.getByText("Sync complete: applied 3 encrypted operations.")).toBeVisible();
  expect(ipc.calls.filter(c => ["sync_now", "stop_local_server"].includes(c.command))).toEqual([
    { command: "sync_now", payload: {} }, { command: "sync_now", payload: {} }, { command: "stop_local_server", payload: {} },
    { command: "sync_now", payload: {} },
  ]);
  expect(ipc.calls.slice(0, 3)).toEqual([
    { command: "configure_backend", payload: { cloudBaseUrl: "https://api.kamori.app" } },
    { command: "restore_session", payload: {} },
    { command: "apply_window_preferences", payload: { closeBehavior: "quit", showTrayIcon: false } },
  ]);
});

test("desktop space creation rejects whitespace and sends a trimmed name before refreshing the visible list", async ({ page }) => {
  const ipc = await desktop(page, true);
  await page.getByRole("button", { name: "Spaces", exact: true }).click();
  await expect(page.getByText("Cached personal", { exact: true })).toBeVisible();
  await page.getByPlaceholder("Personal", { exact: true }).fill("   ");
  await page.getByRole("button", { name: "Create space", exact: true }).click();
  expect(ipc.calls.filter(c => c.command === "create_collection")).toEqual([]);
  await page.getByPlaceholder("Personal", { exact: true }).fill("  Work calendar  ");
  await page.getByRole("button", { name: "Create space", exact: true }).click();
  await expect(page.getByText("Work calendar", { exact: true })).toBeVisible();
  await expect(page.getByPlaceholder("Personal", { exact: true })).toHaveValue("");
  expect(ipc.calls.filter(c => c.command === "create_collection")).toEqual([
    { command: "create_collection", payload: { name: "Work calendar" } },
  ]);
});


test("desktop license uses fixed native IPC and reports launch failure", async ({ page }) => {
  const ipc = await desktop(page, true);
  const link = page.getByRole("link", { name: "License", exact: true });
  await expect(link).toHaveAttribute("target", "_blank");
  await expect(link).toHaveAttribute("href", "https://github.com/Kamori-app/kamori-app/blob/main/LICENSE.md");
  ipc.failures.set("open_license", "Synthetic browser unavailable");
  await link.click();
  await expect(page.getByRole("alert")).toHaveText("Synthetic browser unavailable");
  ipc.failures.clear();
  await link.click();
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(ipc.calls.filter(c => c.command === "open_license")).toEqual([
    { command: "open_license", payload: {} }, { command: "open_license", payload: {} },
  ]);
});

test("an unreadable cache at start is explained and set aside only after a confirmation that defaults to cancel", async ({ page }) => {
  const ipc = await desktop(page, false, false, { code: "cache_unreadable", message: "cache_unreadable: synthetic" });
  await expect(page.getByRole("heading", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByText("The local data on this computer cannot be opened.", { exact: false })).toBeVisible();
  const reset = page.getByRole("button", { name: "Set local data aside…", exact: true });
  await reset.click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Nothing is deleted: the old data is kept in the app folder");
  await expect(dialog.getByRole("button", { name: "Cancel", exact: true })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  expect(ipc.calls.filter(c => c.command === "reset_local_cache")).toEqual([]);
  await reset.click();
  await page.getByRole("dialog").getByRole("button", { name: "Set aside and start over", exact: true }).click();
  await expect(page.getByText("The old local data was set aside in the app folder. Sign in to start over.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Set local data aside…", exact: true })).toHaveCount(0);
  expect(ipc.calls.filter(c => c.command === "reset_local_cache")).toEqual([{ command: "reset_local_cache", payload: {} }]);
});

test("a reset whose key could not be kept says the data was set aside anyway", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("kamori.desktop.locale", "ru"));
  const ipc = await desktop(page, false, false, { code: "cache_unreadable", message: "synthetic" });
  ipc.holds.add("reset_local_cache");
  await page.getByRole("button", { name: "Отложить локальные данные…", exact: true }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Отложить и начать заново", exact: true }).click();
  await expect.poll(() => ipc.pending.has("reset_local_cache")).toBe(true);
  ipc.pending.get("reset_local_cache")!.resolve({ suffix: ".unreadable-1764930000000", key_not_kept: true });
  await expect(page.getByText("Старые локальные данные отложены в папке приложения, но их ключ не удалось сохранить под новым именем.", { exact: false })).toBeVisible();
  await expect(page.getByText("Ничего не изменено", { exact: false })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Отложить локальные данные…", exact: true })).toHaveCount(0);
});

test("the reset confirmation is in Russian as well and defaults to Отмена", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("kamori.desktop.locale", "ru"));
  const ipc = await desktop(page, false, false, { code: "cache_unreadable", message: "synthetic" });
  await expect(page.getByText("Локальные данные на этом компьютере не открываются.", { exact: false })).toBeVisible();
  await page.getByRole("button", { name: "Отложить локальные данные…", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Ничего не удаляется: старые данные остаются в папке приложения");
  await expect(dialog.getByRole("button", { name: "Отмена", exact: true })).toBeFocused();
  await dialog.getByRole("button", { name: "Отмена", exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(ipc.calls.filter(c => c.command === "reset_local_cache")).toEqual([]);
});

test("a locked keychain is explained without offering a reset", async ({ page }) => {
  await desktop(page, false, false, { code: "keychain_unavailable", message: "synthetic locked keychain" });
  await expect(page.getByText("Kamori cannot read its key from the system keychain.", { exact: false })).toBeVisible();
  await expect(page.getByRole("button", { name: "Set local data aside…", exact: true })).toHaveCount(0);
});

test("a failed start is shown instead of a silent sign-in page", async ({ page }) => {
  await desktop(page, false, false, { code: "synthetic_new_code", message: "synthetic detail" });
  await expect(page.getByRole("heading", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByText("Something went wrong (code synthetic_new_code).", { exact: false })).toBeVisible();
  await expect(page.getByRole("button", { name: "Set local data aside…", exact: true })).toHaveCount(0);
});

test("a second window says that Kamori is already open", async ({ page }) => {
  const ipc = await desktop(page, false, false, { code: "already_running", message: "synthetic" });
  ipc.failures.set("configure_backend", { code: "already_running", message: "synthetic" });
  await page.reload();
  await expect(page.getByText("Kamori is already open.", { exact: false })).toBeVisible();
  await expect(page.getByRole("button", { name: "Set local data aside…", exact: true })).toHaveCount(0);
});

test("a second window says so in Russian as well", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("kamori.desktop.locale", "ru"));
  await desktop(page, false, false, { code: "already_running", message: "synthetic" });
  await expect(page.getByText("Kamori уже открыт.", { exact: false })).toBeVisible();
});

test("an unreadable cache found at sign-in offers the reset, and a second factor is asked for by name", async ({ page }) => {
  const ipc = await desktop(page);
  await page.locator("form input").nth(0).fill("alice");
  await page.locator("form input").nth(1).fill("synthetic-password");
  ipc.failures.set("password_login", { code: "totp_required", message: "TOTP is required. Enter TOTP code and press Login again." });
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByText("Enter the code from your authenticator app and sign in again.")).toBeVisible();
  ipc.failures.set("password_login", { code: "cache_unreadable", message: "synthetic" });
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByRole("button", { name: "Set local data aside…", exact: true })).toBeVisible();
});

test("a sign-in ended by a sign-out says why, in English and in Russian", async ({ page }) => {
  const ipc = await desktop(page);
  await page.locator("form input").nth(0).fill("alice");
  await page.locator("form input").nth(1).fill("synthetic-password");
  ipc.failures.set("password_login", { code: "sign_in_cancelled", message: "synthetic" });
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByText("The sign-in was stopped: you signed out or started another sign-in.", { exact: false })).toBeVisible();
  await page.evaluate(() => localStorage.setItem("kamori.desktop.locale", "ru"));
  await page.reload();
  await page.locator("form input").nth(0).fill("alice");
  await page.locator("form input").nth(1).fill("synthetic-password");
  await page.getByRole("button", { name: "Войти", exact: true }).click();
  await expect(page.getByText("Вход прерван: вы вышли из аккаунта или начали другой вход.", { exact: false })).toBeVisible();
});

test("a restore without a network shows the dashboard and says that there is no network", async ({ page }) => {
  await desktop(page, true, true, undefined, "offline");
  await expect(page.getByRole("heading", { name: "Desktop control center" })).toBeVisible();
  await expect(page.getByText("No network. Kamori works with the data on this computer and syncs when the connection is back.", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Stop DAV bridge", exact: true })).toBeEnabled();
  await page.evaluate(() => localStorage.setItem("kamori.desktop.locale", "ru"));
  await page.reload();
  await expect(page.getByText("Нет сети. Kamori работает с данными на этом компьютере и синхронизирует их, когда связь вернётся.", { exact: true })).toBeVisible();
});

test("a sync problem without its own text names its code", async ({ page }) => {
  await desktop(page, true, false, undefined, "synthetic_stop");
  await expect(page.getByText("Sync stopped (code synthetic_stop).", { exact: true })).toBeVisible();
});

test("a session the server ended returns to the sign-in page and says why", async ({ page }) => {
  const ipc = await desktop(page, true);
  await expect(page.getByRole("heading", { name: "Desktop control center" })).toBeVisible();
  ipc.endSession();
  await expect(page.getByRole("heading", { name: "Sign in", exact: true })).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Your session has ended. Sign in again.", { exact: false })).toBeVisible();
});

test("a restore whose session has ended explains it on the sign-in page, in Russian as well", async ({ page }) => {
  await desktop(page, false, false, { code: "session_ended", message: "synthetic" });
  await expect(page.getByText("Your session has ended. Sign in again.", { exact: false })).toBeVisible();
  await page.evaluate(() => localStorage.setItem("kamori.desktop.locale", "ru"));
  await page.reload();
  await expect(page.getByText("Сеанс завершён. Войдите снова.", { exact: false })).toBeVisible();
});
