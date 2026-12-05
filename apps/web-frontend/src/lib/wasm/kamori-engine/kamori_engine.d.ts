/* tslint:disable */
/* eslint-disable */

/**
 * The sync engine of one account in this worker.
 */
export class WebEngine {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Stops sending, waits for the calls under way, closes the cache and lets go of
     * the pool, so that another worker can open it. Closing twice does nothing.
     */
    close(): Promise<void>;
    /**
     * The items of one space, or of every space the engine knows, without deleted ones.
     */
    listItems(space_id?: string | null): Promise<any>;
    /**
     * The only way to open an engine: takes the account's pool in its current
     * generation, opens the encrypted cache and starts the runner. A cache the key
     * does not open is `cache_unreadable` and stays as it is.
     *
     * `access_tokens(rejected)` gets an access token from the page. `rejected` is the
     * token the server has just refused, or `null` for the first request. Its promise
     * answers `{token}`, or `{code}` with `session_ended`, `unavailable` or `offline`.
     */
    static open(options: any, access_tokens: Function): Promise<WebEngine>;
    registerSpaceKey(space_id: string, epoch: number, key: Uint8Array | number[], sync_start_seq: string): Promise<void>;
    /**
     * Moves the account to a new generation when its cache cannot be read, so that
     * the next `open` starts an empty one. The old generation is left as it is. A
     * cache that the key opens is not set aside, and one that does not exist yet
     * needs nothing. Answers the generation that `open` uses now.
     */
    static setAsideUnreadable(options: any): Promise<any>;
    spaceStatuses(): Promise<any>;
    /**
     * Receives and sends one space. A space that stops says why in its report.
     */
    syncSpace(space_id: string): Promise<any>;
    /**
     * Saves an edit under `client_op_id`. A repeat with the same id changes nothing
     * and answers what the first save wrote.
     */
    upsertItem(space_id: string, edit: any, client_op_id: string): Promise<any>;
}

export function assign_pim_branch_graph(default_projection_resource_id: string, nodes: any): any;

export function decrypt_group_key_from_peer(encrypted: any, recipient_private_key: Uint8Array | number[]): Uint8Array;

export function decrypt_payload(encrypted: any, key: Uint8Array | number[], aad: Uint8Array | number[]): Uint8Array;

export function decrypt_vault_bytes(master_key: Uint8Array | number[], encrypted: Uint8Array | number[]): Uint8Array;

export function derive_account_recovery_keypair(master_key: Uint8Array | number[]): any;

export function encrypt_account_master_key_for_device(master_key: Uint8Array | number[], peer_public_key: Uint8Array | number[], flow_id: string): Uint8Array;

export function encrypt_group_key_for_peer(cmk: Uint8Array | number[], peer_public_key: Uint8Array | number[]): any;

export function encrypt_payload(algorithm: any, key: Uint8Array | number[], nonce: Uint8Array | number[], plaintext: Uint8Array | number[], aad: Uint8Array | number[]): any;

export function encrypt_vault_bytes(master_key: Uint8Array | number[], plaintext: Uint8Array | number[]): Uint8Array;

/**
 * The version of the core that this engine module was built from.
 */
export function engine_version(): string;

export function generate_qr_svg(payload: string): string;

export function generate_web_device_identity(): any;

export function generate_x25519_keypair(): any;

/**
 * Encodes the 256-bit account master key as a checksummed 24-word BIP-39 kit.
 */
export function master_key_to_recovery_phrase(master_key: Uint8Array | number[]): string;

export function materialize_pim_operation(operation: any, existing_projection?: string | null): string;

export function opaque_signin_finish(flow_id: string, password: Uint8Array | number[], opaque_server_message: Uint8Array | number[]): any;

export function opaque_signin_start(password: Uint8Array | number[]): any;

export function opaque_signup_finish(flow_id: string, password: Uint8Array | number[], opaque_server_message: Uint8Array | number[]): any;

export function opaque_signup_start(password: Uint8Array | number[]): any;

export function open_operation_envelope(envelope: any, space_key: Uint8Array | number[]): Uint8Array;

/**
 * Validates a 24-word BIP-39 kit and restores its exact account master key.
 */
export function recovery_phrase_to_master_key(phrase: string): Uint8Array;

export function seal_operation_envelope(space_id: string, stream_id: string, client_op_id: string, author_device_id: string, key_epoch: number, envelope_kind: string, plaintext: Uint8Array | number[], space_key: Uint8Array | number[], signing_private_key: Uint8Array | number[]): any;

export function unwrap_account_master_key(export_key: Uint8Array | number[], encrypted: Uint8Array | number[]): Uint8Array;

export function verify_operation_envelope(envelope: any, signing_public_key: Uint8Array | number[]): void;

export function wrap_account_master_key(export_key: Uint8Array | number[], master_key: Uint8Array | number[]): Uint8Array;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_webengine_free: (a: number, b: number) => void;
    readonly assign_pim_branch_graph: (a: number, b: number, c: any) => [number, number, number];
    readonly decrypt_group_key_from_peer: (a: any, b: number, c: number) => [number, number, number, number];
    readonly decrypt_payload: (a: any, b: number, c: number, d: number, e: number) => [number, number, number, number];
    readonly decrypt_vault_bytes: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly derive_account_recovery_keypair: (a: number, b: number) => [number, number, number];
    readonly encrypt_account_master_key_for_device: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly encrypt_group_key_for_peer: (a: number, b: number, c: number, d: number) => [number, number, number];
    readonly encrypt_payload: (a: any, b: number, c: number, d: number, e: number, f: number, g: number, h: number, i: number) => [number, number, number];
    readonly encrypt_vault_bytes: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly engine_version: () => [number, number];
    readonly generate_qr_svg: (a: number, b: number) => [number, number, number, number];
    readonly generate_web_device_identity: () => [number, number, number];
    readonly generate_x25519_keypair: () => [number, number, number];
    readonly master_key_to_recovery_phrase: (a: number, b: number) => [number, number, number, number];
    readonly materialize_pim_operation: (a: any, b: number, c: number) => [number, number, number, number];
    readonly opaque_signin_finish: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number];
    readonly opaque_signin_start: (a: number, b: number) => [number, number, number];
    readonly opaque_signup_finish: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number];
    readonly opaque_signup_start: (a: number, b: number) => [number, number, number];
    readonly open_operation_envelope: (a: any, b: number, c: number) => [number, number, number, number];
    readonly recovery_phrase_to_master_key: (a: number, b: number) => [number, number, number, number];
    readonly seal_operation_envelope: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number, i: number, j: number, k: number, l: number, m: number, n: number, o: number, p: number, q: number) => [number, number, number];
    readonly unwrap_account_master_key: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly verify_operation_envelope: (a: any, b: number, c: number) => [number, number];
    readonly webengine_close: (a: number) => any;
    readonly webengine_listItems: (a: number, b: number, c: number) => any;
    readonly webengine_open: (a: any, b: any) => any;
    readonly webengine_registerSpaceKey: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => any;
    readonly webengine_setAsideUnreadable: (a: any) => any;
    readonly webengine_spaceStatuses: (a: number) => any;
    readonly webengine_syncSpace: (a: number, b: number, c: number) => any;
    readonly webengine_upsertItem: (a: number, b: number, c: number, d: any, e: number, f: number) => any;
    readonly wrap_account_master_key: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly rust_sqlite_wasm_host_epoch_timestamp_in_ms: (a: number) => number;
    readonly rust_sqlite_wasm_host_sleep: (a: bigint, b: number) => void;
    readonly rust_sqlite_wasm_host_random: (a: number, b: number) => number;
    readonly rust_sqlite_wasm_abort: () => void;
    readonly rust_sqlite_wasm_assert_fail: (a: number, b: number, c: number, d: number) => void;
    readonly rust_sqlite_wasm_calloc: (a: number, b: number) => number;
    readonly rust_sqlite_wasm_malloc: (a: number) => number;
    readonly rust_sqlite_wasm_free: (a: number) => void;
    readonly rust_sqlite_wasm_getentropy: (a: number, b: number) => number;
    readonly rust_sqlite_wasm_host_fill_entropy: (a: number, b: number) => number;
    readonly rust_sqlite_wasm_host_localtime: (a: bigint, b: number) => number;
    readonly rust_sqlite_wasm_localtime: (a: number) => number;
    readonly rust_sqlite_wasm_realloc: (a: number, b: number) => number;
    readonly sqlite3_os_end: () => number;
    readonly sqlite3_os_init: () => number;
    readonly wasm_bindgen_ba9f48feb691d29d___convert__closures_____invoke___js_sys_42789337d83ad10b___Function_fn_wasm_bindgen_ba9f48feb691d29d___JsValue_____wasm_bindgen_ba9f48feb691d29d___sys__Undefined___js_sys_42789337d83ad10b___Function_fn_wasm_bindgen_ba9f48feb691d29d___JsValue_____wasm_bindgen_ba9f48feb691d29d___sys__Undefined_______true_: (a: number, b: number, c: any, d: any) => void;
    readonly wasm_bindgen_ba9f48feb691d29d___convert__closures_____invoke___wasm_bindgen_ba9f48feb691d29d___JsValue__core_d941ad8722425d2e___result__Result_____wasm_bindgen_ba9f48feb691d29d___JsError___true_: (a: number, b: number, c: any) => [number, number];
    readonly wasm_bindgen_ba9f48feb691d29d___convert__closures_____invoke_______true_: (a: number, b: number) => void;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_destroy_closure: (a: number, b: number) => void;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
