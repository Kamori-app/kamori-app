import { decode, encode } from "@msgpack/msgpack";

const MSGPACK_CONTENT_TYPE = "application/msgpack";

/** Every request to the server is given up after this long, its body included. */
export const REQUEST_TIMEOUT_MS = 20_000;

/** The timers that end a request; tests replace them. */
export interface RequestTimers {
  setTimeout(callback: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

const browserTimers: RequestTimers = {
  setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
  clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
};

export interface MsgpackRequestOptions {
  headers?: Record<string, string>;
  credentials?: RequestCredentials;
  timers?: RequestTimers;
  /** How long this request may take, its body included: {@link REQUEST_TIMEOUT_MS} by default. */
  timeoutMs?: number;
}

/**
 * A refusal with its status. `code` and `request_id` are set only when the body
 * is Kamori's own error, so a proxy's answer is told apart from the server's.
 */
export class HttpStatusError extends Error {
  readonly code?: string;
  readonly request_id?: string;
  /** The seconds of the answer's `Retry-After`, when it gave a number. */
  retryAfter?: number;

  constructor(
    message: string,
    public readonly status: number,
    kamori?: { code: string; request_id: string },
  ) {
    super(message);
    this.name = "HttpStatusError";
    if (kamori) {
      this.code = kamori.code;
      this.request_id = kamori.request_id;
    }
  }
}

/** The server did not answer in the request's time, {@link REQUEST_TIMEOUT_MS} by default. It has no status. */
export class RequestTimeoutError extends Error {
  constructor(timeoutMs = REQUEST_TIMEOUT_MS) {
    super(`The server did not answer within ${Math.round(timeoutMs / 1000)} seconds.`);
    this.name = "RequestTimeoutError";
  }
}

/** The seconds of a `Retry-After` header, unless it is no number (a date is not read). */
const retryAfterOf = (response: Response): number | undefined => {
  const value = response.headers.get("retry-after")?.trim();
  if (!value || !/^\d+$/.test(value)) return undefined;
  return Number(value);
};

/** Whether `error` carries Kamori's error body: `code`, `message` and `request_id`. */
export const isKamoriError = (error: unknown): boolean => {
  if (!error || typeof error !== "object") return false;
  const { code, message, request_id } = error as Record<string, unknown>;
  return typeof code === "string" && typeof message === "string" && typeof request_id === "string";
};

/**
 * Turns a failed response into an error with the best message there is. Kamori
 * answers errors in MessagePack with all three fields; only that body is one.
 */
const statusError = async (response: Response): Promise<HttpStatusError> => {
  const fallback = `Request failed with status ${response.status}`;
  const contentType = response.headers.get("content-type") ?? "";
  try {
    if (contentType.includes(MSGPACK_CONTENT_TYPE)) {
      const payload = decode(new Uint8Array(await response.arrayBuffer()));
      if (isKamoriError(payload)) {
        const { code, message, request_id } = payload as Record<string, string>;
        return new HttpStatusError(message, response.status, { code, request_id });
      }
      const message = (payload as { message?: unknown } | null)?.message;
      return new HttpStatusError(typeof message === "string" ? message : fallback, response.status);
    }
    if (contentType.includes("application/json")) {
      const payload = (await response.json()) as { message?: unknown } | null;
      const message = payload?.message;
      return new HttpStatusError(typeof message === "string" ? message : fallback, response.status);
    }
    return new HttpStatusError((await response.text()) || fallback, response.status);
  } catch {
    // An unreadable body still has its status; a timeout is told by the caller.
    return new HttpStatusError(fallback, response.status);
  }
};

/** Sends one request and decodes its MessagePack answer, within its time ({@link REQUEST_TIMEOUT_MS}). */
const request = async <TResponse>(
  method: "GET" | "POST" | "DELETE",
  baseUrl: string,
  path: string,
  accessToken: string | null | undefined,
  options: MsgpackRequestOptions | undefined,
  body?: Uint8Array,
): Promise<TResponse> => {
  const headers: Record<string, string> = {
    ...(body ? { "Content-Type": MSGPACK_CONTENT_TYPE } : {}),
    Accept: MSGPACK_CONTENT_TYPE,
    ...(accessToken ? { Authorization: `Bearer ${accessToken}` } : {}),
    ...(options?.headers ?? {}),
  };
  const timers = options?.timers ?? browserTimers;
  const timeoutMs = options?.timeoutMs ?? REQUEST_TIMEOUT_MS;
  const controller = new AbortController();
  const timeout = new RequestTimeoutError(timeoutMs);
  const timer = timers.setTimeout(() => controller.abort(timeout), timeoutMs);
  try {
    const response = await fetch(`${baseUrl.replace(/\/$/, "")}${path}`, {
      method,
      headers,
      ...(options?.credentials ? { credentials: options.credentials } : {}),
      ...(body ? { body: body as BodyInit } : {}),
      signal: controller.signal,
    });
    if (!response.ok) {
      const error = await statusError(response);
      error.retryAfter = retryAfterOf(response);
      // The body of the refusal did not come in time.
      if (controller.signal.aborted) throw timeout;
      throw error;
    }
    return decode(new Uint8Array(await response.arrayBuffer())) as TResponse;
  } catch (error) {
    // Whatever the abort broke, the cause is the timeout.
    if (controller.signal.aborted) throw timeout;
    throw error;
  } finally {
    timers.clearTimeout(timer);
  }
};

/** Sends a MessagePack `POST` and decodes its MessagePack response. */
export const postMsgpack = <TRequest, TResponse>(
  baseUrl: string,
  path: string,
  payload: TRequest,
  accessToken?: string | null,
  options?: MsgpackRequestOptions,
): Promise<TResponse> => request("POST", baseUrl, path, accessToken, options, encode(payload));

/**
 * Sends bytes that are MessagePack already as a `POST`, and decodes the answer. A
 * request that is sent again with them carries exactly the same body.
 */
export const postMsgpackBytes = <TResponse>(
  baseUrl: string,
  path: string,
  body: Uint8Array,
  accessToken?: string | null,
  options?: MsgpackRequestOptions,
): Promise<TResponse> => request("POST", baseUrl, path, accessToken, options, body);

/** Sends a `GET` and decodes its MessagePack response. */
export const getMsgpack = <TResponse>(
  baseUrl: string,
  path: string,
  accessToken?: string | null,
  options?: MsgpackRequestOptions,
): Promise<TResponse> => request("GET", baseUrl, path, accessToken, options);

/** Sends an authenticated `DELETE` and decodes its MessagePack response. */
export const deleteMsgpack = <TResponse>(
  baseUrl: string,
  path: string,
  accessToken?: string | null,
  options?: MsgpackRequestOptions,
): Promise<TResponse> => request("DELETE", baseUrl, path, accessToken, options);
