import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const dirs = new Set();
const teardownErrors = [];

/** One ephemeral directory under the ambient `TMPDIR`, tracked for removal at file teardown. */
export function tempDir(prefix) {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  dirs.add(dir);
  return dir;
}

/**
 * Remove every tracked directory, attempting all of them even when one fails.
 * Unregister only confirmed removals; a single failure is rethrown as-is and
 * several become one AggregateError.
 */
export function removeTempDirs() {
  const failures = [];
  for (const dir of [...dirs]) {
    try {
      rmSync(dir, { recursive: true, force: true });
      dirs.delete(dir);
    } catch (error) {
      failures.push(error);
    }
  }
  if (failures.length === 1) throw failures[0];
  if (failures.length > 1) throw new AggregateError(failures, 'temp-dir cleanup failed');
}

/**
 * Run one suite teardown, record any rejection for the later file-level report,
 * and rethrow it unchanged so the describe hook keeps its own failure semantics.
 * A separate flag is required because a rejection may carry a falsy reason.
 */
export async function captureTeardown(teardown) {
  let failed = false;
  let failure;
  try {
    await teardown();
  } catch (error) {
    failed = true;
    failure = error;
  }
  if (!failed) return;
  teardownErrors.push(failure);
  throw failure;
}

/**
 * File-level teardown: run `teardown`, then always attempt removal.
 * Recorded suite failures lead; a direct teardown failure is rethrown unchanged
 * when removal succeeds, and joins the recorded failures plus the cleanup error
 * in one AggregateError when removal fails.
 */
export async function cleanupTempDirs(teardown) {
  let directFailed = false;
  let directFailure;
  try {
    await teardown();
  } catch (error) {
    directFailed = true;
    directFailure = error;
  }

  let cleanupFailed = false;
  let cleanupFailure;
  try {
    removeTempDirs();
  } catch (error) {
    cleanupFailed = true;
    cleanupFailure = error;
  }

  const recorded = teardownErrors.splice(0);
  if (cleanupFailed) {
    if (recorded.length === 0 && !directFailed) throw cleanupFailure;
    const errors = [...recorded];
    if (directFailed) errors.push(directFailure);
    errors.push(cleanupFailure);
    throw new AggregateError(errors, 'teardown and temp-dir cleanup failed');
  }
  if (directFailed) throw directFailure;
}

process.once('exit', () => {
  try {
    removeTempDirs();
  } catch (error) {
    console.error(
      'temp-dir cleanup failed on exit',
      teardownErrors.length > 0
        ? new AggregateError([...teardownErrors, error], 'test teardown and temp-dir cleanup failed')
        : error,
    );
  }
});
