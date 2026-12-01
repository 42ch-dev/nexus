import assert from 'node:assert/strict';

/**
 * The source slice between two anchors of `scripts/proof-browser.mjs`,
 * asserted present so a renamed anchor fails as a broken proof rather than as
 * a silently skipped check.
 */
export function sliceBetween(source, startMarker, endMarker) {
  const start = source.indexOf(startMarker);
  assert.ok(start >= 0, `proof-browser.mjs is missing anchor: ${startMarker}`);
  const end = source.indexOf(endMarker, start + startMarker.length);
  assert.ok(end > start, `proof-browser.mjs is missing anchor: ${endMarker}`);
  return source.slice(start, end);
}

/** Resolve once the child's output contains `text`, reject after `timeoutMs`. */
export function waitForChildOutput(child, text, timeoutMs = 5_000) {
  return new Promise((resolve, reject) => {
    const deadline = Date.now() + timeoutMs;
    const poll = () => {
      if (String(child.output()).includes(text)) return resolve();
      if (Date.now() > deadline) return reject(new Error(`child output never contained: ${text}`));
      setTimeout(poll, 20);
    };
    poll();
  });
}
