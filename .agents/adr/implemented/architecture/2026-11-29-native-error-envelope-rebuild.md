# ADR: Native error envelopes are rebuilt, not spread

Status: implemented — `parseNativeCoreError` rebuilds a provider envelope from `code`, `message` and optional `details` whenever `http_status` is invalid; no object-spread path remains.
Date: 2026-11-29
Scope: packages/nexus-native wire-error boundary

## Problem

A native rejection can arrive as an `Error` instance whose `message` is an own but non-enumerable property. `parseNativeCoreError` accepts that object; when its `http_status` is outside 400–599 the envelope must lose the status while keeping the message and details, so the service mapper falls back to the code's mapped status instead of emitting a bogus or success status. Object spread copies only own enumerable properties: `{ ...error }` yields an envelope with no `message`, silently dropping the only human-readable part of the rejection while still typechecking.

## Decision

`validateEnvelope` builds the sanitized envelope explicitly from `code`, `message` and, when present, `details`. It never spreads or mutates the provider-supplied object.

## Alternatives considered

- **Object spread** (`{ ...envelope, http_status: undefined }`): loses a non-enumerable `message` and carries unrelated enumerable properties into the wire type.
- **Mutate the provider object** (delete `http_status`): keeps the message but rewrites an object the caller owns and leaves unknown fields in place.
- **Reject the whole envelope when the status is invalid**: turns a status defect into a lost error, so the caller sees no code or message at all.

## Consequences

The rebuild lists the wire fields it keeps: a new required `CoreError` field fails typecheck at the literal until it is added, while a new optional field stays dropped until the same line is updated. The invalid-status branch is pinned by `apps/nexus-service/tests/provider-operations-http.test.mjs`: an invalid `http_status` falls back to the mapped status, a success status on an error reply is ignored, and an `Error`-shaped rejection keeps its message through the rebuild.
