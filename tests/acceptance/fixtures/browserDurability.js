// Test-only shell around the unchanged AppWorkspace, engine client and worker,
// vault and auth client. It signs in and out in the web app's order: a sign-in
// announces the account to every tab, unlocks the vault, keeps the token and
// mounts the workspace; a sign-out signs the engine out in every tab of the
// account, logs out on the server, locks the vault and drops the token. As the
// layout does, the workspace is unmounted whenever the page has no access token.
import { mount, unmount } from "svelte";
import AppWorkspace from "../../../apps/web-frontend/src/lib/components/app/AppWorkspace.svelte";
import { cloudApi } from "../../../apps/web-frontend/src/lib/api/cloud";
import * as vault from "../../../apps/web-frontend/src/lib/cryptoVault";
import { appState } from "../../../apps/web-frontend/src/lib/stores/app";
import { tokenStore } from "../../../apps/web-frontend/src/lib/auth/tokenStore";
import { requestManualSync, resetSyncState, syncState } from "../../../apps/web-frontend/src/lib/stores/sync";
import { notificationStore } from "../../../apps/web-frontend/src/lib/stores/notifications";
import { currentEngine, signOutEngine } from "../../../apps/web-frontend/src/lib/sync/engineSession";
import { announceSignIn } from "../../../apps/web-frontend/src/lib/engine/client";
import { bestEffortLogoutWithRefresh } from "../../../apps/web-frontend/src/lib/auth/session-flow.js";
let component;
let sessionState;
const unmountWorkspace = () => {
  const mounted = component;
  component = undefined;
  if (mounted) void unmount(mounted);
};
appState.subscribe(state => {
  sessionState = state;
  if (component && !state.accessToken) queueMicrotask(() => { if (!sessionState.accessToken) unmountWorkspace(); });
});
// The layout's `logout`, in its order. `signingOut` is true from its start to its end.
const signOut = async () => {
  window.durability.signingOut = true;
  try {
    await signOutAsTheLayoutDoes();
  } finally {
    window.durability.signingOut = false;
  }
};
const signOutAsTheLayoutDoes = async () => {
  await signOutEngine();
  await bestEffortLogoutWithRefresh({
    accessToken: tokenStore.getAccessToken(),
    logout: accessToken => cloudApi.logout(sessionState.cloudBaseUrl, accessToken),
    refresh: () => cloudApi.refresh(sessionState.cloudBaseUrl),
    onAccessTokenRotated: accessToken => tokenStore.setAccessToken(accessToken),
  });
  tokenStore.clear();
  vault.lockWebVault();
  resetSyncState();
  appState.update(state => ({ ...state, currentUsername: "", accessToken: null, totpContinuationToken: null, collections: [] }));
  unmountWorkspace();
};
window.durability = {
  cloudApi, vault, requestManualSync, signOut, signingOut: false,
  session: () => ({ username: sessionState.currentUsername, accessToken: sessionState.accessToken, token: tokenStore.getAccessToken() }),
  mounted: () => Boolean(component),
  /** Calls this page's engine client, for what the engine itself holds. */
  engine(method, args = []) {
    const client = currentEngine();
    if (!client) return Promise.reject(new Error("This page has no engine client."));
    // The engine refuses with `{code, message}`: name it for the test's report.
    return client.call(method, args).catch(error => { throw new Error(`${method}: ${JSON.stringify(error)}`); });
  },
  scope: (endpoint, account) => vault.accountScope(endpoint, account),
  async start({ endpoint, account, space, keyByte = 7 }) {
    if (component || sessionState.accessToken) await signOut();
    const scope = await vault.accountScope(endpoint, account);
    announceSignIn(scope);
    const device = await vault.unlockOrCreateWebVault(endpoint, account, new Uint8Array(32).fill(keyByte));
    await vault.storeSpaceKey(space, 1, new Uint8Array(32).fill(9));
    tokenStore.setAccessToken(`synthetic-${account}`);
    appState.set({ cloudBaseUrl: endpoint, currentUsername: account, accessToken: `synthetic-${account}`,
      totpContinuationToken: null, collections: [{ id: space, name: "Durability", role: "editor",
      keyAvailable: true, keyEpoch: 1, syncedItems: 0 }], syncedItemsTotal: 0, lastSyncedSeq: 0 });
    resetSyncState();
    component = mount(AppWorkspace, { target: document.body, props: { view: "tasks" } });
    return { scope, deviceId: device.deviceId, signingPublicKey: Array.from(device.identity.signing_public_key) };
  },
};
syncState.subscribe(state => { window.durability.sync = state; });
notificationStore.subscribe(state => { window.durability.notifications = state; });
