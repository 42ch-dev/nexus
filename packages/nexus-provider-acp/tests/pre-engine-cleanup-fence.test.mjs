import { after, describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { realpathSync } from 'node:fs';
import { execFileSync, spawn } from 'node:child_process';
import { PassThrough } from 'node:stream';
import { once } from 'node:events';
import {
  createTestEngine,
  observeProcessIdentity,
  reapChild,
} from '../dist/index.js';
import { cleanupTempDirs, tempDir } from './helpers/temp-dirs.mjs';

function resolveNode() {
  return realpathSync(execFileSync('which', ['node'], { encoding: 'utf8' }).trim());
}

describe('pre-engine cleanup fence', () => {
  after(() => cleanupTempDirs(async () => {}));
  test('an unconfirmed pre-init owner remains fenced, then settles', async (t) => {
    const prev = process.env.NEXUS_ACP_TEST_REAP_MS;
    process.env.NEXUS_ACP_TEST_REAP_MS = '50';
    t.after(() => {
      if (prev === undefined) delete process.env.NEXUS_ACP_TEST_REAP_MS;
      else process.env.NEXUS_ACP_TEST_REAP_MS = prev;
    });
    const workspace = tempDir('nexus-pre-engine-');
    const child = spawn(
      resolveNode(),
      ['-e', "process.on('SIGTERM',()=>{});process.stdout.write('ready\\n');setInterval(()=>{},1e6)"],
      { cwd: workspace, stdio: ['pipe', 'pipe', 'pipe'] },
    );
    t.after(async () => {
      if (child.exitCode !== null || child.signalCode !== null) return;
      const exited = once(child, 'exit');
      child.kill('SIGKILL');
      await exited;
    });
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('child readiness timeout')), 10_000);
      child.once('error', reject);
      child.stdout.on('data', (chunk) => {
        if (chunk.toString() !== 'ready\n') return;
        clearTimeout(timer);
        resolve();
      });
    });
    const boundIdentity = observeProcessIdentity(child);
    const reap = await reapChild(child, boundIdentity, 50);
    assert.equal(reap.confirmed, false);

    const engine = createTestEngine();
    engine.adoptCleanupOwner('pre-init', {
      recipeGeneration: 'pre-engine',
      child,
      connection: null,
      acpSessionId: null,
      stdinWritable: child.stdin ?? new PassThrough(),
      admittedIdentity: null,
      boundIdentity,
    });
    assert.equal(engine.cleanupFenceCount(), 1);

    child.kill('SIGKILL');
    await once(child, 'exit');
    const settlement = await engine.trySettleCleanupFences();
    assert.ok(settlement.settled.includes('pre-init'));
    assert.equal(engine.cleanupFenceCount(), 0);
  });
});
