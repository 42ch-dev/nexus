import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';

/**
 * Run a child process and assert it exited 0.
 *
 * `status === null` means the child never reached an exit code (ENOENT,
 * EACCES, a signal), so the failure reports the command and the OS cause
 * (`error.code`) plus the signal that ended it — a timeout is `ETIMEDOUT`
 * killed by its signal. A nonzero exit keeps the command, its code and the
 * captured stdout/stderr.
 *
 * @param {string} command
 * @param {string[]} [args]
 * @param {import('node:child_process').SpawnSyncOptions} [options]
 * @param {string} [label] Context prepended to the command on failure.
 */
export function spawnChecked(command, args = [], options = {}, label = '') {
  const result = spawnSync(command, args, options);
  const commandLine = [command, ...args].join(' ');
  const prefix = label ? `${label} (${commandLine})` : commandLine;
  if (result.status === null) {
    const signal = result.error?.signal ?? result.signal;
    const parts = [result.error?.code, signal ? `signal ${signal}` : ''].filter(Boolean);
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
