// The engine client of this page, so that signing out reaches it from the
// layout. The workspace makes one client per unlock lifetime and sets it here.
import { announceSignOut, type EngineClient, type TabChannel } from "../engine/client";

let current: Pick<EngineClient, "signOut"> | null = null;
let lifetime = 0;

/** The number of the next unlock lifetime of this page; the engine client carries it. */
export function nextEngineLifetime(): number {
  lifetime += 1;
  return lifetime;
}

export function setCurrentEngine(client: Pick<EngineClient, "signOut"> | null): void {
  current = client;
}

export function currentEngine(): Pick<EngineClient, "signOut"> | null {
  return current;
}

/**
 * Signs the account out of the engine in every tab: its owner stops sending and
 * closes the cache. No file is deleted. Called before the server's logout.
 *
 * A page without a client signs out all the same; with the account's `scope`, it
 * tells that account's tabs, so that the owner's engine stops and lets go of its
 * lock and files.
 */
export async function signOutEngine(
  scope?: string,
  openChannel?: (name: string) => TabChannel,
): Promise<void> {
  const client = current;
  current = null;
  if (client) await client.signOut();
  else if (scope) announceSignOut(scope, openChannel);
}
