import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { resolveNativeCommand } from '../../../../scripts/native-bins.mjs';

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
  const resolved = resolveNativeCommand(command, args);
  return assertSpawnSucceeded(spawnSync(resolved.command, resolved.args, options), resolved.command, resolved.args, label);
}

/**
 * Assert a `spawnSync` result succeeded, naming the command and the real cause
 * when it did not.
 *
 * `status` alone is not the verdict. A spawn failure or a timeout sets `error`,
 * which can arrive with `status: null`, with `status: 0` when descendants keep
 * the stdio pipes open, and with the exit code the child actually reached.
 * Signal termination sets `signal` and leaves `status` null. Every cause that
 * is present is reported independently — `error.code`, `signal SIG…`, and a
 * nonzero exit — followed by the captured stdout/stderr. A plain nonzero exit
 * keeps the command, its code and the captured output.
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
    assert.fail(`${prefix} failed: ${cause}${capturedOutput(result)}`);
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
