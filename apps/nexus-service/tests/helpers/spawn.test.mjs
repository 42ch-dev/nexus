import assert from 'node:assert/strict';
import { test } from 'node:test';

import { assertSpawnSucceeded, spawnChecked } from './spawn.mjs';

const MISSING_BINARY = 'nexus-definitely-missing-binary-i000431';

function spawnResult(overrides) {
  return { status: 0, signal: null, stdout: null, stderr: null, error: null, ...overrides };
}

function failureMessage(run) {
  try {
    run();
  } catch (error) {
    assert.ok(error instanceof assert.AssertionError, `expected an assertion failure, got ${error}`);
    return error.message;
  }
  assert.fail('expected the spawn assertion to fail');
}

test('a missing binary reports the OS cause instead of a null status comparison', () => {
  const message = failureMessage(() => spawnChecked(MISSING_BINARY, ['--probe'], { encoding: 'utf8' }));

  assert.match(message, new RegExp(MISSING_BINARY));
  assert.match(message, /ENOENT/);
  // The bare status comparison this helper replaces only reports `null !== 0`.
  assert.doesNotMatch(message, /null !== 0/);
});

test('a nonzero exit reports the command, the code and the captured output', () => {
  const message = failureMessage(() =>
    spawnChecked(process.execPath, ['-e', 'process.stderr.write("seed exploded"); process.exit(7)'], {
      encoding: 'utf8',
    }),
  );

  const [commandLine, firstOutputLine] = message.split('\n');
  assert.ok(commandLine.includes(process.execPath), `expected the command in: ${commandLine}`);
  assert.match(commandLine, / exited 7$/);
  // The same text sits inside the `-e` argument, so only the captured output
  // section proves the helper reported stderr (line 0 is the command).
  assert.equal(firstOutputLine, 'seed exploded');
});

test('a timeout reports ETIMEDOUT and the signal that killed the child', () => {
  const message = failureMessage(() =>
    spawnChecked(process.execPath, ['-e', 'setTimeout(() => {}, 10_000)'], {
      encoding: 'utf8',
      timeout: 200,
      killSignal: 'SIGKILL',
    }),
  );

  assert.match(message, /ETIMEDOUT/);
  // The kill signal is the actionable cause; it must not be dropped for the code.
  assert.match(message, /signal SIGKILL/);
});

test('a runner error with a zero status is a failure', () => {
  // Node's sync runner can report ETIMEDOUT with status 0 when descendants
  // keep the stdio pipes open; a status-only check would call that a success.
  const error = Object.assign(new Error('spawnSync node ETIMEDOUT'), { code: 'ETIMEDOUT' });
  const message = failureMessage(() =>
    assertSpawnSucceeded(spawnResult({ error, stdout: 'partial' }), 'node', ['runner.js'], 'runner'),
  );

  assert.match(message, /^runner \(node runner\.js\) failed: ETIMEDOUT$/m);
  assert.match(message, /\npartial$/);
});

test('a timeout that kept the exit code reports both causes and the output', () => {
  // Child exited 3, but descendants held the pipes, so the runner still timed out.
  const error = Object.assign(new Error('spawnSync node ETIMEDOUT'), { code: 'ETIMEDOUT' });
  const message = failureMessage(() =>
    assertSpawnSucceeded(
      spawnResult({ status: 3, error, stdout: 'out\n', stderr: 'err\n' }),
      'node',
      ['runner.js'],
    ),
  );

  assert.match(message, /^node runner\.js failed: ETIMEDOUT, exit 3$/m);
  assert.match(message, /\nout\nerr$/);
});

test('a signal-killed child reports the signal and the captured output', () => {
  // Node's real signal shape: no error, no exit code, only the terminating signal.
  const message = failureMessage(() =>
    assertSpawnSucceeded(
      spawnResult({ status: null, signal: 'SIGTERM', stdout: 'out\n', stderr: 'err\n' }),
      'node',
      ['runner.js'],
    ),
  );

  assert.match(message, /^node runner\.js failed: signal SIGTERM$/m);
  assert.match(message, /\nout\nerr$/);
});

test('a zero exit returns the result unchanged', () => {
  const result = spawnChecked(process.execPath, ['-e', 'process.stdout.write("ok")'], {
    encoding: 'utf8',
  });
  assert.equal(result.stdout, 'ok');
});
