// The messages between a page and its engine worker. Every 64-bit number
// (log positions, times in milliseconds) travels as a decimal string.

/** The codes an engine error carries. An unknown code is shown with a general phrase. */
export type EngineErrorCode =
  // `CloudError::code()`, except a refusal, which carries the server's own code.
  | "offline"
  | "rate_limited"
  | "unavailable"
  | "session_ended"
  // The server refused the token the page has just given. Not `session_ended`: only
  // the page's own refresh says whether the session is over.
  | "access_refused"
  // `SyncStopReason::code()`.
  | "access_lost"
  | "space_trashed"
  | "missing_key"
  | "invalid_history"
  | "storage"
  // The engine's own.
  | "cache_unreadable"
  | "storage_unavailable"
  | "account_changed"
  | "protocol_mismatch"
  | "not_approved"
  | "branch_changed"
  | "edit_changed"
  // The deleted item's contents are not on this device: nothing can be restored.
  | "not_restorable"
  | "engine_restarted"
  | "internal";

export interface EngineError {
  code: EngineErrorCode | (string & {});
  message: string;
  /** `edit_changed`: {@link EditChangedDetails}. */
  details?: Record<string, unknown>;
}

/** How many edits made from a blocked edit the user was shown, and how many there are now. */
export interface EditChangedDetails {
  shown: number;
  found: number;
}

/** The engine also takes the stored identity's `device_id` and `signing_private_key`. */
export interface DeviceIdentity {
  deviceId: string;
  /** 32 bytes. */
  signingPrivateKey: Uint8Array;
}

export interface OpenOptions {
  /** The account's hash from `accountScope` (hex): it names the cache directory. */
  scope: string;
  /** The account master key, 32 bytes. The cache key and salt are derived from it. */
  masterKey: Uint8Array;
  cloudBaseUrl: string;
  deviceIdentity: DeviceIdentity;
  /** The signed-in account the spaces are remembered for. */
  account: string;
  /** The page's access token, if it has one; without it the first request asks the page. */
  accessToken?: string;
}

export interface SetAsideOptions {
  scope: string;
  masterKey: Uint8Array;
}

export type ItemKind = "calendar_event" | "task" | "contact";

export type PimValue =
  | { type: "text"; value: string }
  | { type: "integer"; value: number }
  | { type: "boolean"; value: boolean }
  | { type: "text_list"; value: string[] }
  | { type: "record"; value: Record<string, string> }
  | { type: "records"; value: Record<string, string>[] }
  | { type: "bytes"; value: Uint8Array }
  | { type: "null" };

export interface ItemEdit {
  /** Omitted for a new item. */
  itemId?: string;
  kind: ItemKind;
  /** The branch to change; omitted for a new item or its main branch. */
  projectionId?: string;
  /** The head the user edited; a different head is `branch_changed`. */
  expectedHeadOperationId?: string;
  fields: Record<string, PimValue>;
}

/** What a save wrote, or wrote before under the same `clientOpId`. */
export interface SavedEdit {
  operationId: string;
  itemId: string;
  projectionId: string;
}

/** Deletes one branch of an item: its main one without a `projectionId`. */
export interface ItemDeletion {
  itemId: string;
  kind: ItemKind;
  projectionId?: string;
  /** The head the user saw; a different head is `branch_changed`. */
  expectedHeadOperationId?: string;
}

/** A branch of an item, with the fields the core reads from its text. */
export interface ItemBranch {
  spaceId: string;
  itemId: string;
  projectionId: string;
  headOperationId: string;
  kind: ItemKind;
  /** Null if the core cannot read the text; the item is listed all the same. */
  fields: Record<string, PimValue> | null;
  /** The iCalendar or vCard text. */
  payload: string | null;
  /** The item has more than one branch. */
  conflict: boolean;
}

/** A deleted branch, as the trash shows it. */
export interface DeletedItem {
  spaceId: string;
  itemId: string;
  projectionId: string;
  /** The kind of the version a restore brings back (an unknown calendar entry is an event). */
  kind: ItemKind;
  /** The deletion; `restoreItem` takes it. */
  tombstoneOperationId: string;
  /** False if this device has no version before the deletion: it is `not_restorable`. */
  restorable: boolean;
  /** The fields of the version a restore brings back, if the core can read it. */
  fields: Record<string, PimValue> | null;
  /** Milliseconds, while the deletion waits to be sent; the server's log keeps no time. */
  deletedAtMs: string | null;
}

/** A space's items with a branch that is not deleted, and the deleted branches in its trash. */
export interface ItemCount {
  spaceId: string;
  items: number;
  deleted: number;
}

/** A space the account remembers, from the page's catalog. */
export interface RememberedSpace {
  spaceId: string;
  name: string;
  keyEpoch: number;
  /** 32 bytes. */
  key: Uint8Array;
  syncStartSeq: string;
  readOnly: boolean;
}

/** An edit the server refused (`blocked`) or that waits for new keys (`waiting_for_keys`). */
export interface HeldEdit {
  spaceId: string;
  operationId: string;
  /** Empty if it is not known any more. */
  title: string;
  deletesItem: boolean;
  state: "blocked" | "waiting_for_keys";
  /** The server's code, such as `space_read_only`. */
  reasonCode: string;
  /** How many edits made from it are discarded with it. */
  dependents: number;
}

/** A signed snapshot as the server takes it in a key rotation (`RotateSpaceKeyRequest.snapshots`). */
export interface OperationEnvelope {
  space_id: string;
  stream_id: string;
  client_op_id: string;
  author_device_id: string;
  key_epoch: number;
  envelope_kind: "operation" | "snapshot" | "control";
  cipher_suite: "xchacha20_poly1305" | "aes256_gcm";
  nonce: Uint8Array;
  ciphertext: Uint8Array;
  signature: Uint8Array;
}

export interface SpaceStatus {
  spaceId: string;
  available: boolean;
  syncedAtMs: string | null;
  stopped: string | null;
  pending: number;
  blocked: number;
  waitingForKeys: number;
}

export interface SpaceSyncReport {
  applied: string;
  stopped: { reason: string; message: string } | null;
  sendAgain: boolean;
}

export interface EngineMethods {
  version: { args: []; result: string };
  /** The only way to open the engine of an account. */
  open: { args: [options: OpenOptions]; result: null };
  /** Moves an unreadable cache's account to a new, empty generation; `open` follows. */
  setAsideUnreadable: { args: [options: SetAsideOptions]; result: { generation: string } };
  registerSpaceKey: {
    args: [spaceId: string, epoch: number, key: Uint8Array, syncStartSeq: string];
    result: null;
  };
  /**
   * Forgets the key of a space the account cannot reach any more; its unsent edits stay.
   * A key that is not registered (as after a reload) has nothing to forget: `null` too.
   */
  unregisterSpaceKey: { args: [spaceId: string]; result: null };
  /** Replaces the spaces the account remembers and registers their keys. */
  rememberSpaces: { args: [records: RememberedSpace[]]; result: null };
  /** Holds this device's unsent edits of the spaces the server's list does not name. */
  holdEditsOfMissingSpaces: { args: [listedIds: string[]]; result: null };
  /** A repeat with the same `clientOpId` changes nothing and answers as the first time. */
  upsertItem: { args: [spaceId: string, edit: ItemEdit, clientOpId: string]; result: SavedEdit };
  /** A repeat with the same `clientOpId` changes nothing and answers as the first time. */
  deleteItem: { args: [spaceId: string, deletion: ItemDeletion, clientOpId: string]; result: SavedEdit };
  listItems: { args: [spaceId?: string]; result: ItemBranch[] };
  /** Newest first within a space. */
  listDeletedItems: { args: [spaceId?: string]; result: DeletedItem[] };
  /**
   * A new version made from the deletion, with the text of the version before it.
   * A repeat with the same `clientOpId` changes nothing and answers as the first time.
   */
  restoreItem: { args: [spaceId: string, tombstoneOperationId: string, clientOpId: string]; result: SavedEdit };
  itemCounts: { args: []; result: ItemCount[] };
  spaceStatuses: { args: []; result: SpaceStatus[] };
  syncSpace: { args: [spaceId: string]; result: SpaceSyncReport };
  /** Every space whose key is registered; reports by space id. */
  syncSpaces: { args: []; result: Record<string, SpaceSyncReport> };
  /** Sends what is queued; reports by space id for the spaces that had any. */
  sendPending: { args: []; result: Record<string, SpaceSyncReport> };
  heldEdits: { args: []; result: HeldEdit[] };
  releaseBlockedEdits: { args: [spaceId: string]; result: null };
  /**
   * Answers how many edits were lost. Another number of dependants than
   * `expectedDependents` is `edit_changed`; a repeat with the same `clientOpId`
   * answers the first count.
   */
  discardBlockedEdit: {
    args: [spaceId: string, operationId: string, expectedDependents: number, clientOpId: string];
    result: number;
  };
  /** How far the space's log has been received. */
  spaceCursor: { args: [spaceId: string]; result: string };
  /** For a key rotation; the streams of `quarantinedStreamIds` get none. */
  buildRotationSnapshots: {
    args: [spaceId: string, newEpoch: number, newKey: Uint8Array, coversThroughSpaceSeq: string];
    result: OperationEnvelope[];
  };
  /** The streams a key rotation names instead of sending their snapshots. */
  quarantinedStreamIds: { args: [spaceId: string, throughSpaceSeq: string]; result: string[] };
  close: { args: []; result: null };
  /** Stops sending, closes the cache and lets go of it; nothing is deleted. */
  signOut: { args: []; result: null };
}

export type EngineMethod = keyof EngineMethods;

export interface EngineCall<M extends EngineMethod = EngineMethod> {
  type: "call";
  id: number;
  method: M;
  args: EngineMethods[M]["args"];
}

export type EngineReply =
  | { type: "reply"; id: number; ok: true; value: unknown }
  | { type: "reply"; id: number; ok: false; error: EngineError };

/** Nothing is announced yet; the owner tab's events come with it. */
export type EngineEvent = never;

/** Why the page has no access token for the engine. */
export type AccessTokenRefusal = "session_ended" | "unavailable" | "offline";

/**
 * The page's answer to {@link NeedAccessToken}. `session_ended` only when the
 * refresh got Kamori's own 401; a page that does not answer in 20 s is `unavailable`.
 */
export type AccessTokenAnswer = { token: string } | { code: AccessTokenRefusal };

/**
 * The engine asks the page, which keeps the session, for an access token.
 * `rejected` is the token the server has just refused, or null for the first request.
 */
export interface NeedAccessToken {
  type: "needAccessToken";
  requestId: number;
  rejected: string | null;
}

export type AccessTokenReply = { type: "accessToken"; requestId: number } & AccessTokenAnswer;

/**
 * The page asks its worker to take the account's lock (`kamori-web-engine:<scope>`).
 * The worker holds it while it lives, so the lock goes free when the worker ends.
 */
export interface Lead {
  type: "lead";
  lock: string;
}

/** The worker holds the account's lock: this tab owns the engine. */
export interface Leading {
  type: "leading";
}

/**
 * The engine trapped (a Rust panic): every call under way has been answered with
 * `engine_restarted` and the instance serves nothing more. The page ends the worker.
 */
export interface Trapped {
  type: "trapped";
}

/** What the engine worker posts to the page. */
export type WorkerMessage = EngineReply | NeedAccessToken | Leading | Trapped;

/** What the page posts to the engine worker. */
export type PageMessage = EngineCall | AccessTokenReply | Lead;
