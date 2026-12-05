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

export interface ItemBranch {
  spaceId: string;
  itemId: string;
  projectionId: string;
  headOperationId: string;
  kind: "contact" | "calendar";
  payload: string | null;
  conflict: boolean;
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
  /** A repeat with the same `clientOpId` changes nothing and answers as the first time. */
  upsertItem: { args: [spaceId: string, edit: ItemEdit, clientOpId: string]; result: SavedEdit };
  listItems: { args: [spaceId?: string]; result: ItemBranch[] };
  spaceStatuses: { args: []; result: SpaceStatus[] };
  syncSpace: { args: [spaceId: string]; result: SpaceSyncReport };
  close: { args: []; result: null };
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

/** What the engine worker posts to the page. */
export type WorkerMessage = EngineReply | NeedAccessToken;

/** What the page posts to the engine worker. */
export type PageMessage = EngineCall | AccessTokenReply;
