// The engine client of this page, so that signing out reaches it from the
// layout. The workspace makes one client per unlock lifetime and sets it here.
import type { EngineClient } from "../engine/client";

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
 */
export async function signOutEngine(): Promise<void> {
  const client = current;
  current = null;
  await client?.signOut();
}
