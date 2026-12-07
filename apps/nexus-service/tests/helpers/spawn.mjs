import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';

/**
 * Run a child process and assert it succeeded.
 *
 * Delegates the verdict to {@link assertSpawnSucceeded} so an injected result
 * can exercise the failure shapes without spawning anything.
 *
 * @param {string} command
 * @param {string[]} [args]
 * @param {import('node:child_process').SpawnSyncOptions} [options]
 * @param {string} [label] Context prepended to the command on failure.
 */
export function spawnChecked(command, args = [], options = {}, label = '') {
  return assertSpawnSucceeded(spawnSync(command, args, options), command, args, label);
}

/**
 * Assert a `spawnSync` result succeeded, naming the command and the real cause
 * when it did not.
 *
 * `status` alone is not the verdict: the sync runner reports
 * `error: ETIMEDOUT` with `status: 0` when descendants keep the stdio pipes
 * open, and a nonzero exit can arrive together with an `error`. Both are
 * failures here. A null status (ENOENT, EACCES, a signal) reports
 * `error.code` plus the signal that ended the child — a timeout is `ETIMEDOUT`
 * killed by its signal. A plain nonzero exit keeps the command, its code and
 * the captured stdout/stderr.
 *
 * @param {import('node:child_process').SpawnSyncReturns<*>} result
 * @param {string} command
 * @param {string[]} [args]
 * @param {string} [label]
 */
export function assertSpawnSucceeded(result, command, args = [], label = '') {
  const commandLine = [command, ...args].join(' ');
  const prefix = label ? `${label} (${commandLine})` : commandLine;
  if (result.error || result.status === null) {
    const signal = result.error?.signal ?? result.signal;
    const parts = [
      result.error?.code,
      signal ? `signal ${signal}` : '',
      result.status !== null && result.status !== 0 ? `exit ${result.status}` : '',
    ].filter(Boolean);
    const cause = parts.length > 0 ? parts.join(', ') : (result.error?.message ?? 'no exit status');
    assert.fail(`${prefix} failed to spawn: ${cause}${capturedOutput(result)}`);
  }
  assert.equal(result.status, 0, `${prefix} exited ${result.status}${capturedOutput(result)}`);
  return result;
}

function capturedOutput({ stdout, stderr }) {
  const text = [stdout, stderr]
    .map((stream) => stream?.toString().trim())
    .filter(Boolean)
    .join('\n');
  return text ? `\n${text}` : '';
}
