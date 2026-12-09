import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const dirs = new Set();

/** One ephemeral directory under the ambient `TMPDIR`, tracked for removal at file teardown. */
export function tempDir(prefix) {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  dirs.add(dir);
  return dir;
}

/** Remove every tracked directory. Synchronous so the `exit` fallback can run it. */
export function removeTempDirs() {
  for (const dir of [...dirs]) {
    dirs.delete(dir);
    rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * Run `teardown`, then always remove the tracked directories.
 * Teardown-only failure is rethrown unchanged, cleanup-only failure propagates,
 * and both failures surface as an AggregateError with the teardown error first.
 */
export async function cleanupTempDirs(teardown) {
  let teardownError;
  try {
    await teardown();
  } catch (error) {
    teardownError = error;
  }
  try {
    removeTempDirs();
  } catch (error) {
    if (teardownError) throw new AggregateError([teardownError, error], 'teardown and temp-dir cleanup both failed');
    throw error;
  }
  if (teardownError) throw teardownError;
}

process.once('exit', removeTempDirs);
