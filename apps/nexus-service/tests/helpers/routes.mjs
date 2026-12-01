import assert from 'node:assert/strict';

/**
 * The `DOMAIN_ROUTES` entry a path mounts on, asserted present.
 *
 * These suites read the compiled route table instead of issuing a request when
 * they only need the mounting contract (tier, family, method), so the lookup
 * lives here once.
 */
export function routeFor(routes, method, path) {
  const route = routes.DOMAIN_ROUTES.find(
    (candidate) => candidate.method === method && candidate.pattern.test(path),
  );
  assert.ok(route, `${method} ${path} is not mounted`);
  return route;
}
