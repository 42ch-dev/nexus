import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { gitReceipt } from './package.mjs';

const runGit = (cwd, args) => execFileSync('git', args, { cwd, encoding: 'utf8' });
const headRevision = (cwd) => runGit(cwd, ['rev-parse', 'HEAD']).trim();

function createFixtureRepo() {
  const root = mkdtempSync(join(tmpdir(), 'nexus-package-git-receipt-'));
  runGit(root, ['init', '-q']);
  runGit(root, ['config', 'user.email', 'fixture@example.test']);
  runGit(root, ['config', 'user.name', 'Fixture']);
  writeFileSync(join(root, '.gitignore'), readFileSync(new URL('../../../.gitignore', import.meta.url))
    .toString()
    .split(/\r?\n/)
    .filter((line) => line === '/artifacts/')
    .join('\n') + '\n');
  writeFileSync(join(root, 'tracked.txt'), 'baseline\n');
  runGit(root, ['add', '.gitignore', 'tracked.txt']);
  runGit(root, ['commit', '-qm', 'fixture baseline']);
  return root;
}

test('clean fixture repo reports its HEAD revision and a clean receipt', (t) => {
  const root = createFixtureRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));

  const first = headRevision(root);
  assert.deepEqual(gitReceipt({ cwd: root }), { revision: first, dirty: false });

  writeFileSync(join(root, 'tracked.txt'), 'second commit\n');
  runGit(root, ['add', 'tracked.txt']);
  runGit(root, ['commit', '-qm', 'fixture second']);
  const second = headRevision(root);
  assert.notEqual(second, first);
  assert.deepEqual(gitReceipt({ cwd: root }), { revision: second, dirty: false });
});

test('artifacts-only staging noise leaves the receipt clean', (t) => {
  const root = createFixtureRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));

  mkdirSync(join(root, 'artifacts', 'desktop', '.staging-arm64-test'), { recursive: true });
  writeFileSync(join(root, 'artifacts', 'desktop', '.staging-arm64-test', 'output'), 'build output');

  assert.equal(runGit(root, ['status', '--porcelain']).trim(), '');
  assert.equal(gitReceipt({ cwd: root }).dirty, false);
});

test('tracked modifications make the receipt dirty', (t) => {
  const root = createFixtureRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));

  writeFileSync(join(root, 'tracked.txt'), 'modified\n');

  assert.equal(gitReceipt({ cwd: root }).dirty, true);
});

test('untracked source files make the receipt dirty', (t) => {
  const root = createFixtureRepo();
  t.after(() => rmSync(root, { recursive: true, force: true }));

  writeFileSync(join(root, 'new-source.txt'), 'untracked source\n');

  assert.equal(gitReceipt({ cwd: root }).dirty, true);
});
