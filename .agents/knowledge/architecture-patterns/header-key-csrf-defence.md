---
module: apps/nexus-service
date: 2026-07-05
last_updated: 2026-12-05
problem_type: architecture_pattern
category: architecture-patterns
severity: medium
tags:
  - csrf
  - security
  - auth
  - origin-allowlist
  - header-key
  - session-cookie
  - dns-rebinding
  - remote-bind
applies_when:
  - changing Origin admission, browser session authentication, or CSRF defences for the Daemon API
  - considering adding a CSRF token framework to an API that supports header-key and cookie/session authentication
---

# Origin and Header-Key CSRF Defences — Keep Cookie Sessions Same-Origin

## Context

`apps/nexus-service` supports two browser access proofs: the `X-API-Key` header and a bootstrap-derived `nexus_session` cookie. The header-key model remains CSRF-resistant without a token framework because custom headers force a CORS preflight. The cookie model is different: `SameSite=Lax` does not block same-site cross-origin requests, and simple requests can reach write routes without a preflight.

The Origin gate therefore has two jobs. It must reject DNS rebinding, where the request's `Host` header is attacker-controlled, and it must keep cookie-authenticated writes on the exact service origin. Issue `I-000636` closed the DNS-rebinding path and the follow-on regression where session proof alone admitted a cross-origin write.

## Guidance

### Header-key requests

A state-changing request that authenticates only through `X-API-Key` does not need a separate CSRF token:

1. The request must carry the custom `X-API-Key` header.
2. A cross-origin page cannot set that header without a CORS preflight.
3. `writeCors` grants `Access-Control-Allow-Origin` only for configured allowlist origins; a non-allowlisted preflight receives no grant, so the browser withholds the real request.
4. A non-`OPTIONS` request with a non-allowlisted `Origin` is rejected by `checkOrigin` before route dispatch.

### Cookie/session requests

A valid `nexus_session` proves access, not origin ownership. For a non-allowlisted browser Origin, `checkOrigin` must require both:

- a valid bootstrap-derived session cookie; and
- an exact match between the parsed Origin and the service protocol plus the current request's `Host` header, including the port when present.

`Host` alone never establishes trust. Session proof alone never waives Origin matching. CORS controls whether a browser can read a response; it is not write authorization, because simple cross-origin requests can still reach the server.

This conjunction closes both normal-path attacks:

- **DNS rebinding:** a rebound host does not receive the host-only session cookie issued for the real service host, so the request lacks the independent access proof.
- **Same-site cross-origin write:** the cookie may be sent, but the Origin does not exactly match the current request's service origin, so the write is rejected before dispatch.

A separate CSRF token framework remains unnecessary while cookie sessions are restricted to the exact service origin. If a future feature needs cross-origin cookie-authenticated writes, add a CSRF defence scoped to those routes instead of weakening the Origin gate.

**The fingerprint endpoint** (`GET /v1/daemon/runtime/cert-fingerprint`) remains deliberately unauthenticated: the certificate fingerprint is a public trust anchor, not a secret. It carries no session, key, or path data.

## Why This Matters

The tempting shortcuts are both unsafe:

- Comparing `Origin` to the request's `Host` treats attacker-controlled input as proof and reopens DNS rebinding.
- Treating a valid session as sufficient Origin proof reopens same-site cross-origin writes, because `SameSite=Lax` and CORS do not block simple requests from reaching mutation routes.

The session is the independent proof; the exact same-origin check confines where that proof may be used. Keeping those responsibilities separate prevents a future compatibility fix from silently collapsing them.

## When to Apply

- Keep the no-extra-token non-goal for header-key requests and for cookie sessions that remain exact-origin only.
- Re-open the CSRF-token decision if cookie-authenticated cross-origin writes become a product requirement, or if a new browser threat bypasses both the preflight and exact-origin gates.
- Treat TOFU certificate pinning as a separate transport concern; see `self-signed-tls-listener-integration.md`.

## Examples

- **Sound:** a browser completes `/__bootstrap?token=…`, receives the host-only `nexus_session`, and sends same-origin writes with matching `Host` and `Origin`.
- **Rejected:** a request sends `Origin` equal to a spoofed `Host` but no valid session; DNS rebinding has no access proof.
- **Rejected:** a request sends a valid session but a different Origin authority or scheme; session proof does not authorize cross-origin writes.
- **Would re-open the decision:** a product requirement to accept cookie-authenticated writes from another origin; that needs an explicit CSRF design, not a broader `checkOrigin` exception.

## Source

- V1.92 Remote-Access Hardening and archived `daemon-runtime.md` §16.3 for the header-key preflight rationale.
- `I-000636` and commit `5c00f818e82e2359521b0aeb7c5d007ed05f2798` for the Host-only DNS-rebinding fix and the session-plus-same-origin conjunction.
- L2 review and QC tri-review for `i-000636-origin-trust`, which reproduced and rejected the session-only Origin exception.
