import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import { captureTeardown, cleanupTempDirs, removeTempDirs, tempDir } from './temp-dirs.mjs';

const HELPER_URL = new URL('./temp-dirs.mjs', import.meta.url).href;

// `os.tmpdir()` reads TEMP on Windows and TMPDIR elsewhere, so the fixture
// redirects the one key the platform actually consults.
const TMPDIR_ENV = process.platform === 'win32' ? 'TEMP' : 'TMPDIR';

// Every test owns private temp roots and deletes them with rmSync directly, so
// the suite's own cleanup never depends on the helper under test. Root names
// avoid the nexus- prefix so a leftover is never mistaken for a helper leak.
function privateTmp(t, label) {
  const base = tmpdir();
  const prior = process.env[TMPDIR_ENV];
  const roots = [];
  const own = {
    make(suffix = label) {
      const root = mkdtempSync(join(base, `tempdirs-native-${suffix}-`));
      roots.push(root);
      return root;
    },
    enter(root) {
      process.env[TMPDIR_ENV] = root;
      return root;
    },
    async restore() {
      if (prior === undefined) delete process.env[TMPDIR_ENV];
      else process.env[TMPDIR_ENV] = prior;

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

function child(t, source) {
  const tmp = privateTmp(t, 'child');
  const root = tmp.enter(tmp.make());
  const env = { ...process.env, [TMPDIR_ENV]: root, PROBE_DIR: root };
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

const dir = tempDir('nexus-tempdirs-native-child-fail-');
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

const dir = tempDir('nexus-tempdirs-native-child-exit-');
writeFileSync(join(process.env.PROBE_DIR, 'dir'), dir);
process.exit(0);
`;

test('tempDir creates a directory that removeTempDirs deletes', (t) => {
  const tmp = privateTmp(t, 'normal');
  tmp.enter(tmp.make());

  const dir = tempDir('nexus-tempdirs-native-normal-');
  assert.equal(existsSync(dir), true);
  assert.ok(
    dir.startsWith(process.env[TMPDIR_ENV]),
    `expected ${dir} under ${process.env[TMPDIR_ENV]}`,
  );

  removeTempDirs();
  assert.equal(existsSync(dir), false);
});

test('removeTempDirs is idempotent, including with nothing tracked', (t) => {
  const tmp = privateTmp(t, 'idempotent');
  tmp.enter(tmp.make());

  const first = tempDir('nexus-tempdirs-native-idem-');
  removeTempDirs();
  assert.equal(existsSync(first), false);
  removeTempDirs();

  const second = tempDir('nexus-tempdirs-native-idem-');
  removeTempDirs();
  removeTempDirs();
  assert.equal(existsSync(second), false);
});

test('a failing teardown is rethrown unchanged and cleanup still removes the dirs', async (t) => {
  const tmp = privateTmp(t, 'teardown-failure');
  tmp.enter(tmp.make());
  const dir = tempDir('nexus-tempdirs-native-teardown-');

  const sentinel = new Error('file teardown failed');
  await assert.rejects(
    cleanupTempDirs(async () => {
      throw sentinel;
    }),
    (error) => error === sentinel,
  );
  assert.equal(existsSync(dir), false);
});

test('a captured describe teardown failure is rethrown and does not block file cleanup', async (t) => {
  const tmp = privateTmp(t, 'captured');
  tmp.enter(tmp.make());
  const dir = tempDir('nexus-tempdirs-native-captured-');

  const sentinel = new Error('describe teardown failed');
  await assert.rejects(
    captureTeardown(async () => {
      throw sentinel;
    }),
    (error) => error === sentinel,
  );
  await cleanupTempDirs(async () => {});
  assert.equal(existsSync(dir), false);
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
