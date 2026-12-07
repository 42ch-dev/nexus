import assert from 'node:assert/strict';
import { test } from 'node:test';

import { spawnChecked } from './spawn.mjs';

const MISSING_BINARY = 'nexus-definitely-missing-binary-i000431';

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

test('a zero exit returns the result unchanged', () => {
  const result = spawnChecked(process.execPath, ['-e', 'process.stdout.write("ok")'], {
    encoding: 'utf8',
  });
  assert.equal(result.stdout, 'ok');
});
