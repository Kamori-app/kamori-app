// The web app's log out, in its order. The layout and the acceptance fixture
// call this one function.

import { get } from "svelte/store";

import { cloudApi } from "../api/cloud";
import type { SpaceStatus } from "../engine/protocol";
import { clearLogoutPending, recordLogoutPending, type EngineClient } from "../engine/client";
import { accountScope, activeWebVaultScope, forgetMasterKeyForLocalUnlock, lockWebVault } from "../cryptoVault";
import { locale } from "../i18n";
import { appState } from "../stores/app";
import { notify } from "../stores/notifications";
import { resetSyncState } from "../stores/sync";
import { signOutEngine } from "../sync/engineSession";
import { logoutText, type UnsentAtLogout } from "../sync/engineText";
import { bestEffortLogoutWithRefresh } from "./session-flow.js";
import { finishPendingLogout } from "./pendingLogout";
import { tokenStore } from "./tokenStore";

/**
 * Logs the account out. The engine stops in every tab of the account first, and the
 * sign-out is kept on the device, so that a tab that misses the message, or a page
 * back from the back-forward cache, signs out without asking the server. Then the
 * server ends the session; if it cannot be reached, the page signs out on this
 * device all the same, says so, and keeps the logout pending until the server
 * answers ({@link logOutPendingSession}). Answers whether the server confirmed it.
 */
export async function signOutOfAccount(): Promise<{ confirmed: boolean }> {
  const { cloudBaseUrl, currentUsername } = get(appState);
  const username = currentUsername.trim();
  let scope = activeWebVaultScope();
  if (!scope && username) scope = await accountScope(cloudBaseUrl, username).catch(() => "");
  // Told to the account's tabs whatever the state of this page's engine client.
  let unsent: UnsentAtLogout = "unknown";
  await signOutEngine(scope || undefined, undefined, {
    beforeEnd: async (client) => {
      unsent = await unsentEditsOf(client);
    },
  });
  const confirmed = await bestEffortLogoutWithRefresh({
    accessToken: tokenStore.getAccessToken(),
    logout: (accessToken: string) => cloudApi.logout(cloudBaseUrl, accessToken),
    refresh: () => cloudApi.refresh(cloudBaseUrl),
    onAccessTokenRotated: (accessToken: string) => tokenStore.setAccessToken(accessToken),
  });
  if (scope) {
    if (confirmed) clearLogoutPending();
    else recordLogoutPending(scope);
  }
  // An explicit log out forgets the key that unlocks this browser's data without a
  // password (the owner's choice): the next sign-in here needs the password or the
  // Data Recovery Kit, and the message says so. The
  // engine's cache in OPFS stays on purpose. It is encrypted, and it reopens after
  // the next sign-in of the account, so that edits not sent yet are not lost.
  if (username) await forgetMasterKeyForLocalUnlock(cloudBaseUrl, username).catch(() => {});
  tokenStore.clear();
  lockWebVault();
  resetSyncState();
  appState.update((state) => ({
    ...state,
    currentUsername: "",
    accessToken: null,
    totpContinuationToken: null,
    collections: [],
  }));
  const language = get(locale);
  notify(logoutText(confirmed, unsent, language), {
    kind: confirmed ? "success" : "warning",
    source: "Kamori",
    // Kept until the user hides it: it says what the next sign-in here needs.
    persistent: true,
  });
  return { confirmed };
}

/** How long the log out waits for the engine to say what stays unsent. */
const UNSENT_QUESTION_MS = 2_000;

/** Whether the account's engine holds edits not sent yet; "unknown" if it cannot say in time. */
async function unsentEditsOf(client: Partial<EngineClient> | null): Promise<UnsentAtLogout> {
  if (!client?.call) return "unknown";
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const statuses = await Promise.race([
      client.call("spaceStatuses", []) as Promise<SpaceStatus[]>,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error("no answer")), UNSENT_QUESTION_MS);
      }),
    ]);
    return statuses.some((status) => status.pending + status.blocked + status.waitingForKeys > 0) ? "some" : "none";
  } catch {
    return "unknown";
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Logs out on the server the session whose logout it did not confirm, if one is
 * pending; quietly, in the background. Answers whether nothing is pending any more.
 */
export function logOutPendingSession(cloudBaseUrl: string = get(appState).cloudBaseUrl): Promise<boolean> {
  return finishPendingLogout({
    refresh: () => cloudApi.refresh(cloudBaseUrl),
    logout: (accessToken) => cloudApi.logout(cloudBaseUrl, accessToken),
    scopeOf: (username) => accountScope(cloudBaseUrl, username),
  }).catch(() => false);
}
