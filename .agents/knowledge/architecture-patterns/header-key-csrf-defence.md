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

# Origin and Header-Key CSRF Defences — Keep Both Access Proofs Same-Origin

## Context

`apps/nexus-service` supports two browser access proofs: the `X-API-Key` header and a bootstrap-derived `nexus_session` cookie. The header-key model remains CSRF-resistant without a token framework because custom headers force a CORS preflight. The cookie model is different: `SameSite=Lax` does not block same-site cross-origin requests, and simple requests can reach write routes without a preflight.

The Origin gate therefore has two jobs. It must reject DNS rebinding, where the request's `Host` header is attacker-controlled, and it must keep browser writes on the exact service origin while still accepting either access proof. Issue `I-000636` closed the DNS-rebinding path, the follow-on regression where session proof alone admitted a cross-origin write, and the PR #837 recovery regression where an Origin gate that accepted only session proof blocked same-origin writes after a session expired and the client recovered with an API key.

## Guidance

### Header-key requests

A state-changing request that authenticates only through `X-API-Key` does not need a separate CSRF token:

1. The request must carry the custom `X-API-Key` header.
2. A cross-origin page cannot set that header without a CORS preflight.
3. `writeCors` grants `Access-Control-Allow-Origin` only for configured allowlist origins; a non-allowlisted preflight receives no grant, so the browser withholds the real request.
4. A non-`OPTIONS` request with a non-allowlisted `Origin` reaches a route only when it is exactly same-origin and carries a valid access proof; any cross-origin request is rejected by `checkOrigin` before route dispatch, whatever its key.

### Cookie/session and header-key requests

A valid `nexus_session` or `X-API-Key` proves access, not origin ownership. For a non-allowlisted browser Origin, `checkOrigin` must require both:

- an independent access proof: a valid bootstrap-derived session cookie or a valid `X-API-Key`; and
- an exact match between the parsed Origin and the service protocol plus the current request's `Host` header, including the port when present.

`Host` alone never establishes trust. Access proof alone never waives Origin matching. CORS controls whether a browser can read a response; it is not write authorization, because simple cross-origin requests can still reach the server.

The conjunction also covers recovery. After the session expires, the client's API key is the access proof, and the same exact-origin match keeps recovered-key writes confined. Checking Origin before `checkApiKey` is therefore safe only because the Origin gate consults the key header itself.

This conjunction closes the normal-path attacks:

- **DNS rebinding:** a rebound host receives neither the host-only session cookie issued for the real service host nor a header it can set without a preflight, so the request lacks the independent access proof.
- **Same-site cross-origin write:** the cookie may be sent, but the Origin does not exactly match the current request's service origin, so the write is rejected before dispatch.
- **Cross-origin key-bearing write:** the key is valid, but the Origin does not match, so the write is rejected before dispatch.

A separate CSRF token framework remains unnecessary while both access proofs are restricted to the exact service origin. If a future feature needs cross-origin cookie-authenticated or key-authenticated writes, add a CSRF defence scoped to those routes instead of weakening the Origin gate.

**The fingerprint endpoint** (`GET /v1/daemon/runtime/cert-fingerprint`) remains deliberately unauthenticated: the certificate fingerprint is a public trust anchor, not a secret. It carries no session, key, or path data.

## Why This Matters

The tempting shortcuts are both unsafe:

- Comparing `Origin` to the request's `Host` treats attacker-controlled input as proof and reopens DNS rebinding.
- Treating a valid session or a valid API key as sufficient Origin proof reopens same-site cross-origin writes, because `SameSite=Lax` and CORS do not block simple requests from reaching mutation routes.

The access proof is independent of origin; the exact same-origin check confines where that proof may be used. Keeping those responsibilities separate prevents a future compatibility fix from silently collapsing them — including the reverse failure where the Origin gate accepts only one proof kind and blocks the other's legitimate same-origin writes.

## When to Apply

- Keep the no-extra-token non-goal for header-key requests and cookie sessions while both proof types remain confined to exact-origin on the non-allowlist path.
- Re-open the CSRF-token decision if cookie-authenticated cross-origin writes become a product requirement, or if a new browser threat bypasses both the preflight and exact-origin gates.
- Treat TOFU certificate pinning as a separate transport concern; see `self-signed-tls-listener-integration.md`.

## Examples

- **Sound:** a browser completes `/__bootstrap?token=…`, receives the host-only `nexus_session`, and sends same-origin writes with matching `Host` and `Origin`.
- **Sound:** the session has expired, so the client sends a same-origin write with its recovered `X-API-Key`; the key proves access and the exact match confines it.
- **Rejected:** a request sends `Origin` equal to a spoofed `Host` but no valid session; DNS rebinding has no access proof.
- **Rejected:** a request sends a valid session but a different Origin authority or scheme; session proof does not authorize cross-origin writes.
- **Rejected:** a request sends a valid `X-API-Key` but a different Origin authority; the key proves access, not origin.
- **Would re-open the decision:** a product requirement to accept cookie- or key-authenticated writes from another origin; that needs an explicit CSRF design, not a broader `checkOrigin` exception.

## Source

- V1.92 Remote-Access Hardening and archived `daemon-runtime.md` §16.3 for the header-key preflight rationale.
- `I-000636` and commit `5c00f818e82e2359521b0aeb7c5d007ed05f2798` for the Host-only DNS-rebinding fix and the session-plus-same-origin conjunction.
- PR #837 Greptile P1 (`Recovery leaves writes blocked`) for extending the conjunction to the recovered `X-API-Key` proof.
- L2 review and QC tri-review for `i-000636-origin-trust`, which reproduced and rejected the session-only Origin exception.
