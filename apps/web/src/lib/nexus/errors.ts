/**
 * Client-side error model for the Nexus local Web UI.
 *
 * This is an **app-side** error abstraction — NOT a wire DTO duplicate. The
 * shared Daemon API `ErrorResponse` schema (landed by Track B / plan P0 in
 * V1.64, residual F-E1) models the daemon's **inner** error detail as
 * `{ code, message, details? }`. The local HTTP service (`apps/nexus-service`)
 * **wraps** that detail in an envelope `{ success: false, error: ErrorResponse }`
 * (see `ApiErrorBody` / `toErrorBody` in `apps/nexus-service/src/errors.ts`).
 * `BrowserClient.fromBody` unwraps `body.error` defensively so the stable
 * `code` + actionable `message` reach the UI instead of a generic
 * `http_<status>` fallback.
 */
export interface NexusErrorBody {
  /** Stable machine-readable error code (e.g. `not_found`, `validation_failed`). */
  code: string;
  /** Human-readable message, surfaced in toasts. */
  message: string;
  /** Optional structured details. */
  details?: unknown;
}

/**
 * Transport-failure sub-classification (V1.129 P0 — profile-create-reliability).
 *
 * `BrowserClient.request()` inspects the `fetch` throw + response and tags the
 * thrown {@link NexusClientError} with the matching kind so the dialog (and the
 * P1 app-wide sweep) can branch honestly per kind. The classifier is best-effort:
 * the browser deliberately hides precise certificate / network reasons from JS,
 * so `tls` falls open to `network` rather than over-claiming a cert rejection.
 *
 * The instance-field shape (vs a discriminated union of subclasses) was locked
 * by Seat 2 — see the v1.129 `profile-create-reliability` record (local).
 * § Interfaces.
 *
 * Ordering of classification is also locked (spec § Classification algorithm):
 * `daemon_down` → `http_fallback` → `tls` (best-effort) → `timeout` → `network` → `unknown`.
 */
export type TransportErrorKind =
  /** TCP refuse, DNS failure, offline, or undifferentiated fetch throw. */
  | 'network'
  | 'tls'
  /** Explicit abort / timeout (AbortError, AbortSignal.timeout). */
  | 'timeout'
  | 'http_fallback'
  /** Local-mode daemon is not running (browser-tab client with empty `baseUrl`). */
  | 'daemon_down'
  /** No classifier matched; recovery copy stays generic. */
  | 'unknown';

/**
 * Error thrown by {@link NexusClient} implementations for non-2xx responses or
 * transport failures. Carries the HTTP status and, when the daemon provided a
 * parseable error body, the stable `code` + `message` from the shared
 * ErrorResponse shape.
 *
 * For transport-class failures (`status === 0`), `kind` carries the
 * {@link TransportErrorKind} sub-classification so callers can surface an
 * honest per-kind message + CTA instead of the legacy multi-cause blob.
 */
export class NexusClientError extends Error {
  readonly status: number;
  readonly code: string;
  readonly details: unknown;
  readonly kind?: TransportErrorKind;

  constructor(
    status: number,
    code: string,
    message: string,
    details?: unknown,
    kind?: TransportErrorKind,
  ) {
    super(message);
    this.name = 'NexusClientError';
    this.status = status;
    this.code = code;
    this.details = details;
    this.kind = kind;
  }

  static isOrchestrationEngineUnavailable(error: unknown): boolean {
    return (
      error instanceof NexusClientError
      && error.status === 503
      && (error.code === 'service_unavailable'
        || error.message.toLowerCase().includes('engine not available'))
    );
  }

  static fromBody(status: number, body: unknown): NexusClientError {
    //   { success: false, error: { code, message, details?, request_id? } }
    // (see `toErrorBody` in
    // apps/nexus-service/src/errors.ts). Some orchestration
    // handlers still emit ad-hoc (StatusCode, String) bodies
    // (R-V164-FE1-ORCH deferral); the top-level fallback keeps those working.
    const parsed = (body ?? {}) as Partial<NexusErrorBody>;
    const inner =
      (parsed as { error?: Partial<NexusErrorBody> }).error ?? parsed;
    return new NexusClientError(
      status,
      inner.code ?? parsed.code ?? `http_${status}`,
      inner.message ?? parsed.message ?? `Request failed with status ${status}`,
      inner.details ?? parsed.details,
    );
  }
}

/** @see NexusClientError.isOrchestrationEngineUnavailable */
export function isOrchestrationEngineUnavailable(error: unknown): boolean {
  return NexusClientError.isOrchestrationEngineUnavailable(error);
}

/**
 * Window events bridging the transport boundary to the app-level access
 * recovery surface (access spec §6.1). `BrowserClient` dispatches
 * {@link UNAUTHORIZED_EVENT} on any 401; accepting an API key dispatches
 * {@link AUTHORIZED_EVENT} so the client provider rebuilds with that key.
 */
export const UNAUTHORIZED_EVENT = 'nexus:unauthorized';
export const AUTHORIZED_EVENT = 'nexus:authorized';
