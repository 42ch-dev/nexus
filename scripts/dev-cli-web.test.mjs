import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const LAUNCHER_SOURCE = path.resolve(
  REPO_ROOT,
  process.env.DEV_CLI_WEB_SOURCE ?? 'scripts/dev-cli-web.sh',
);
const SERVICE_DELAY_MS = 10_500;
// The old launcher spent one pre-start probe, 50 loop probes, and one final
// check. A live service must not be failed for exceeding that fixed budget.
const OLD_PROBE_BUDGET = 52;

const PNPM_SHIM = `#!/bin/sh
echo "[fixture] pnpm $*"
exit 0
`;

function preflightShim() {
  return `import { readFileSync } from 'node:fs';
const port = Number(readFileSync('.fixture-port', 'utf8').trim());
if (!Number.isInteger(port) || port <= 0) {
  console.error('.fixture-port is missing or invalid');
  process.exit(1);
}
export async function assertCompatibleRunningService({ baseUrl }) {
  const res = await fetch(baseUrl + '/v1/daemon/daemon/status');
  if (!res.ok) throw new Error('service status failed');
  const status = await res.json();
  const scope = String(status.implementation_scope ?? '');
  if (!scope.startsWith('standalone-service')) {
    throw new Error('refusing: the running endpoint is not the standalone TS service (' + scope + ')');
  }
  return status;
}
if (process.argv[2] === '--preflight') {
  process.stdout.write('export VITE_DAEMON_URL="http://127.0.0.1:' + port + '"\\n');
  process.stdout.write('export NEXUS42_DAEMON_PORT="' + port + '"\\n');
  process.stdout.write('export NEXUS42_ARTIFACT="' + process.cwd() + '/packages/nexus-native-fixture/native/nexus_core_node.node"\\n');
  process.stdout.write('export NEXUS42_DEV_HOST="127.0.0.1"\\n');
  process.stdout.write('export NEXUS42_DEV_ALLOW_REMOTE="0"\\n');
}
`;
}

// The test parent owns the loopback port for the whole case, so the launcher's
// real fetch path never races a released port. Readiness needs both the wall
// clock and more probes than the old launcher could ever issue.
async function startStatusListener() {
  const readyAt = Date.now() + SERVICE_DELAY_MS;
  const healthyProbes = OLD_PROBE_BUDGET + 1;
  let probes = 0;
  const server = http.createServer((req, res) => {
    if (req.url === '/v1/daemon/daemon/status') {
      probes += 1;
      if (Date.now() >= readyAt && probes >= healthyProbes) {
        res.setHeader('content-type', 'application/json');
        res.end(JSON.stringify({ implementation_scope: 'standalone-service' }));
        return;
      }
    }
    res.statusCode = 503;
    res.end('starting');
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const { port } = server.address();
  return { port, close: () => new Promise((resolve) => server.close(resolve)) };
}

// The child only models liveness: it prints the boot token and stays alive
// until the launcher/cleanup kills it (or exits immediately in the dead case).
function slowServiceSource(root) {
  return `const fs = require('node:fs');
const path = require('node:path');
const ROOT = ${JSON.stringify(root)};
const port = Number(process.argv[process.argv.indexOf('--port') + 1]);
fs.mkdirSync(path.join(ROOT, '.dev'), { recursive: true });
fs.writeFileSync(path.join(ROOT, '.dev', 'service.pid'), String(process.pid));
console.log('[nexus-service] open: http://127.0.0.1:' + port + '/__bootstrap?token=fixture-token');
setInterval(() => {}, 1 << 30);
`;
}

function earlyExitServiceSource(root) {
  return `const fs = require('node:fs');
const path = require('node:path');
const ROOT = ${JSON.stringify(root)};
fs.mkdirSync(path.join(ROOT, '.dev'), { recursive: true });
fs.writeFileSync(path.join(ROOT, '.dev', 'service.pid'), String(process.pid));
console.log('[nexus-service] open: http://127.0.0.1:1/__bootstrap?token=fixture-token');
process.exit(1);
`;
}

async function buildFixture(serviceSource, port) {
  const root = await mkdtemp(path.join(os.tmpdir(), 'dev-cli-web-'));
  const arch = process.platform === 'darwin'
    ? `darwin-${process.arch}`
    : process.platform === 'win32'
      ? 'win32-x64-msvc'
      : `${process.platform}-${process.arch === 'x64' ? 'x64-gnu' : process.arch}`;

  await mkdir(path.join(root, 'scripts'), { recursive: true });
  await mkdir(path.join(root, 'bin'), { recursive: true });
  await mkdir(path.join(root, 'packages', `nexus-native-${arch}`, 'native'), { recursive: true });
  await mkdir(path.join(root, 'apps', 'nexus-service', 'dist'), { recursive: true });

  await copyFile(LAUNCHER_SOURCE, path.join(root, 'scripts', 'dev-cli-web.sh'));
  await writeFile(path.join(root, 'scripts', 'dev-backend-manifest.mjs'), preflightShim());
  await writeFile(path.join(root, 'bin', 'pnpm'), PNPM_SHIM, { mode: 0o755 });
  await writeFile(
    path.join(root, 'packages', `nexus-native-${arch}`, 'native', 'nexus_core_node.node'),
    '',
  );
  await writeFile(path.join(root, 'apps', 'nexus-service', 'dist', 'main.js'), serviceSource(root));
  await writeFile(path.join(root, '.fixture-port'), String(port));

  return { root, port };
}

function runLauncher(fixture, timeoutMs = 60_000) {
  return new Promise((resolve, reject) => {
    const startedAt = Date.now();
    const child = spawn('bash', [path.join(fixture.root, 'scripts', 'dev-cli-web.sh')], {
      cwd: fixture.root,
      env: {
        ...process.env,
        PATH: `${path.join(fixture.root, 'bin')}${path.delimiter}${process.env.PATH ?? ''}`,
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let stdout = '';
    let stderr = '';
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', (chunk) => {
      stdout += chunk;
    });
    child.stderr.on('data', (chunk) => {
      stderr += chunk;
    });
    const timer = setTimeout(() => child.kill('SIGKILL'), timeoutMs);
    child.once('error', (error) => {
      clearTimeout(timer);
      reject(error);
    });
    child.once('close', (code, signal) => {
      clearTimeout(timer);
      resolve({ code, signal, stdout, stderr, elapsedMs: Date.now() - startedAt });
    });
  });
}

async function stopFixtureService(root) {
  let pid;
  try {
    pid = Number((await readFile(path.join(root, '.dev', 'service.pid'), 'utf8')).trim());
  } catch {
    return;
  }
  if (!Number.isInteger(pid) || pid <= 0) return;
  try {
    process.kill(pid, 'SIGKILL');
  } catch {
    return;
  }
  for (let attempt = 0; attempt < 50; attempt += 1) {
    try {
      process.kill(pid, 0);
    } catch {
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
}

async function dispose(fixture) {
  await stopFixtureService(fixture.root);
  await rm(fixture.root, { recursive: true, force: true });
}

test('waits for a live but slow service and scrubs its bootstrap token', { timeout: 90_000 }, async () => {
  const listener = await startStatusListener();
  try {
    const fixture = await buildFixture(slowServiceSource, listener.port);
    try {
      const result = await runLauncher(fixture);
      const output = result.stdout + result.stderr;

      assert.equal(result.signal, null, `launcher was killed: ${output}`);
      assert.equal(result.code, 0, `expected the launcher to wait for liveness: ${output}`);
      assert.ok(
        result.elapsedMs >= 10_000,
        `launcher returned in ${result.elapsedMs}ms, before the slow service was ready`,
      );
      assert.match(
        result.stdout,
        new RegExp(`==> browser access: http://127\\.0\\.0\\.1:${fixture.port}/__bootstrap\\?token=fixture-token`),
      );
      const progressLines = result.stdout.match(/service still starting \(pid \d+\)/g) ?? [];
      assert.equal(progressLines.length, 1, `expected exactly one progress line: ${output}`);
      assert.doesNotMatch(output, /failed to become healthy/);
      assert.doesNotMatch(output, /exited before becoming healthy/);

      const log = await readFile(path.join(fixture.root, '.dev', 'nexus-service.log'), 'utf8');
      assert.doesNotMatch(log, /\[nexus-service\] open: /);
      assert.doesNotMatch(log, /fixture-token/);
    } finally {
      await dispose(fixture);
    }
  } finally {
    await listener.close();
  }
});

test('fails honestly when the service exits before it is healthy', { timeout: 30_000 }, async () => {
  const listener = await startStatusListener();
  try {
    const fixture = await buildFixture(earlyExitServiceSource, listener.port);
    try {
      const result = await runLauncher(fixture, 20_000);
      const output = result.stdout + result.stderr;

      assert.equal(result.code, 1, `expected an honest failure: ${output}`);
      assert.match(output, /service exited before becoming healthy \(pid \d+\)/);
      assert.doesNotMatch(output, /service still starting/);
      assert.doesNotMatch(output, /browser access:/);

      const log = await readFile(path.join(fixture.root, '.dev', 'nexus-service.log'), 'utf8');
      assert.doesNotMatch(log, /\[nexus-service\] open: /);
      assert.doesNotMatch(log, /fixture-token/);
    } finally {
      await dispose(fixture);
    }
  } finally {
    await listener.close();
  }
});
