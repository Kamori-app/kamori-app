import { decode, encode } from "@msgpack/msgpack";

import { VaultSupersededError } from "../engine/client";
import { HttpStatusError, RequestTimeoutError } from "./msgpack";

/**
 * Key rotations of a space for a new or a leaving member, as the phone's core does
 * them (`frb_api/invites.rs`, `frb_api/transport.rs`): the body is sent with a time
 * sized by its length and, while no answer says whether the server made the change,
 * sent again as the same bytes.
 */

/** The whole of one rotation: its builds, sends, pauses and the check that ends it. */
export const ROTATION_TOTAL_BUDGET_MS = 15 * 60 * 1000;

/** The time rules of a rotation. Every length is counted in `secondMs`; tests shorten it. */
export interface RotationTiming {
  secondMs: number;
  totalMs: number;
}

export const ROTATION_TIMING: RotationTiming = { secondMs: 1000, totalMs: ROTATION_TOTAL_BUDGET_MS };

const BASE_TIMEOUT_SECONDS = 90;
const BYTES_PER_SECOND = 125_000;
const MAX_TIMEOUT_SECONDS = 600;
const MIN_PAUSE_SECONDS = 5;
const MAX_SENDS = 3;
const MAX_TIMED_OUT_SENDS = 2;

/** How long one send of a rotation body may take: 90 s and a second per 125 000 bytes, at most 600 s. */
export const rotationTimeoutMs = (bodyBytes: number, timing: RotationTiming = ROTATION_TIMING): number =>
  timing.secondMs * Math.min(BASE_TIMEOUT_SECONDS + Math.floor(bodyBytes / BYTES_PER_SECOND), MAX_TIMEOUT_SECONDS);

/** The refusals and outcomes of a rotation that the page says in words (`engineText.ts`). */
export type RotationErrorCode =
  | "invite_quota_exceeded"
  | "removal_quota_exceeded"
  | "rotation_conflict"
  | "rotation_unconfirmed";

export class RotationError extends Error {
  constructor(readonly code: RotationErrorCode) {
    super(code);
    this.name = "RotationError";
  }
}

/** No answer said whether the server made the change. */
export class RotationUnconfirmed extends Error {
  constructor() {
    super("the key rotation was not confirmed");
    this.name = "RotationUnconfirmed";
  }
}

/** The rules of one rotation and the moment its budget ends. */
export interface RotationClock {
  timing: RotationTiming;
  deadline: number;
  now(): number;
  sleep(ms: number): Promise<void>;
}

export function rotationClock(
  timing: RotationTiming = ROTATION_TIMING,
  now: () => number = Date.now,
  sleep: (ms: number) => Promise<void> = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
): RotationClock {
  return { timing, deadline: now() + timing.totalMs, now, sleep };
}

type SendOutcome = { done: true; value: unknown } | { done: false; timedOut: boolean; retryAfter?: number };

/** What one failed send means: a refusal is thrown on, anything else is worth another send. */
function failedSend(error: unknown): SendOutcome {
  if (error instanceof RequestTimeoutError) return { done: false, timedOut: true };
  if (error instanceof HttpStatusError) {
    if (error.status === 408) return { done: false, timedOut: true };
    // Kamori's refusals carry a code; a proxy's answer says nothing about the change.
    if (!error.code || error.status >= 500 || (error.status === 429 && error.code === "rate_limited")) {
      return { done: false, timedOut: false, retryAfter: error.retryAfter };
    }
    throw error;
  }
  // `fetch` failed: the connection was lost, maybe after the server took the body.
  if (error instanceof TypeError) return { done: false, timedOut: false };
  throw error;
}

/**
 * Sends one rotation body until the server answers it. `send` must send the same bytes
 * each time, within the milliseconds it is given. After a timeout or a 408 it is sent
 * once more; after a lost connection, a 5xx or a `rate_limited`, after `Retry-After`,
 * at least 5 s. At most three sends, within the clock. A 409, a 429 other than
 * `rate_limited` and any other Kamori refusal are thrown at once.
 */
export async function sendRotationBody<T>(
  send: (timeoutMs: number) => Promise<T>,
  bodyBytes: number,
  clock: RotationClock,
): Promise<T> {
  let sends = 0;
  let timedOut = 0;
  for (;;) {
    const remaining = clock.deadline - clock.now();
    if (sends === MAX_SENDS || remaining <= 0) throw new RotationUnconfirmed();
    sends += 1;
    let outcome: SendOutcome;
    try {
      outcome = { done: true, value: await send(Math.min(rotationTimeoutMs(bodyBytes, clock.timing), remaining)) };
    } catch (error) {
      outcome = failedSend(error);
    }
    if (outcome.done) return outcome.value as T;
    let pause = 0;
    if (outcome.timedOut) {
      timedOut += 1;
      if (timedOut === MAX_TIMED_OUT_SENDS) throw new RotationUnconfirmed();
    } else {
      pause = clock.timing.secondMs * Math.max(outcome.retryAfter ?? 0, MIN_PAUSE_SECONDS);
    }
    if (pause >= clock.deadline - clock.now()) throw new RotationUnconfirmed();
    if (pause > 0) await clock.sleep(pause);
  }
}

/** A rotation body as it goes out. */
export interface BuiltRotation {
  body: Uint8Array;
}

export interface MembershipRotation<B extends BuiltRotation> {
  /** A removal is repeated without snapshots when the server has no room for them. */
  removal: boolean;
  /** Syncs the space and builds a body under a new rotation id. May refuse (`RotationError`). */
  build(): Promise<B>;
  /** The same removal without snapshots, every stream left out, under a new rotation id. */
  withoutSnapshots(built: B): Promise<B>;
  /** Gets a fresh access token; called once, right before the first body goes out. */
  freshToken(): Promise<void>;
  /** Sends the body within the milliseconds given. */
  send(built: B, timeoutMs: number): Promise<unknown>;
  /**
   * After no answer said it: whether the server holds this very rotation. A check that
   * fails counts as "not known" (`rotation_unconfirmed`).
   */
  confirm(built: B): Promise<boolean>;
  clock?: RotationClock;
}

const refusedWith = (error: unknown, status: number, code?: string): boolean =>
  error instanceof HttpStatusError && error.status === status && (code === undefined ? !!error.code : error.code === code);

/**
 * Builds and sends a rotation. A conflict (another device wrote, or the members,
 * devices or streams moved while it was built: 409, or 400 `invalid_request`, which is
 * how the server refuses a stream list that does not cover its log) gets one sync and
 * one new build; a second one is `rotation_conflict`. A removal refused with
 * `removal_too_large` is repeated without snapshots. `quota_exceeded` is said in words
 * and never sent again. When no answer said whether the change was made, `confirm`
 * decides; otherwise `rotation_unconfirmed`. Answers the body the server took.
 */
export async function runMembershipRotation<B extends BuiltRotation>(rotation: MembershipRotation<B>): Promise<B> {
  const clock = rotation.clock ?? rotationClock();
  let rebuilt = false;
  let refreshed = false;
  for (;;) {
    let built = await rotation.build();
    let repeatedWithoutSnapshots = false;
    let failure: unknown = null;
    for (;;) {
      if (!refreshed) {
        await rotation.freshToken();
        refreshed = true;
      }
      try {
        const current = built;
        await sendRotationBody((timeoutMs) => rotation.send(current, timeoutMs), current.body.length, clock);
        failure = null;
      } catch (error) {
        failure = error;
      }
      if (rotation.removal && !repeatedWithoutSnapshots && refusedWith(failure, 429, "removal_too_large")) {
        built = await rotation.withoutSnapshots(built);
        repeatedWithoutSnapshots = true;
        continue;
      }
      break;
    }
    if (failure === null) return built;
    if (failure instanceof RotationUnconfirmed) {
      // A check that cannot reach the server says nothing either: the rotation stays
      // unconfirmed, never claimed done or not done. A newer page still stops it.
      let taken = false;
      try {
        taken = await rotation.confirm(built);
      } catch (error) {
        if (error instanceof VaultSupersededError) throw error;
      }
      if (taken) return built;
      throw new RotationError("rotation_unconfirmed");
    }
    if (refusedWith(failure, 409) || refusedWith(failure, 400, "invalid_request")) {
      if (rebuilt) throw new RotationError("rotation_conflict");
      rebuilt = true;
      continue;
    }
    if (refusedWith(failure, 429, "quota_exceeded")) {
      throw new RotationError(rotation.removal ? "removal_quota_exceeded" : "invite_quota_exceeded");
    }
    throw failure;
  }
}

/**
 * What the server last said about a space's log (`spaceStorage` of the engine), with
 * numbers as decimal strings.
 */
export interface RotationStorage {
  spaceUsed: string;
  spaceSoft: string;
  accountState: string;
}

/**
 * Refuses an invite when the space or its owner's account is at the soft limit, or,
 * with the snapshots' charge, when the log would pass it with them, as the server does.
 */
export function ensureInviteRoom(storage: RotationStorage | null, snapshotCharge = "0"): void {
  if (!storage) return;
  const used = BigInt(storage.spaceUsed);
  const soft = BigInt(storage.spaceSoft);
  if (storage.accountState !== "ok" || used >= soft || used + BigInt(snapshotCharge) > soft) {
    throw new RotationError("invite_quota_exceeded");
  }
}

/**
 * Where a removal without snapshots left the space (the core's
 * `space_metadata::Unsnapshotted`): devices that connect later read the log only from
 * `base_space_seq` on.
 */
export interface Unsnapshotted {
  base_space_seq: number;
  key_epoch: number;
}

/** What a rotation does to the marker in the space's metadata. */
export type MarkerChange = { set: Unsnapshotted } | "clear" | "keep";

const metadataMap = (plain: Uint8Array | null): Record<string, unknown> | null => {
  if (!plain) return null;
  try {
    const value = decode(plain);
    return value && typeof value === "object" && !Array.isArray(value) && !(value instanceof Uint8Array)
      ? (value as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
};

/** The marker of decrypted space metadata; metadata without it is not degraded. */
export function unsnapshottedOf(plain: Uint8Array | null): Unsnapshotted | null {
  const marker = metadataMap(plain)?.unsnapshotted as Record<string, unknown> | undefined;
  if (!marker || typeof marker !== "object") return null;
  const base = Number(marker.base_space_seq);
  const epoch = Number(marker.key_epoch);
  return Number.isSafeInteger(base) && Number.isSafeInteger(epoch) ? { base_space_seq: base, key_epoch: epoch } : null;
}

/**
 * The decrypted metadata a rotation seals with the new key: only the marker changes.
 * Every other field stays; metadata that cannot be read is kept unless a marker has
 * to be set, and then holds the marker and `fallback` (the space's name).
 */
export function withMarker(
  plain: Uint8Array | null,
  change: MarkerChange,
  fallback: Record<string, unknown>,
): Uint8Array {
  const fields = metadataMap(plain);
  if (change === "keep" || (change === "clear" && (!fields || !("unsnapshotted" in fields)))) {
    return plain ?? encode(fallback);
  }
  const next: Record<string, unknown> = { ...(fields ?? fallback) };
  if (change === "clear") delete next.unsnapshotted;
  else next.unsnapshotted = { base_space_seq: change.set.base_space_seq, key_epoch: change.set.key_epoch };
  return encode(next);
}
