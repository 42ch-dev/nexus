/**
 * Apply `patch` to `process.env` and return an idempotent restorer that puts every
 * touched key back to its exact prior value, or back to absent when it had none.
 * An `undefined` patch value deletes the key.
 */
export function setEnv(patch) {
  const keys = Object.keys(patch);
  const snapshot = keys.map((key) => ({
    key,
    had: Object.prototype.hasOwnProperty.call(process.env, key),
    priorValue: process.env[key],
  }));
  for (const key of keys) {
    const value = patch[key];
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  let restored = false;
  return () => {
    if (restored) return;
    restored = true;
    for (const { key, had, priorValue } of snapshot) {
      if (had) process.env[key] = priorValue;
      else delete process.env[key];
    }
  };
}
