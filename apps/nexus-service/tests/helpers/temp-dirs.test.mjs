import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import { captureTeardown, cleanupTempDirs, removeTempDirs, tempDir } from './temp-dirs.mjs';

const HELPER_URL = new URL('./temp-dirs.mjs', import.meta.url).href;

// Every test owns private TMPDIR roots and deletes them with rmSync directly, so
// the suite's own cleanup never depends on the helper under test. Root names
// avoid the nexus- prefix so a leftover is never mistaken for a helper leak.
function privateTmp(t, label) {
  const base = tmpdir();
  const prior = process.env.TMPDIR;
  const roots = [];
  const own = {
    make(suffix = label) {
      const root = mkdtempSync(join(base, `tempdirs-${suffix}-`));
      roots.push(root);
      return root;
    },
    enter(root) {
      process.env.TMPDIR = root;
      return root;
    },
    async restore() {
      if (prior === undefined) delete process.env.TMPDIR;
      else process.env.TMPDIR = prior;
      for (const root of roots) if (existsSync(root)) chmodSync(root, 0o700);

      // The helper's module state outlives one test, so a failure before a test's
      // own drain would leak tracked dirs or recorded teardown errors into the
      // next test. Neither step may block root deletion or mask the test's own
      // failure, so both report and continue.
      try {
        removeTempDirs();
      } catch (error) {
        console.error('regression teardown: temp-dir removal failed', error);
      }
      try {
        await cleanupTempDirs(async () => {});
      } catch (error) {
        console.error('regression teardown: recorded teardown errors could not be drained', error);
      }

      for (const root of roots) {
        if (existsSync(root)) rmSync(root, { recursive: true, force: true });
      }
    },
  };
  t.after(() => own.restore());
  return own;
}

// A non-writable root makes rmSync of its children fail, so failures can be
// injected per directory without touching the directories themselves.
function failingDirs(root) {
  chmodSync(root, 0o500);
  return () => chmodSync(root, 0o700);
}

// Root bypasses directory permission checks, so the chmod-based injection above
// removes the directories instead of failing; those cases cannot assert anything
// meaningful there and are skipped rather than silently weakened.
const PERMISSION_FAILURES_UNSUPPORTED =
  process.getuid?.() === 0
    ? 'root bypasses directory permissions, so chmod cannot inject an rmSync failure'
    : false;

function child(t, source) {
  const tmp = privateTmp(t, 'child');
  const root = tmp.enter(tmp.make());
  const env = { ...process.env, TMPDIR: root, PROBE_DIR: root };
  // Inherited test-worker context would make node:test expect a parent IPC channel.
  delete env.NODE_TEST_CONTEXT;
  // A hung child would otherwise surface as a killed signal and could be mistaken
  // for the expected failure, so the timeout is finite and callers assert signal/error.
  const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
    encoding: 'utf8',
    env,
    timeout: 10000,
  });
  return { root, result };
}

const ASSERTION_FAILURE_CHILD = `
import assert from 'node:assert/strict';
import { existsSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { cleanupTempDirs, tempDir } from ${JSON.stringify(HELPER_URL)};

const dir = tempDir('nexus-tempdirs-child-fail-');
writeFileSync(join(process.env.PROBE_DIR, 'dir'), dir);
after(() => cleanupTempDirs(async () => {}));
// Registered second, so it reads the state the cleanup hook just left behind.
after(() => writeFileSync(join(process.env.PROBE_DIR, 'after-hook'), existsSync(dir) ? 'present' : 'gone'));
test('a failing assertion', () => { assert.equal(1, 2); });
`;

const EXPLICIT_EXIT_CHILD = `
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tempDir } from ${JSON.stringify(HELPER_URL)};

const dir = tempDir('nexus-tempdirs-child-exit-');
writeFileSync(join(process.env.PROBE_DIR, 'dir'), dir);
process.exit(0);
`;

test('tempDir creates a directory that removeTempDirs deletes', (t) => {
  const tmp = privateTmp(t, 'normal');
  tmp.enter(tmp.make());

  const dir = tempDir('nexus-tempdirs-normal-');
  assert.equal(existsSync(dir), true);
  assert.ok(dir.startsWith(process.env.TMPDIR), `expected ${dir} under ${process.env.TMPDIR}`);

  removeTempDirs();
  assert.equal(existsSync(dir), false);
});

test('removeTempDirs is idempotent, including with nothing tracked', (t) => {
  const tmp = privateTmp(t, 'idempotent');
  tmp.enter(tmp.make());

  const first = tempDir('nexus-tempdirs-idem-');
  removeTempDirs();
  assert.equal(existsSync(first), false);
  removeTempDirs();

  const second = tempDir('nexus-tempdirs-idem-');
  removeTempDirs();
  removeTempDirs();
  assert.equal(existsSync(second), false);
});

test(
  'a single removal failure is rethrown unchanged and only confirmed removals unregister',
  { skip: PERMISSION_FAILURES_UNSUPPORTED },
  (t) => {
  const tmp = privateTmp(t, 'single');
  const brokenRoot = tmp.make('single-broken');
  tmp.enter(brokenRoot);
  const broken = tempDir('nexus-tempdirs-broken-');

  tmp.enter(tmp.make('single-healthy'));
  const healthy = tempDir('nexus-tempdirs-healthy-');

  const heal = failingDirs(brokenRoot);
  let thrown;
  try {
    removeTempDirs();
  } catch (error) {
    thrown = error;
  }
  assert.ok(thrown instanceof Error);
  assert.equal(thrown instanceof AggregateError, false);
  assert.equal(existsSync(healthy), false);
  assert.equal(existsSync(broken), true);

  // The failed directory stayed registered, so the next attempt still removes it.
  heal();
  removeTempDirs();
  assert.equal(existsSync(broken), false);
});

test(
  'every tracked directory is attempted before the failures are aggregated',
  { skip: PERMISSION_FAILURES_UNSUPPORTED },
  (t) => {
  const tmp = privateTmp(t, 'attempt-all');
  const root = tmp.enter(tmp.make());
  const dirs = [0, 1, 2].map((index) => tempDir(`nexus-tempdirs-attempt-${index}-`));

  const heal = failingDirs(root);
  let thrown;
  try {
    removeTempDirs();
  } catch (error) {
    thrown = error;
  }
  assert.ok(thrown instanceof AggregateError);
  assert.equal(thrown.message, 'temp-dir cleanup failed');
  assert.equal(thrown.errors.length, dirs.length);
  for (const dir of dirs) assert.equal(existsSync(dir), true);

  heal();
  removeTempDirs();
  for (const dir of dirs) assert.equal(existsSync(dir), false);
});

test('captureTeardown records and rethrows a falsy rejection unchanged', async (t) => {
  const tmp = privateTmp(t, 'falsy');
  tmp.enter(tmp.make());

  await assert.rejects(
    captureTeardown(() => Promise.reject(false)),
    (reason) => reason === false,
  );
  await assert.rejects(
    captureTeardown(() => Promise.reject(undefined)),
    (reason) => reason === undefined,
  );

  // Drain the recorded rejections so they cannot surface in a later test's report.
  await cleanupTempDirs(async () => {});
});

test('a teardown failure is rethrown unchanged when removal succeeds', async (t) => {
  const tmp = privateTmp(t, 'teardown-only');
  tmp.enter(tmp.make());

  const sentinel = new Error('suite teardown failed');
  await assert.rejects(
    cleanupTempDirs(async () => {
      throw sentinel;
    }),
    (error) => error === sentinel,
  );
});

test(
  'a cleanup failure is rethrown unchanged when teardown succeeds',
  { skip: PERMISSION_FAILURES_UNSUPPORTED },
  async (t) => {
  const tmp = privateTmp(t, 'cleanup-only');
  const root = tmp.enter(tmp.make());
  tempDir('nexus-tempdirs-cleanup-only-');

  const heal = failingDirs(root);
  let thrown;
  try {
    await cleanupTempDirs(async () => {});
  } catch (error) {
    thrown = error;
  }
  assert.ok(thrown instanceof Error);
  assert.equal(thrown instanceof AggregateError, false);
  assert.equal(thrown.code, 'EACCES');

  heal();
  removeTempDirs();
});

test(
  'recorded, direct and cleanup failures aggregate in that order',
  { skip: PERMISSION_FAILURES_UNSUPPORTED },
  async (t) => {
  const tmp = privateTmp(t, 'dual');
  const root = tmp.enter(tmp.make());
  tempDir('nexus-tempdirs-dual-');

  const recordedFirst = new Error('suite one failed');
  const recordedSecond = false;
  await assert.rejects(
    captureTeardown(async () => {
      throw recordedFirst;
    }),
    (error) => error === recordedFirst,
  );
  await assert.rejects(
    captureTeardown(async () => {
      throw recordedSecond;
    }),
    (reason) => reason === recordedSecond,
  );

  const direct = new Error('file teardown failed');
  const heal = failingDirs(root);
  let thrown;
  try {
    await cleanupTempDirs(async () => {
      throw direct;
    });
  } catch (error) {
    thrown = error;
  }
  assert.ok(thrown instanceof AggregateError);
  assert.equal(thrown.message, 'teardown and temp-dir cleanup failed');
  assert.equal(thrown.errors.length, 4);
  assert.equal(thrown.errors[0], recordedFirst);
  assert.equal(thrown.errors[1], recordedSecond);
  assert.equal(thrown.errors[2], direct);
  assert.equal(thrown.errors[3] instanceof AggregateError, false);
  assert.equal(thrown.errors[3].code, 'EACCES');

  heal();
  removeTempDirs();
});

test('a failing suite still removes its temp dir through the file after hook', (t) => {
  const { root, result } = child(t, ASSERTION_FAILURE_CHILD);

  assert.equal(result.error, undefined);
  assert.equal(result.signal, null);
  assert.notEqual(result.status, 0, `expected a failing suite, stdout: ${result.stdout}`);
  const dir = readFileSync(join(root, 'dir'), 'utf8');
  assert.equal(existsSync(dir), false);
  assert.equal(readFileSync(join(root, 'after-hook'), 'utf8'), 'gone');
});

test('an explicit process.exit still removes tracked temp dirs through the exit listener', (t) => {
  const { root, result } = child(t, EXPLICIT_EXIT_CHILD);

  assert.equal(result.error, undefined);
  assert.equal(result.signal, null);
  assert.equal(result.status, 0, result.stderr);
  const dir = readFileSync(join(root, 'dir'), 'utf8');
  assert.equal(existsSync(dir), false);
});
