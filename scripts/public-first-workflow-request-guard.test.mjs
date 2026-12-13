#!/usr/bin/env node
/**
 * Focused contract tests for the P3-T3 upstream request-budget guard (P3-T3).
 *
 * Scope: the guard's own observable contracts, exercised by real Node child
 * processes that load it exactly the way the driver does
 * (`NODE_OPTIONS=--import=<absolute guard path>`) against owned loopback
 * endpoints and owned temporary attempt directories. Nothing here needs a
 * prepared service/native artifact, a real `dsh`, an upstream model, a
 * credential or the product database — the composed journey belongs to the
 * driver run, not to this file. No case touches an external network.
 *
 *   node --test scripts/public-first-workflow-request-guard.test.mjs
 *
 * The guard is a preload and exports nothing, so every case drives it the only
 * way it is meant to run: as a preload in a child process, observed through
 * (a) what the loopback endpoint actually received, (b) a spy preload that
 * records what the guard forwarded to the original transport, and (c) the
 * evidence files the guard wrote. Each case fails on a plausible regression of
 * the contract it names:
 *   * a second request (same process, concurrent, racing child, or a whole
 *     second launch) reaching the transport — the `wx` slot is the only thing
 *     standing between one prompt and an unbounded call count;
 *   * a 302 being followed instead of refused, which would silently turn one
 *     admitted request into a second one;
 *   * a 429 or a reset being retried, or a failed attempt freeing the slot;
 *   * a short write of the spent token being synced as if it were complete —
 *     the token is written in full before the sync, or the dispatch is denied;
 *   * `/models`-style probes, a wrong method, or the same path on another
 *     origin being admitted before the network;
 *   * a malformed/unusable guard environment being treated as "no guard" —
 *     including a guard that recreates the evidence directory it was denied;
 *   * a non-dsh runtime or a missing `fetch` being treated as an exemption,
 *     including a grandchild of the installed runtime doing the fetch (which
 *     must be visible as a denial, not invisible);
 *   * *evidence* that could not be persisted passing as a clean run: an
 *     unrecordable denial must leave the attempt disqualified rather than
 *     reading as one admitted / zero denied, an unrecordable handshake must
 *     block every dispatch, and when neither an event nor the marker can be
 *     written the child must die instead of returning a catchable rejection;
 *   * the ceiling being installed where it cannot be locked (a pre-existing
 *     non-configurable `fetch`), which would leave a replaceable wrapper that a
 *     later assignment can bypass — the guard must refuse to run at all;
 *   * the ceiling being replaceable by a later `fetch = …` assignment;
 *   * a secret, a URL or a header leaking into the guard's own evidence.
 */
import { strict as assert } from 'node:assert';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import {
  chmodSync,
  closeSync,
  existsSync,
  fstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readdirSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, isAbsolute, join, sep } from 'node:path';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';

const GUARD_PATH = realpathSync(
  fileURLToPath(new URL('./public-first-workflow-request-guard.mjs', import.meta.url)),
);
/** The one model path the guard admits (contract §6.3 item 2). */
const MODEL_TARGET = '/chat/completions';
/** Evidence contract identifiers this file asserts literally. */
const EVENT_SCHEMA = 'nexus-request-guard-event/1';
const SPENT_SCHEMA = 'nexus-request-guard-spent/1';
const MARKER_SCHEMA = 'nexus-request-guard-evidence-failed/1';
const ADMITTED_CATEGORY = 'model_request_admitted';
const LOADED_CATEGORY = 'guard_loaded';
const DENIED_CATEGORIES = new Set([
  'malformed_env',
  'attempt_dir_missing',
  'attempt_dir_insecure',
  'unsupported_transport',
  'foreign_runtime',
  'package_child_runtime',
  'unclassifiable_request',
  'unexpected_url',
  'unexpected_method',
  'attempt_already_spent',
  'filesystem_error',
  'evidence_write_failed',
]);
/** Per-child bound; every case is a local spawn plus one loopback round trip. */
const CHILD_TIMEOUT_MS = 30_000;


const ENTRY_SOURCE = `import { chmodSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const spec = JSON.parse(process.env.GUARD_TEST_SPEC ?? '{}');
const probeKey = '__nexusGuardProbe';
const records = () => {
  const probe = globalThis[probeKey];
  return probe && Array.isArray(probe.records) ? probe.records : [];
};
const attempts = [];

async function call(label, url, init) {
  const outcome = { label };
  try {
    const response = await fetch(url, init);
    outcome.status = response.status;
    outcome.redirected = response.redirected;
    outcome.text = await response.text();
  } catch (error) {
    outcome.error = {
      name: error?.name ?? null,
      code: error?.code ?? null,
      message: String(error?.message ?? error),
    };
  }
  attempts.push(outcome);
  return outcome;
}

const headers = { ...(spec.headers ?? {}) };
const body = spec.body;
const controller = new AbortController();
const init = { method: spec.method ?? 'POST', headers, body, signal: controller.signal };

if (spec.mode === 'single' || spec.mode === 'sequence') {
  await call('first', spec.url, init);
  if (spec.mode === 'sequence') await call('second', spec.url, init);
} else if (spec.mode === 'concurrent') {
  await Promise.all([call('a', spec.url, init), call('b', spec.url, init)]);
} else if (spec.mode === 'method') {
  await call('method', spec.url, { method: spec.method ?? 'GET', headers });
} else if (spec.mode === 'url') {
  await call('foreign', spec.otherUrl, init);
} else if (spec.mode === 'sequence-chmod-events') {
  await call('first', spec.url, init);
  chmodSync(join(process.env.NEXUS_WORKFLOW_ATTEMPT_DIR, 'events'), 0o500);
  await call('second', spec.url, init);
} else if (spec.mode === 'chmod-events-then-fetch') {
  chmodSync(join(process.env.NEXUS_WORKFLOW_ATTEMPT_DIR, 'events'), 0o500);
  await call('blocked', spec.url, init);
} else if (spec.mode === 'chmod-attempt-then-fetch') {
  const attemptDir = process.env.NEXUS_WORKFLOW_ATTEMPT_DIR;
  chmodSync(join(attemptDir, 'events'), 0o500);
  chmodSync(attemptDir, 0o500);
  await call('locked', spec.url, init);
} else if (spec.mode === 'seed-marker-then-fetch') {
  writeFileSync(
    join(process.env.NEXUS_WORKFLOW_ATTEMPT_DIR, 'evidence-failed'),
    JSON.stringify({
      schema: 'nexus-request-guard-evidence-failed/1',
      reason: 'event_write_failed',
      kind: null,
      pid: 1,
      at: '1970-01-01T00:00:00.000Z',
    }),
  );
  await call('after-marker', spec.url, init);
} else if (spec.mode === 'tamper') {
  let assignThrew = null;
  try {
    globalThis.fetch = () => 'tampered';
  } catch (error) {
    assignThrew = String(error?.message ?? error);
  }
  let defineThrew = null;
  try {
    Object.defineProperty(globalThis, 'fetch', { value: () => 'tampered' });
  } catch (error) {
    defineThrew = String(error?.message ?? error);
  }
  let deleteThrew = null;
  try {
    delete globalThis.fetch;
  } catch (error) {
    deleteThrew = String(error?.message ?? error);
  }
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'fetch');
  await call('after-tamper', spec.otherUrl, init);
  attempts.push({
    label: 'tamper',
    assignThrew,
    defineThrew,
    deleteThrew,
    configurable: descriptor?.configurable ?? null,
    stillFunction: typeof globalThis.fetch === 'function',
  });
} else {
  throw new Error('unknown GUARD_TEST_SPEC mode: ' + spec.mode);
}

const first = records()[0] ?? null;
process.stdout.write(
  JSON.stringify({
    attempts,
    trace: globalThis.__nexusGuardTrace ?? [],
    transport: {
      dispatches: records().length,
      first:
        first === null
          ? null
          : {
              urlSameValue: first.input === spec.url,
              initIsForwardedCopy: first.init !== init,
              headersSameRef: first.init?.headers === headers,
              bodySameRef: first.init?.body === body,
              signalSameRef: first.init?.signal === controller.signal,
              redirectValue: first.init?.redirect ?? null,
              methodValue: first.init?.method ?? null,
            },
    },
  }) + '\\n',
);
`;

const SPY_SOURCE = `const realFetch = globalThis.fetch;
globalThis.__nexusGuardProbe = { records: [] };
globalThis.fetch = (input, init) => {
  globalThis.__nexusGuardProbe.records.push({ input, init, at: Date.now() });
  return realFetch(input, init);
};
`;

const SYNC_SPY_SOURCE = `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';

const trace = [];
globalThis.__nexusGuardTrace = trace;
const openPaths = new Map();
const openSync = fs.openSync;
const fsyncSync = fs.fsyncSync;
const realFetch = globalThis.fetch;

fs.openSync = (path, flag, mode) => {
  const fd = mode === undefined ? openSync(path, flag) : openSync(path, flag, mode);
  openPaths.set(fd, String(path));
  return fd;
};
fs.fsyncSync = (fd) => {
  trace.push({ kind: 'sync', path: openPaths.get(fd) ?? null });
  return fsyncSync(fd);
};
syncBuiltinESMExports();

globalThis.fetch = (input, init) => {
  trace.push({ kind: 'dispatch' });
  return realFetch(input, init);
};
`;

const writeStubSource = (mode) => `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { basename } from 'node:path';

const mode = '${mode}';
const trace = [];
globalThis.__nexusGuardTrace = trace;
const openPaths = new Map();
const openSync = fs.openSync;
const writeSync = fs.writeSync;
const fsyncSync = fs.fsyncSync;
const realFetch = globalThis.fetch;
const started = new Set();

fs.openSync = (path, flag, flags) => {
  const fd = flags === undefined ? openSync(path, flag) : openSync(path, flag, flags);
  openPaths.set(fd, String(path));
  return fd;
};
fs.writeSync = (fd, data, ...rest) => {
  const path = openPaths.get(fd) ?? null;
  const text = String(data);
  if (path === null || basename(path) !== 'spent') return writeSync(fd, data, ...rest);
  const first = !started.has(path);
  started.add(path);
  let wrote = 0;
  if (mode === 'short' && first) wrote = writeSync(fd, text.slice(0, Math.ceil(text.length / 2)));
  else if (mode === 'short') wrote = writeSync(fd, data);
  trace.push({ kind: 'write', requested: text.length, wrote });
  return wrote;
};
fs.fsyncSync = (fd) => {
  trace.push({ kind: 'sync', path: openPaths.get(fd) ?? null });
  return fsyncSync(fd);
};
syncBuiltinESMExports();

globalThis.fetch = (input, init) => {
  trace.push({ kind: 'dispatch' });
  return realFetch(input, init);
};
`;

/** Preload that makes an event record's own fsync fail (write still lands). */
const FSYNC_FAIL_SOURCE = `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { basename, dirname } from 'node:path';

const openPaths = new Map();
const openSync = fs.openSync;
const fsyncSync = fs.fsyncSync;

fs.openSync = (path, flag, mode) => {
  const fd = mode === undefined ? openSync(path, flag) : openSync(path, flag, mode);
  openPaths.set(fd, String(path));
  return fd;
};
fs.fsyncSync = (fd) => {
  const path = openPaths.get(fd) ?? '';
  if (basename(dirname(path)) === 'events') {
    const error = new Error('injected event-record fsync failure');
    error.code = 'EIO';
    throw error;
  }
  return fsyncSync(fd);
};
syncBuiltinESMExports();
`;

/**
 * Preload that fails the startup directory sync of the attempt directory
 * (`target: 'attempt'`) or of its parent entry (`target: 'parent'`), either
 * once or on every attempt.
 */
const startupFsyncFailSource = (mode, target) => `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { dirname } from 'node:path';

const mode = '${mode}';
const attemptDir = process.env.NEXUS_WORKFLOW_ATTEMPT_DIR;
const target = ${target === 'parent' ? 'dirname(attemptDir)' : 'attemptDir'};
const openPaths = new Map();
const openSync = fs.openSync;
const fsyncSync = fs.fsyncSync;
let failed = false;

fs.openSync = (path, flag, m) => {
  const fd = m === undefined ? openSync(path, flag) : openSync(path, flag, m);
  openPaths.set(fd, String(path));
  return fd;
};
fs.fsyncSync = (fd) => {
  const path = openPaths.get(fd) ?? '';
  if (path === target && (mode === 'always' || !failed)) {
    failed = true;
    const error = new Error('injected startup directory fsync failure');
    error.code = 'EIO';
    throw error;
  }
  return fsyncSync(fd);
};
syncBuiltinESMExports();
`;

/**
 * Preload that leaves a visible `evidence-failed` marker before the guard loads,
 * as another process would. `breakChain` also fails every fsync of the attempt
 * directory itself, so the marker's chain cannot be made durable here.
 */
const markerSeedSource = (breakChain) => `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { join } from 'node:path';

const attemptDir = process.env.NEXUS_WORKFLOW_ATTEMPT_DIR;
fs.writeFileSync(
  join(attemptDir, 'evidence-failed'),
  JSON.stringify({
    schema: 'nexus-request-guard-evidence-failed/1',
    reason: 'event_write_failed',
    kind: null,
    pid: 1,
    at: '1970-01-01T00:00:00.000Z',
  }),
);
${
  breakChain
    ? `const openPaths = new Map();
const openSync = fs.openSync;
const fsyncSync = fs.fsyncSync;
fs.openSync = (path, flag, m) => {
  const fd = m === undefined ? openSync(path, flag) : openSync(path, flag, m);
  openPaths.set(fd, String(path));
  return fd;
};
fs.fsyncSync = (fd) => {
  if ((openPaths.get(fd) ?? '') === attemptDir) {
    const error = new Error('injected marker chain fsync failure');
    error.code = 'EIO';
    throw error;
  }
  return fsyncSync(fd);
};
syncBuiltinESMExports();`
    : ''
}
`;

/** Preload that lands the marker while the slot is being created. */
const MARKER_RACE_SOURCE = `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { basename, join } from 'node:path';

const attemptDir = process.env.NEXUS_WORKFLOW_ATTEMPT_DIR;
const openSync = fs.openSync;
let seeded = false;

fs.openSync = (path, flag, m) => {
  const fd = m === undefined ? openSync(path, flag) : openSync(path, flag, m);
  if (!seeded && basename(String(path)) === 'spent') {
    seeded = true;
    fs.writeFileSync(
      join(attemptDir, 'evidence-failed'),
      JSON.stringify({
        schema: 'nexus-request-guard-evidence-failed/1',
        reason: 'event_write_failed',
        kind: null,
        pid: 1,
        at: '1970-01-01T00:00:00.000Z',
      }),
    );
  }
  return fd;
};
syncBuiltinESMExports();
`;

/** Preload that lands the marker while the admitted record is being synced. */
const MARKER_DURING_ADMITTED_SOURCE = `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { basename, join } from 'node:path';

const attemptDir = process.env.NEXUS_WORKFLOW_ATTEMPT_DIR;
const openPaths = new Map();
const openSync = fs.openSync;
const fsyncSync = fs.fsyncSync;
let seeded = false;

fs.openSync = (path, flag, m) => {
  const fd = m === undefined ? openSync(path, flag) : openSync(path, flag, m);
  openPaths.set(fd, String(path));
  return fd;
};
fs.fsyncSync = (fd) => {
  const path = openPaths.get(fd) ?? '';
  if (!seeded && basename(path).startsWith('admitted-')) {
    seeded = true;
    fs.writeFileSync(
      join(attemptDir, 'evidence-failed'),
      JSON.stringify({
        schema: 'nexus-request-guard-evidence-failed/1',
        reason: 'event_write_failed',
        kind: null,
        pid: 1,
        at: '1970-01-01T00:00:00.000Z',
      }),
    );
  }
  return fsyncSync(fd);
};
syncBuiltinESMExports();
`;

/**
 * Preload that gives the spent token a non-ASCII category and short-writes its
 * bytes three at a time, so a UTF-16 length/index mismatch in the writer shows
 * up as a corrupt token instead of passing silently.
 */
const NON_ASCII_SHORT_WRITE_SOURCE = `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { basename } from 'node:path';

const trace = [];
globalThis.__nexusGuardTrace = trace;
const stringify = JSON.stringify;
JSON.stringify = (value, ...rest) =>
  value !== null && typeof value === 'object' &&
  value.schema === 'nexus-request-guard-spent/1'
    ? stringify({ ...value, category: value.category + '\u00b7\u2713' })
    : stringify(value, ...rest);

const openPaths = new Map();
const openSync = fs.openSync;
const writeSync = fs.writeSync;
const fsyncSync = fs.fsyncSync;
fs.openSync = (path, flag, m) => {
  const fd = m === undefined ? openSync(path, flag) : openSync(path, flag, m);
  openPaths.set(fd, String(path));
  return fd;
};
fs.writeSync = (fd, data, ...rest) => {
  if (basename(openPaths.get(fd) ?? '') !== 'spent') return writeSync(fd, data, ...rest);
  const chunk = typeof data === 'string' ? data.slice(0, 3) : data.subarray(0, Math.min(3, data.length));
  const wrote = writeSync(fd, chunk, ...rest);
  trace.push({ kind: 'write', bytes: wrote });
  return wrote;
};
fs.fsyncSync = (fd) => {
  trace.push({ kind: 'sync', path: openPaths.get(fd) ?? null });
  return fsyncSync(fd);
};
syncBuiltinESMExports();
`;

/**
 * Preloads that present the guard with a Windows runtime without a live Windows
 * host: they pin `process.platform` to `win32`, build a fake `SystemRoot` whose
 * `System32\WindowsPowerShell\v1.0\powershell.exe` is real, put a hostile
 * `powershell.exe` on `PATH` and in the working directory, and answer the fixed
 * encoded ACL query. `allowed` grants write only to the owner plus SYSTEM and
 * Administrators, `inherited` also grants it to BUILTIN\Users, `unverifiable`
 * makes the query fail, `missing-root` removes SystemRoot, and `not-a-file`
 * makes the expected executable a directory. No live host, shell or real
 * PowerShell ever takes part.
 */
const windowsAclSource = (mode) => `import cp from 'node:child_process';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { join } from 'node:path';

// Everything this preload creates lives under the test's own fixture root,
// which the suite removes; the system temp directory is never polluted.
const fixtureRoot = process.env.GUARD_TEST_FIXTURE_ROOT;
const root = fs.mkdtempSync(join(fixtureRoot, 'win-root-'));
const powershellDir = join(root, 'System32', 'WindowsPowerShell', 'v1.0');
fs.mkdirSync(powershellDir, { recursive: true });
if ('${mode}' === 'not-a-file') {
  fs.mkdirSync(join(powershellDir, 'powershell.exe'));
} else if ('${mode}' === 'symlink-exe') {
  const elsewhere = join(root, 'elsewhere.exe');
  fs.writeFileSync(elsewhere, '');
  fs.symlinkSync(elsewhere, join(powershellDir, 'powershell.exe'));
} else {
  fs.writeFileSync(join(powershellDir, 'powershell.exe'), '');
}

const bait = fs.mkdtempSync(join(fixtureRoot, 'win-bait-'));
fs.writeFileSync(join(bait, 'powershell.exe'), '');
process.env.PATH = bait;
process.chdir(bait);

if ('${mode}' === 'missing-root') {
  delete process.env.SystemRoot;
  delete process.env.windir;
} else {
  process.env.SystemRoot = root;
  process.env.windir = root;
}

const trace = [];
globalThis.__nexusGuardTrace = trace;
const current = 'S-1-5-21-111-222-333-1001';
const privileged = 'S-1-5-32-544';
const adminOwner = '${mode}' === 'elevated-owner' || '${mode}' === 'admin-owner-unelevated';
const owner = '${mode}' === 'foreign-owner'
  ? 'S-1-5-21-111-222-333-2002'
  : adminOwner ? privileged : current;
const ace = (sid, flags, rights = '2032127') => ['A', sid, String(rights), String(flags)].join('\\t');
const lines = ['O\\t' + owner, 'C\\t' + current];
// An elevated token reports its Administrators membership; a merely foreign
// owner (or an Administrators-owned directory without that membership) does not.
if ('${mode}' === 'elevated-owner') lines.push('M\\t' + privileged);
lines.push(ace(owner, 0), ace('S-1-5-18', 0));
if ('${mode}' !== 'inherited' && '${mode}' !== 'inherit-only-users' && '${mode}' !== 'inherit-only-users-generic') {
  lines.push(ace(privileged, 0));
}
if ('${mode}' === 'inherited') lines.push(ace('S-1-5-32-545', 0));
// Inherit-only ACEs reach only the records created in this directory: CREATOR
// OWNER maps to that creator and must not deny, while any other inherit-only
// writer (Users) still owns the guard's evidence and must deny.
if ('${mode}' === 'inherit-only-creator-owner') lines.push(ace('S-1-3-0', 2));
if ('${mode}' === 'inherit-only-creator-owner-generic') lines.push(ace('S-1-3-0', 2, 268435456));
if ('${mode}' === 'inherit-only-users') lines.push(ace('S-1-5-32-545', 2));
if ('${mode}' === 'inherit-only-users-generic') lines.push(ace('S-1-5-32-545', 2, 268435456));
lines.push('E\\tok');

const realSpawnSync = cp.spawnSync;
cp.spawnSync = (command, args, options) => {
  if (!String(command).toLowerCase().endsWith('powershell.exe')) {
    return realSpawnSync(command, args, options);
  }
  trace.push({ kind: 'acl-exec', command: String(command), args: args.map(String) });
  if ('${mode}' === 'unverifiable') {
    return { status: 1, stdout: '', stderr: '', error: undefined };
  }
  return { status: 0, stdout: lines.join('\\r\\n') + '\\r\\n', stderr: '', error: undefined };
};
syncBuiltinESMExports();
Object.defineProperty(process, 'platform', { value: 'win32' });
`;

/** Preload that removes global fetch before the guard loads (transport drift). */
const STRIP_SOURCE = `delete globalThis.fetch;
globalThis.__nexusFetchStripped = typeof globalThis.fetch;
`;

/** Preload that makes the event channel unwritable before the guard loads. */
const LOCK_EVENTS_SOURCE = `import { chmodSync } from 'node:fs';
import { join } from 'node:path';
chmodSync(join(process.env.NEXUS_WORKFLOW_ATTEMPT_DIR, 'events'), 0o500);
`;

/** Preloads that pre-empt the guard's own install, at both permission levels. */
const LOCK_FETCH_SOURCE = `Object.defineProperty(globalThis, 'fetch', {
  value: globalThis.fetch,
  writable: true,
  configurable: false,
});
`;
const FREEZE_FETCH_SOURCE = `Object.defineProperty(globalThis, 'fetch', {
  value: globalThis.fetch,
  writable: false,
  configurable: false,
});
`;

/** Owned fixture root; holds the stand-in entries, never the repo. */
const FIXTURE_ROOT = realpathSync(mkdtempSync(join(tmpdir(), 'nexus-guard-fixture-')));
const ENTRY_PATH = join(FIXTURE_ROOT, 'entry.mjs');
const DOMAIN_ENTRY_PATH = join(FIXTURE_ROOT, 'foreign-entry.mjs');
const LINKED_ENTRY_PATH = join(FIXTURE_ROOT, 'linked-entry.mjs');
const SPY_PATH = join(FIXTURE_ROOT, 'spy.mjs');
const SYNC_SPY_PATH = join(FIXTURE_ROOT, 'sync-spy.mjs');
const FSYNC_FAIL_PATH = join(FIXTURE_ROOT, 'fsync-fail.mjs');
/** `[name, mode, target]` — startup directory-sync failure variants. */
const STARTUP_FSYNC_CASES = [
  ['attempt-once', 'once', 'attempt'],
  ['attempt-always', 'always', 'attempt'],
  ['parent-once', 'once', 'parent'],
  ['parent-always', 'always', 'parent'],
];
const startupFsyncPath = (name) => join(FIXTURE_ROOT, `startup-fsync-${name}.mjs`);
const MARKER_SEED_PATH = join(FIXTURE_ROOT, 'marker-seed.mjs');
const MARKER_SEED_BROKEN_PATH = join(FIXTURE_ROOT, 'marker-seed-broken.mjs');
const MARKER_RACE_PATH = join(FIXTURE_ROOT, 'marker-race.mjs');
const MARKER_DURING_ADMITTED_PATH = join(FIXTURE_ROOT, 'marker-during-admitted.mjs');
/** `[mode, expected denial, whether a PowerShell is executed]` ACL cases. */
const WINDOWS_ACL_CASES = [
  ['allowed', null, true],
  ['inherited', 'attempt_dir_insecure', true],
  ['unverifiable', 'attempt_dir_insecure', true],
  ['missing-root', 'attempt_dir_insecure', false],
  ['not-a-file', 'attempt_dir_insecure', false],
  ['symlink-exe', 'attempt_dir_insecure', false],
  ['foreign-owner', 'attempt_dir_insecure', true],
  ['inherit-only-creator-owner', null, true],
  ['inherit-only-creator-owner-generic', null, true],
  ['inherit-only-users', 'attempt_dir_insecure', true],
  ['inherit-only-users-generic', 'attempt_dir_insecure', true],
  ['elevated-owner', null, true],
  ['admin-owner-unelevated', 'attempt_dir_insecure', true],
];
const windowsAclPath = (mode) => join(FIXTURE_ROOT, `windows-acl-${mode}.mjs`);
const NON_ASCII_SHORT_WRITE_PATH = join(FIXTURE_ROOT, 'non-ascii-short-write.mjs');
const STRIP_PATH = join(FIXTURE_ROOT, 'strip-fetch.mjs');
const SHORT_WRITE_PATH = join(FIXTURE_ROOT, 'short-write.mjs');
const STUCK_WRITE_PATH = join(FIXTURE_ROOT, 'stuck-write.mjs');
const SHEBANG_ENTRY_PATH = join(FIXTURE_ROOT, 'shebang-entry.mjs');
const LOCK_FETCH_PATH = join(FIXTURE_ROOT, 'lock-fetch.mjs');
const FREEZE_FETCH_PATH = join(FIXTURE_ROOT, 'freeze-fetch.mjs');
const LOCK_EVENTS_PATH = join(FIXTURE_ROOT, 'lock-events.mjs');
const FAKE_PACKAGE_ROOT = join(FIXTURE_ROOT, 'installed-dsh-package');
const PACKAGE_ENTRY_PATH = join(FAKE_PACKAGE_ROOT, 'lib', 'bin.mjs');
const PACKAGE_CHILD_PATH = join(FAKE_PACKAGE_ROOT, 'lib', 'spawned-child.mjs');
mkdirSync(join(FAKE_PACKAGE_ROOT, 'lib'), { recursive: true });
writeFileSync(
  join(FAKE_PACKAGE_ROOT, 'package.json'),
  JSON.stringify({ name: '@deepseek-ai/dsh', version: '0.1.5-rc.1' }),
);
writeFileSync(ENTRY_PATH, ENTRY_SOURCE);
writeFileSync(DOMAIN_ENTRY_PATH, ENTRY_SOURCE);
writeFileSync(SHEBANG_ENTRY_PATH, `#!/usr/bin/env node\n${ENTRY_SOURCE}`, { mode: 0o755 });
writeFileSync(PACKAGE_ENTRY_PATH, ENTRY_SOURCE);
writeFileSync(PACKAGE_CHILD_PATH, ENTRY_SOURCE);
writeFileSync(SPY_PATH, SPY_SOURCE);
writeFileSync(SYNC_SPY_PATH, SYNC_SPY_SOURCE);
writeFileSync(FSYNC_FAIL_PATH, FSYNC_FAIL_SOURCE);
for (const [name, mode, target] of STARTUP_FSYNC_CASES) {
  writeFileSync(startupFsyncPath(name), startupFsyncFailSource(mode, target));
}
writeFileSync(MARKER_SEED_PATH, markerSeedSource(false));
writeFileSync(MARKER_SEED_BROKEN_PATH, markerSeedSource(true));
writeFileSync(MARKER_RACE_PATH, MARKER_RACE_SOURCE);
writeFileSync(MARKER_DURING_ADMITTED_PATH, MARKER_DURING_ADMITTED_SOURCE);
for (const [mode] of WINDOWS_ACL_CASES) {
  writeFileSync(windowsAclPath(mode), windowsAclSource(mode));
}
writeFileSync(NON_ASCII_SHORT_WRITE_PATH, NON_ASCII_SHORT_WRITE_SOURCE);
writeFileSync(STRIP_PATH, STRIP_SOURCE);
writeFileSync(SHORT_WRITE_PATH, writeStubSource('short'));
writeFileSync(STUCK_WRITE_PATH, writeStubSource('stuck'));
writeFileSync(LOCK_FETCH_PATH, LOCK_FETCH_SOURCE);
writeFileSync(FREEZE_FETCH_PATH, FREEZE_FETCH_SOURCE);
writeFileSync(LOCK_EVENTS_PATH, LOCK_EVENTS_SOURCE);
symlinkSync(ENTRY_PATH, LINKED_ENTRY_PATH);

/** Attempt directories and the fixture root created by this file, cleaned once. */
const ownedAttemptDirs = [];
after(() => {
  for (const dir of ownedAttemptDirs) {
    try {
      const eventsDir = join(dir, 'events');
      if (existsSync(eventsDir)) chmodSync(eventsDir, 0o700);
      chmodSync(dir, 0o700);
    } catch {
    }
    rmSync(dir, { recursive: true, force: true });
  }
  rmSync(FIXTURE_ROOT, { recursive: true, force: true });
});


function startEndpoint(mode) {
  const requests = [];
  const server = createServer((request, response) => {
    const chunks = [];
    request.on('data', (chunk) => chunks.push(chunk));
    request.on('end', () => {
      requests.push({
        method: request.method,
        target: request.url,
        headers: request.headers,
        body: Buffer.concat(chunks).toString('utf8'),
      });
      if (mode === 'ok') {
        response.writeHead(200, { 'content-type': 'application/json' });
        response.end(
          JSON.stringify({
            id: 'cmpl-guard-test-1',
            choices: [{ index: 0, message: { role: 'assistant', content: 'READY' } }],
          }),
        );
        return;
      }
      if (mode === 'redirect302') {
        response.writeHead(302, { location: '/redirected-target' });
        response.end();
        return;
      }
      if (mode === 'status429') {
        response.writeHead(429, { 'content-type': 'application/json', 'retry-after': '1' });
        response.end(JSON.stringify({ error: { message: 'rate limited', type: 'rate_limit_error' } }));
        return;
      }
      if (mode === 'reset') {
        request.socket.destroy();
        return;
      }
      response.writeHead(500);
      response.end();
    });
  });
  return new Promise((resolvePromise) => {
    server.listen(0, '127.0.0.1', () => {
      const port = server.address().port;
      resolvePromise({
        port,
        origin: `http://127.0.0.1:${port}`,
        url: `http://127.0.0.1:${port}${MODEL_TARGET}`,
        requests,
        close: () => new Promise((done) => server.close(done)),
      });
    });
  });
}

async function withEndpoint(mode, body) {
  const endpoint = await startEndpoint(mode);
  try {
    return await body(endpoint);
  } finally {
    await endpoint.close();
  }
}


/** One fresh owner-only attempt directory (mkdtemp creates mode 0700). */
function makeAttemptDir() {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'nexus-guard-attempt-')));
  ownedAttemptDirs.push(dir);
  return dir;
}

/**
 */
function runGuardChild({
  attemptDir,
  allowedUrl,
  dshRealpath,
  spec,
  entry = ENTRY_PATH,
  direct = false,
  preloads = [SPY_PATH, GUARD_PATH],
  timeoutMs = CHILD_TIMEOUT_MS,
}) {
  const env = { PATH: [dirname(process.execPath), process.env.PATH ?? ''].join(':') };
  if (attemptDir !== undefined) env.NEXUS_WORKFLOW_ATTEMPT_DIR = attemptDir;
  if (allowedUrl !== undefined) env.NEXUS_WORKFLOW_ALLOWED_URL = allowedUrl;
  if (dshRealpath !== undefined) env.NEXUS_WORKFLOW_DSH_REALPATH = dshRealpath;
  if (spec !== undefined) env.GUARD_TEST_SPEC = JSON.stringify(spec);
  env.GUARD_TEST_FIXTURE_ROOT = FIXTURE_ROOT;
  if (preloads.length > 0) env.NODE_OPTIONS = preloads.map((path) => `--import=${path}`).join(' ');
  const [command, args] = direct ? [entry, []] : [process.execPath, [entry]];
  return new Promise((resolvePromise) => {
    const child = spawn(command, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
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
    child.on('close', (code, signal) => {
      clearTimeout(timer);
      resolvePromise({ code, signal, stdout, stderr, result: parseHarnessOutput(stdout) });
    });
  });
}

/** Last non-empty stdout line of the stand-in, parsed. */
function parseHarnessOutput(stdout) {
  const lines = stdout
    .trim()
    .split('\n')
    .filter((line) => line.trim() !== '');
  if (lines.length === 0) return null;
  try {
    return JSON.parse(lines[lines.length - 1]);
  } catch {
    return null;
  }
}

function assertChildRan(child, label) {
  assert.equal(child.code, 0, `${label} exited ${child.code} (signal ${child.signal}): ${child.stderr}`);
  assert.notEqual(child.result, null, `${label} produced no harness result: ${child.stderr}`);
}

function firstAttempt(child) {
  assert.ok(Array.isArray(child.result?.attempts) && child.result.attempts.length >= 1);
  return child.result.attempts[0];
}

/** Read content and identity from one open file description. */
function readObserved(path) {
  const fd = openSync(path, 'r');
  try {
    const stats = fstatSync(fd);
    return { content: readFileSync(fd, 'utf8'), ino: stats.ino };
  } finally {
    closeSync(fd);
  }
}

/** Every event the guard wrote, parsed. Names are ordered for stable messages. */
function readEvents(attemptDir) {
  const eventsDir = join(attemptDir, 'events');
  let names;
  try {
    names = readdirSync(eventsDir);
  } catch (error) {
    if (error.code === 'ENOENT') return [];
    throw error;
  }
  return names
    .sort()
    .map((name) => JSON.parse(readObserved(join(eventsDir, name)).content));
}

function summarize(events) {
  return {
    loaded: events.filter((event) => event.kind === 'loaded'),
    admitted: events.filter((event) => event.kind === 'admitted'),
    denied: events.filter((event) => event.kind === 'denied'),
  };
}

function readMarker(attemptDir) {
  const markerPath = join(attemptDir, 'evidence-failed');
  try {
    return JSON.parse(readObserved(markerPath).content);
  } catch (error) {
    if (error.code === 'ENOENT') return null;
    throw error;
  }
}

function restoreAttemptDir(attemptDir) {
  const eventsDir = join(attemptDir, 'events');
  if (existsSync(eventsDir)) chmodSync(eventsDir, 0o700);
  chmodSync(attemptDir, 0o700);
}

function listAttemptFiles(attemptDir) {
  const files = readdirSync(attemptDir, { withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => join(attemptDir, entry.name));
  const eventsDir = join(attemptDir, 'events');
  if (existsSync(eventsDir)) {
    for (const name of readdirSync(eventsDir)) files.push(join(eventsDir, name));
  }
  return files;
}

function singleSpec(url, overrides = {}) {
  return { mode: 'single', url, method: 'POST', body: '{"model":"deepseek-chat"}', ...overrides };
}


test('one dsh-runtime POST is admitted, forwarded opaque, and recorded', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const secretHeader = 'Bearer guard-test-secret-9f3a';
    const secretBody =
      '{"model":"deepseek-chat","messages":[{"role":"user","content":"guard-test-body-7c1d"}]}';
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: {
        mode: 'single',
        url: endpoint.url,
        method: 'POST',
        headers: {
          authorization: secretHeader,
          'x-test-marker': 'marker-1',
          'content-type': 'application/json',
        },
        body: secretBody,
      },
    });
    assertChildRan(child, 'single');

    assert.equal(child.stdout.trim().split('\n').length, 1, child.stdout);
    assert.equal(/nexus/i.test(child.stderr), false, child.stderr);

    const attempt = firstAttempt(child);
    assert.equal(attempt.status, 200);
    assert.equal(attempt.redirected, false);
    assert.match(attempt.text, /READY/);

    assert.equal(endpoint.requests.length, 1);
    assert.equal(endpoint.requests[0].method, 'POST');
    assert.equal(endpoint.requests[0].target, MODEL_TARGET);
    assert.equal(endpoint.requests[0].headers.authorization, secretHeader);
    assert.equal(endpoint.requests[0].headers['x-test-marker'], 'marker-1');
    assert.equal(endpoint.requests[0].body, secretBody);

    const transport = child.result.transport;
    assert.equal(transport.dispatches, 1);
    assert.equal(transport.first.urlSameValue, true);
    assert.equal(transport.first.initIsForwardedCopy, true);
    assert.equal(transport.first.headersSameRef, true);
    assert.equal(transport.first.bodySameRef, true);
    assert.equal(transport.first.signalSameRef, true);
    assert.equal(transport.first.redirectValue, 'error');
    assert.equal(transport.first.methodValue, 'POST');

    const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(denied.length, 0);
    assert.equal(admitted.length, 1);
    assert.equal(loaded.length, 1);
    assert.equal(loaded[0].schema, EVENT_SCHEMA);
    assert.equal(loaded[0].runtime, 'dsh');
    assert.equal(loaded[0].category, LOADED_CATEGORY);
    assert.deepEqual(loaded[0].problems, []);
    assert.equal(admitted[0].runtime, 'dsh');
    assert.equal(admitted[0].category, ADMITTED_CATEGORY);
    assert.equal(existsSync(join(attemptDir, 'spent')), true);
  });
});


test(
  'the spent token, its directory and its parent entry are synced before the admission is acknowledged',
  { skip: process.platform === 'win32' },
  async () => {
    await withEndpoint('ok', async (endpoint) => {
      const attemptDir = makeAttemptDir();
      const eventsDir = join(attemptDir, 'events');
      const child = await runGuardChild({
        attemptDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(endpoint.url),
        preloads: [SYNC_SPY_PATH, GUARD_PATH],
      });
      assertChildRan(child, 'sync');
      assert.equal(firstAttempt(child).status, 200);

      // Every write the guard reports as recorded is synced, in this order: the
      // startup chain (the `events` entry, the attempt directory's entry and
      // its parent entry), the loaded record (file, then directory), the slot
      // (file, then both directory entries), and only then the admitted record
      // (file, then directory) — all before the dispatch.
      const trace = child.result.trace;
      assert.deepEqual(
        trace.map((entry) => entry.kind),
        ['sync', 'sync', 'sync', 'sync', 'sync', 'sync', 'sync', 'sync', 'sync', 'dispatch'],
        JSON.stringify(trace),
      );
      // the durable chain starts here, before the first record exists: the
      // attempt directory entry (which carries `events`) and its parent entry
      assert.deepEqual(trace.slice(0, 2), [
        { kind: 'sync', path: attemptDir },
        { kind: 'sync', path: dirname(attemptDir) },
      ]);
      assert.equal(trace[2].path.startsWith(join(eventsDir, 'loaded-')), true, JSON.stringify(trace));
      assert.equal(trace[2].path.endsWith('.json'), true);
      assert.equal(trace[3].path, eventsDir);
      assert.deepEqual(trace.slice(4, 7), [
        { kind: 'sync', path: join(attemptDir, 'spent') },
        { kind: 'sync', path: attemptDir },
        { kind: 'sync', path: dirname(attemptDir) },
      ]);
      assert.equal(trace[7].path.startsWith(join(eventsDir, 'admitted-')), true, JSON.stringify(trace));
      assert.equal(trace[8].path, eventsDir);
    });
  },
);

test(
  'a short write of the spent token is completed before the sync',
  async () => {
    await withEndpoint('ok', async (endpoint) => {
      const attemptDir = makeAttemptDir();
      const child = await runGuardChild({
        attemptDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(endpoint.url),
        preloads: [SHORT_WRITE_PATH, GUARD_PATH],
      });
      assertChildRan(child, 'short-write');
      assert.equal(firstAttempt(child).status, 200);
      assert.equal(endpoint.requests.length, 1);

      const entries = child.result.trace;
      const kinds = entries.map((entry) => entry.kind);
      const writes = entries.filter((entry) => entry.kind === 'write');
      const syncs = entries.filter((entry) => entry.kind === 'sync');
      assert.ok(writes.length >= 2, JSON.stringify(entries));
      assert.equal(writes[0].wrote < writes[0].requested, true, JSON.stringify(entries));
      const spentSyncIndex = syncs.findIndex((entry) => entry.path === join(attemptDir, 'spent'));
      assert.equal(spentSyncIndex >= 0, true, JSON.stringify(entries));
      const firstSpentSync = entries.indexOf(syncs[spentSyncIndex]);
      const writtenBeforeSync = entries
        .slice(0, firstSpentSync)
        .filter((entry) => entry.kind === 'write')
        .reduce((total, entry) => total + entry.wrote, 0);
      assert.equal(writtenBeforeSync, writes[0].requested, JSON.stringify(entries));
      assert.equal(syncs.filter((entry) => entry.path === join(attemptDir, 'spent')).length, 1);
      if (process.platform !== 'win32') {
        // the slot's own record is synced before its directory entries
        assert.deepEqual(
          syncs.slice(spentSyncIndex, spentSyncIndex + 3).map((entry) => entry.path),
          [join(attemptDir, 'spent'), attemptDir, dirname(attemptDir)],
          JSON.stringify(entries),
        );
      }
      assert.equal(kinds.at(-1), 'dispatch', JSON.stringify(entries));
      const token = JSON.parse(readFileSync(join(attemptDir, 'spent'), 'utf8'));
      assert.equal(token.schema, SPENT_SCHEMA);
      assert.equal(token.category, ADMITTED_CATEGORY);
      assert.equal(typeof token.pid, 'number');
    });
  },
);

test(
  'a non-ASCII record survives byte-short writes',
  async () => {
    await withEndpoint('ok', async (endpoint) => {
      const attemptDir = makeAttemptDir();
      const child = await runGuardChild({
        attemptDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(endpoint.url),
        preloads: [NON_ASCII_SHORT_WRITE_PATH, GUARD_PATH],
      });
      assertChildRan(child, 'non-ascii-short-write');
      assert.equal(firstAttempt(child).status, 200);
      assert.equal(endpoint.requests.length, 1);

      // The writer reports bytes while the payload is UTF-16: mixing the two
      // would corrupt this token, whose category carries multi-byte characters
      // and is written three bytes at a time.
      const token = JSON.parse(readFileSync(join(attemptDir, 'spent'), 'utf8'));
      assert.equal(token.schema, SPENT_SCHEMA);
      assert.equal(token.category, `${ADMITTED_CATEGORY}\u00b7\u2713`);
      assert.equal(typeof token.pid, 'number');
      const writes = child.result.trace.filter((entry) => entry.kind === 'write');
      assert.ok(writes.length >= 2, JSON.stringify(child.result.trace));
      assert.equal(
        writes.every((entry) => entry.bytes > 0),
        true,
        JSON.stringify(child.result.trace),
      );
    });
  },
);

test(
  'a spent-token write that cannot complete denies without syncing or dispatching',
  async () => {
    await withEndpoint('ok', async (endpoint) => {
      const attemptDir = makeAttemptDir();
      const child = await runGuardChild({
        attemptDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: { ...singleSpec(endpoint.url), mode: 'sequence' },
        preloads: [STUCK_WRITE_PATH, GUARD_PATH],
      });
      assertChildRan(child, 'stuck-write');

      assert.equal(firstAttempt(child).error?.code, 'filesystem_error');
      const entries = child.result.trace;
      assert.equal(
        entries.some((entry) => entry.kind === 'sync' && entry.path === join(attemptDir, 'spent')),
        false,
        JSON.stringify(entries),
      );
      assert.equal(entries.some((entry) => entry.kind === 'dispatch'), false, JSON.stringify(entries));
      assert.equal(entries.filter((entry) => entry.kind === 'write').length, 1, JSON.stringify(entries));
      assert.equal(endpoint.requests.length, 0);
      assert.equal(existsSync(join(attemptDir, 'spent')), true);
      assert.equal(statSync(join(attemptDir, 'spent')).size, 0);
      assert.equal(child.result.attempts[1].error?.code, 'attempt_already_spent');
      const events = summarize(readEvents(attemptDir));
      assert.equal(events.admitted.length, 0);
      assert.deepEqual(
        events.denied.map((event) => event.category).sort(),
        ['attempt_already_spent', 'filesystem_error'],
      );
    });
  },
);


test('a second request in the same process is denied and never dispatched', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: { ...singleSpec(endpoint.url), mode: 'sequence' },
    });
    assertChildRan(child, 'sequence');
    assert.equal(firstAttempt(child).status, 200);
    assert.equal(child.result.attempts[1].error?.code, 'attempt_already_spent');
    assert.equal(child.result.transport.dispatches, 1);
    assert.equal(endpoint.requests.length, 1);

    const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(loaded.length, 1);
    assert.equal(admitted.length, 1);
    assert.equal(denied.length, 1);
    assert.equal(denied[0].category, 'attempt_already_spent');
  });
});

test('two concurrent calls in one process admit exactly one', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: { ...singleSpec(endpoint.url), mode: 'concurrent' },
    });
    assertChildRan(child, 'concurrent');
    const statuses = child.result.attempts.map((attempt) => attempt.status ?? null);
    assert.equal(statuses.filter((status) => status === 200).length, 1);
    assert.equal(
      child.result.attempts.filter((attempt) => attempt.error?.code === 'attempt_already_spent').length,
      1,
    );
    assert.equal(child.result.transport.dispatches, 1);
    assert.equal(endpoint.requests.length, 1);
    assert.equal(summarize(readEvents(attemptDir)).admitted.length, 1);
  });
});

test('two child processes racing on one attempt admit exactly one', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const options = {
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    };
    const [a, b] = await Promise.all([runGuardChild(options), runGuardChild(options)]);
    assertChildRan(a, 'racer-a');
    assertChildRan(b, 'racer-b');

    const outcomes = [a, b].map(firstAttempt);
    assert.equal(outcomes.filter((outcome) => outcome.status === 200).length, 1);
    assert.equal(
      outcomes.filter((outcome) => outcome.error?.code === 'attempt_already_spent').length,
      1,
    );
    assert.equal(endpoint.requests.length, 1);
    assert.deepEqual(
      [a.result.transport.dispatches, b.result.transport.dispatches].sort((x, y) => x - y),
      [0, 1],
    );

    const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(loaded.length, 2);
    assert.equal(admitted.length, 1);
    assert.equal(denied.length, 1);
    assert.equal(denied[0].category, 'attempt_already_spent');
    assert.equal(existsSync(join(attemptDir, 'spent')), true);
  });
});

test('a second launch cannot reset a spent attempt', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const options = {
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    };
    const first = await runGuardChild(options);
    assertChildRan(first, 'launch-1');
    assert.equal(firstAttempt(first).status, 200);

    const spentPath = join(attemptDir, 'spent');
    const before = readObserved(spentPath);

    const second = await runGuardChild(options);
    assertChildRan(second, 'launch-2');
    assert.equal(firstAttempt(second).error?.code, 'attempt_already_spent');
    assert.equal(second.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 1);

    const after = readObserved(spentPath);
    assert.deepEqual(after, before, 'the slot was rewritten or replaced by the second launch');

    const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(loaded.length, 2);
    assert.equal(admitted.length, 1);
    assert.equal(denied.length, 1);
  });
});

test('attempt-directory type is checked on the opened directory', { skip: process.platform === 'win32' }, async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const swapPath = join(FIXTURE_ROOT, 'attempt-dir-fstat.mjs');
    writeFileSync(swapPath, `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
const fstatSync = fs.fstatSync;
fs.fstatSync = (fd, ...rest) => {
  const stats = fstatSync(fd, ...rest);
  return stats.isDirectory() ? new fs.Stats() : stats;
};
syncBuiltinESMExports();
`);
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, swapPath, GUARD_PATH],
    });
    assertChildRan(child, 'attempt-dir-fstat');
    assert.equal(firstAttempt(child).error?.code, 'attempt_dir_missing');
    assert.equal(child.result.transport.dispatches, 0);
  });
});

test('Windows attempt-directory validation keeps the ACL trust gate reachable', { skip: process.platform === 'win32' }, async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, windowsAclPath('allowed'), GUARD_PATH],
    });
    assertChildRan(child, 'windows-attempt-dir');
    assert.equal(firstAttempt(child).status, 200);
    assert.equal(child.result.trace.filter((entry) => entry.kind === 'acl-exec').length, 1);
  });
});

test('marker presence comes from opening the marker itself', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const preload = join(FIXTURE_ROOT, 'marker-open.mjs');
    writeFileSync(preload, `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { join } from 'node:path';
const marker = join(process.env.NEXUS_WORKFLOW_ATTEMPT_DIR, 'evidence-failed');
const existsSync = fs.existsSync;
fs.existsSync = (path) => String(path) === marker ? false : existsSync(path);
const writeFileSync = fs.writeFileSync;
fs.writeFileSync = (path, ...rest) => String(path) === marker && existsSync(marker)
  ? undefined
  : writeFileSync(path, ...rest);
writeFileSync(marker, JSON.stringify({
  schema: 'nexus-request-guard-evidence-failed/1',
  reason: 'event_write_failed', kind: null, pid: 1, at: '1970-01-01T00:00:00.000Z',
}));
syncBuiltinESMExports();
`);
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, preload, GUARD_PATH],
    });
    assertChildRan(child, 'marker-open');
    assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed');
    assert.equal(child.result.transport.dispatches, 0);
  });
});

test('PowerShell trust is checked on the Windows path observation', { skip: process.platform === 'win32' }, async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const swapPath = join(FIXTURE_ROOT, 'powershell-swap.mjs');
    writeFileSync(swapPath, `import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import { join } from 'node:path';
const root = process.env.SystemRoot;
const target = join(root, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
const statSync = fs.statSync;
fs.statSync = (path, ...rest) => {
  const stats = statSync(path, ...rest);
  return String(path) === target && stats.isFile() ? new fs.Stats() : stats;
};
syncBuiltinESMExports();
`);
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, windowsAclPath('allowed'), swapPath, GUARD_PATH],
    });
    assertChildRan(child, 'powershell-swap');
    assert.equal(firstAttempt(child).error?.code, 'attempt_dir_insecure');
    assert.equal(child.result.trace.filter((entry) => entry.kind === 'acl-exec').length, 0);
  });
});

test('evidence content and inode come from the same open file', () => {
  const dir = makeAttemptDir();
  const path = join(dir, 'observed');
  writeFileSync(path, 'original');
  const originalIno = statSync(path).ino;
  const originalFstat = fs.fstatSync;
  const replacement = join(dir, 'replacement');
  writeFileSync(replacement, 'replacement');
  try {
    fs.fstatSync = () => {
      const fd = openSync(path, 'r');
      const stats = originalFstat(fd);
      closeSync(fd);
      renameSync(replacement, path);
      return stats;
    };
    syncBuiltinESMExports();
    const observed = readObserved(path);
    assert.equal(observed.content, 'original');
    assert.equal(observed.ino, originalIno);
    assert.notEqual(observed.ino, statSync(path).ino);
  } finally {
    fs.fstatSync = originalFstat;
    syncBuiltinESMExports();
  }
});

test('a fresh attempt directory is a fresh budget', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const options = (attemptDir) => ({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    const first = await runGuardChild(options(makeAttemptDir()));
    const second = await runGuardChild(options(makeAttemptDir()));
    assertChildRan(first, 'attempt-1');
    assertChildRan(second, 'attempt-2');
    assert.equal(firstAttempt(first).status, 200);
    assert.equal(firstAttempt(second).status, 200);
    assert.equal(first.result.transport.dispatches, 1);
    assert.equal(second.result.transport.dispatches, 1);
    assert.equal(endpoint.requests.length, 2);
  });
});


test('a 302 answer is not followed, so it cannot become a second request', async () => {
  await withEndpoint('redirect302', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(child, 'redirect');
    const attempt = firstAttempt(child);
    assert.equal(attempt.status, undefined);
    assert.equal(typeof attempt.error?.message, 'string');

    assert.deepEqual(
      endpoint.requests.map((request) => request.target),
      [MODEL_TARGET],
    );
    assert.equal(child.result.transport.dispatches, 1);
    assert.equal(child.result.transport.first.redirectValue, 'error');

    const { admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(admitted.length, 1);
    assert.equal(denied.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), true);
  });
});

test('a 429 answer is reported as itself, is not retried, and keeps the slot spent', async () => {
  await withEndpoint('status429', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const options = {
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    };
    const child = await runGuardChild(options);
    assertChildRan(child, 'rate-limited');
    const attempt = firstAttempt(child);
    assert.equal(attempt.status, 429);
    assert.match(attempt.text, /rate limited/);
    assert.equal(child.result.transport.dispatches, 1);
    assert.equal(endpoint.requests.length, 1);

    const { admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(admitted.length, 1);
    assert.equal(denied.length, 0);

    const second = await runGuardChild(options);
    assertChildRan(second, 'rate-limited-second');
    assert.equal(firstAttempt(second).error?.code, 'attempt_already_spent');
    assert.equal(endpoint.requests.length, 1);
  });
});

test('a connection reset spends the authorization and is never retried', async () => {
  await withEndpoint('reset', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const options = {
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    };
    const child = await runGuardChild(options);
    assertChildRan(child, 'reset');
    const attempt = firstAttempt(child);
    assert.equal(attempt.status, undefined);
    assert.equal(typeof attempt.error?.message, 'string');
    assert.equal(endpoint.requests.length, 1);
    assert.equal(child.result.transport.dispatches, 1);

    const { admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(admitted.length, 1);
    assert.equal(denied.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), true);

    const second = await runGuardChild(options);
    assertChildRan(second, 'reset-second');
    assert.equal(firstAttempt(second).error?.code, 'attempt_already_spent');
    assert.equal(endpoint.requests.length, 1);
  });
});


test('an unexpected endpoint is denied before any network and spends nothing', async () => {
  await withEndpoint('ok', async (endpoint) => {
    await withEndpoint('ok', async (otherOrigin) => {
      const attemptDir = makeAttemptDir();
      const child = await runGuardChild({
        attemptDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(otherOrigin.url),
      });
      assertChildRan(child, 'other-origin');
      assert.equal(firstAttempt(child).error?.code, 'unexpected_url');
      assert.equal(child.result.transport.dispatches, 0);
      assert.equal(endpoint.requests.length, 0);
      assert.equal(otherOrigin.requests.length, 0);
      const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
      assert.equal(loaded.length, 1);
      assert.equal(admitted.length, 0);
      assert.equal(denied.length, 1);
      assert.equal(denied[0].category, 'unexpected_url');
      assert.equal(denied[0].runtime, 'dsh');
      assert.equal(existsSync(join(attemptDir, 'spent')), false, 'a denial must not spend the slot');

      const probeDir = makeAttemptDir();
      const probe = await runGuardChild({
        attemptDir: probeDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: { ...singleSpec(endpoint.url), mode: 'url', otherUrl: `${endpoint.origin}/models` },
      });
      assertChildRan(probe, 'models-probe');
      assert.equal(firstAttempt(probe).error?.code, 'unexpected_url');
      assert.equal(probe.result.transport.dispatches, 0);
      assert.equal(endpoint.requests.length, 0);
      assert.equal(existsSync(join(probeDir, 'spent')), false);
    });
  });
});

test('a non-POST method on the exact endpoint is denied', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: { mode: 'method', url: endpoint.url, method: 'GET' },
    });
    assertChildRan(child, 'wrong-method');
    assert.equal(firstAttempt(child).error?.code, 'unexpected_method');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);
    const { admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(admitted.length, 0);
    assert.equal(denied.length, 1);
    assert.equal(denied[0].category, 'unexpected_method');
    assert.equal(existsSync(join(attemptDir, 'spent')), false);
  });
});

test('a foreign runtime is denied and never dispatched', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: DOMAIN_ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(child, 'foreign-runtime');
    assert.equal(firstAttempt(child).error?.code, 'foreign_runtime');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);

    const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(loaded.length, 1);
    assert.equal(loaded[0].runtime, 'other');
    assert.equal(admitted.length, 0);
    assert.equal(denied.length, 1);
    assert.equal(denied[0].runtime, 'other');
    assert.equal(denied[0].category, 'foreign_runtime');
    assert.equal(existsSync(join(attemptDir, 'spent')), false);
  });
});

test('a symlinked launch of the recorded entry is still the dsh runtime', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      entry: LINKED_ENTRY_PATH,
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(child, 'symlinked-entry');
    assert.equal(firstAttempt(child).status, 200);
    const { loaded, admitted } = summarize(readEvents(attemptDir));
    assert.equal(loaded.length, 1);
    assert.equal(loaded[0].runtime, 'dsh');
    assert.equal(admitted.length, 1);
  });
});

test('the real launch shape (executable entry, node shebang) is guarded the same way', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      entry: SHEBANG_ENTRY_PATH,
      direct: true,
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: SHEBANG_ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(child, 'shebang-entry');
    assert.equal(firstAttempt(child).status, 200);
    assert.equal(endpoint.requests.length, 1);
    assert.equal(child.result.transport.dispatches, 1);
    const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(loaded.length, 1);
    assert.equal(loaded[0].runtime, 'dsh');
    assert.equal(admitted.length, 1);
    assert.equal(denied.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), true);
  });
});

test('a child process inside the installed package tree is denied as package_child_runtime', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      entry: PACKAGE_CHILD_PATH,
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: PACKAGE_ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(child, 'package-child');
    assert.equal(firstAttempt(child).error?.code, 'package_child_runtime');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);

    const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(loaded.length, 1);
    assert.equal(loaded[0].runtime, 'other');
    assert.equal(admitted.length, 0);
    assert.equal(denied.length, 1);
    assert.equal(denied[0].runtime, 'other');
    assert.equal(denied[0].category, 'package_child_runtime');
    assert.equal(existsSync(join(attemptDir, 'spent')), false);
  });
});

test('the guard refuses to run when the ceiling cannot be locked', async () => {
  await withEndpoint('ok', async (endpoint) => {
    for (const [label, lockPreload] of [
      ['nonconfigurable-writable', LOCK_FETCH_PATH],
      ['frozen', FREEZE_FETCH_PATH],
    ]) {
      const attemptDir = makeAttemptDir();
      const child = await runGuardChild({
        attemptDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(endpoint.url),
        preloads: [SPY_PATH, lockPreload, GUARD_PATH],
      });
      assert.equal(child.result, null, `${label}: the guard let the child run`);
      assert.equal(child.code, 78, `${label}: exit ${child.code} (signal ${child.signal})`);
      assert.equal(endpoint.requests.length, 0, `${label}: something was dispatched`);

      const marker = readMarker(attemptDir);
      assert.notEqual(marker, null, `${label}: no integrity marker`);
      assert.equal(marker.schema, MARKER_SCHEMA, label);
      assert.equal(marker.reason, 'fetch_not_replaceable', label);
      assert.equal(marker.kind, null, label);

      const events = summarize(readEvents(attemptDir));
      assert.equal(events.admitted.length, 0, label);
      assert.equal(existsSync(join(attemptDir, 'spent')), false, label);
    }
  });
});

test('an unrecordable denial is terminal for the attempt, not a silent zero-denial pass', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: { ...singleSpec(endpoint.url), mode: 'sequence-chmod-events' },
    });
    restoreAttemptDir(attemptDir);
    assertChildRan(child, 'unrecordable-denial');

    assert.equal(firstAttempt(child).status, 200);
    assert.equal(endpoint.requests.length, 1);
    assert.equal(child.result.transport.dispatches, 1);
    assert.equal(child.result.attempts[1].error?.code, 'attempt_already_spent');

    const events = summarize(readEvents(attemptDir));
    assert.equal(events.admitted.length, 1);
    assert.equal(events.denied.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), true);
    const marker = readMarker(attemptDir);
    assert.notEqual(marker, null, 'a refused call left no trace at all');
    assert.equal(marker.schema, MARKER_SCHEMA);
    assert.equal(marker.reason, 'event_write_failed');
    assert.equal(marker.kind, 'denied');
    assert.equal(typeof marker.pid, 'number');
    assert.equal(typeof marker.at, 'string');
    assert.deepEqual(Object.keys(marker).sort(), ['at', 'kind', 'pid', 'reason', 'schema']);
    const markerText = readFileSync(join(attemptDir, 'evidence-failed'), 'utf8');
    for (const needle of [endpoint.url, endpoint.origin, '127.0.0.1', MODEL_TARGET, 'authorization']) {
      assert.equal(markerText.includes(needle), false, `marker contains ${needle}`);
    }
  });
});

test('when neither an event nor the marker can be written the child is terminated', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: { ...singleSpec(endpoint.url), mode: 'chmod-attempt-then-fetch' },
    });
    const marker = readMarker(attemptDir);
    restoreAttemptDir(attemptDir);

    assert.equal(marker, null, 'a marker should have been impossible here');
    assert.equal(child.result, null, 'the guard let the child continue');
    assert.equal(child.code, 78, `exit ${child.code} (signal ${child.signal})`);
    assert.equal(endpoint.requests.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), false);
  });
});

test('an unrecordable admission is never dispatched', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: { ...singleSpec(endpoint.url), mode: 'chmod-events-then-fetch' },
    });
    restoreAttemptDir(attemptDir);
    assertChildRan(child, 'unrecordable-admission');

    assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);

    const events = summarize(readEvents(attemptDir));
    assert.equal(events.loaded.length, 1);
    assert.equal(events.admitted.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), true);
    const marker = readMarker(attemptDir);
    assert.notEqual(marker, null, 'the unrecordable admission left no trace');
    assert.equal(marker.reason, 'event_write_failed');
    assert.equal(marker.kind, 'admitted');
  });
});

test('a loaded record that cannot be persisted taints the attempt and blocks dispatch', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    mkdirSync(join(attemptDir, 'events'), { mode: 0o700 });
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, LOCK_EVENTS_PATH, GUARD_PATH],
    });
    restoreAttemptDir(attemptDir);
    assertChildRan(child, 'locked-events');

    assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), false);
    const events = summarize(readEvents(attemptDir));
    assert.equal(events.loaded.length, 0);
    assert.equal(events.admitted.length, 0);
    const marker = readMarker(attemptDir);
    assert.notEqual(marker, null, 'the unrecordable handshake left no trace');
    assert.equal(marker.reason, 'event_write_failed');
    assert.equal(marker.kind, 'loaded');
  });
});

test('an event record whose sync fails is not reported durable, so the attempt taints', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, FSYNC_FAIL_PATH, GUARD_PATH],
    });
    assertChildRan(child, 'fsync-fail');

    // The bytes were written and the file exists, but the unsynced record must
    // not be read as evidence: the handshake is reported failed and the attempt
    // is disqualified before anything reaches the transport.
    assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), false);
    const marker = readMarker(attemptDir);
    assert.notEqual(marker, null, 'the failed sync left no terminal trace');
    assert.equal(marker.schema, MARKER_SCHEMA);
    assert.equal(marker.reason, 'event_write_failed');
    assert.equal(marker.kind, 'loaded');
    assert.equal(child.result.attempts.length, 1);
  });
});

test(
  'a startup directory sync failure leaves durable disqualifying evidence',
  { skip: process.platform === 'win32' },
  async () => {
    await withEndpoint('ok', async (endpoint) => {
      for (const [name, mode, target] of STARTUP_FSYNC_CASES) {
        const attemptDir = makeAttemptDir();
        const child = await runGuardChild({
          attemptDir,
          allowedUrl: endpoint.url,
          dshRealpath: ENTRY_PATH,
          spec: singleSpec(endpoint.url),
          preloads: [SPY_PATH, startupFsyncPath(name), GUARD_PATH],
        });
        const label = `${target}-${mode}`;

        // The events channel never came up, so there is no event to record: the
        // marker is the durable disqualifier of the attempt.
        const marker = readMarker(attemptDir);
        assert.equal(existsSync(join(attemptDir, 'events')), true, label);
        assert.equal(existsSync(join(attemptDir, 'spent')), false, label);
        assert.equal(endpoint.requests.length, 0, label);

        if (mode === 'once') {
          // The marker's own chain — its entry, the attempt directory entry and
          // that directory's parent entry — is synced even though the load-time
          // sync failed, so the child is merely rejected from here on.
          assertChildRan(child, `startup-sync-${label}`);
          assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed', label);
          assert.equal(child.result.transport.dispatches, 0, label);
          assert.notEqual(marker, null, `${label}: the failed startup sync left no durable evidence`);
          assert.equal(marker.schema, MARKER_SCHEMA, label);
          assert.equal(marker.reason, 'event_write_failed', label);
          assert.equal(marker.kind, null, label);

          // The event channel survived the sync failure: the attempt can still
          // record why it was disqualified instead of leaving the marker alone.
          const events = summarize(readEvents(attemptDir));
          assert.equal(events.loaded.length, 1, label);
          assert.equal(events.admitted.length, 0, label);
          assert.equal(events.denied.length >= 1, true, label);
          assert.equal(
            events.loaded[0].problems.includes('events_dir_unsynced'),
            true,
            `${label}: ${JSON.stringify(events.loaded[0].problems)}`,
          );
          assert.equal(events.denied[0].category, 'evidence_write_failed', label);
        } else {
          // When even that chain cannot be synced there is no durable record
          // left, so the child must not continue at all.
          assert.equal(child.result, null, `${label}: the guard let the child continue`);
          assert.equal(child.code, 78, `${label}: exit ${child.code}`);
        }
      }
    });
  },
);

test(
  'a marker left by another process disqualifies a later process before any spend',
  { skip: process.platform === 'win32' },
  async () => {
    await withEndpoint('ok', async (endpoint) => {
      const attemptDir = makeAttemptDir();
      const spentPath = join(attemptDir, 'spent');
      const markerPath = join(attemptDir, 'evidence-failed');

      // 1. A process whose load-time directory sync fails leaves the marker.
      const author = await runGuardChild({
        attemptDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(endpoint.url),
        preloads: [SPY_PATH, startupFsyncPath('attempt-once'), GUARD_PATH],
      });
      assertChildRan(author, 'marker-author');
      assert.equal(firstAttempt(author).error?.code, 'evidence_write_failed');
      assert.notEqual(readMarker(attemptDir), null, 'the author left no marker');
      const markerBefore = readFileSync(markerPath, 'utf8');
      assert.equal(existsSync(spentPath), false);

      // 2. A clean process sharing the attempt must adopt that marker, before the
      // slot is created and before anything reaches the transport.
      const adopter = await runGuardChild({
        attemptDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(endpoint.url),
      });
      assertChildRan(adopter, 'marker-adopter');
      assert.equal(firstAttempt(adopter).error?.code, 'evidence_write_failed');
      assert.equal(adopter.result.transport.dispatches, 0);
      assert.equal(existsSync(spentPath), false);
      assert.equal(endpoint.requests.length, 0);
      assert.equal(readFileSync(markerPath, 'utf8'), markerBefore, 'the marker was rewritten');
      assert.equal(summarize(readEvents(attemptDir)).admitted.length, 0);
    });
  },
);

// Cross-platform: adoption only flushes the existing record, never rewrites it.
// On Windows the flush uses a write-access (non-truncating) handle because
// `FlushFileBuffers` refuses a read-only one; the record's bytes must not change.
test('a visible marker is adopted and never overwritten', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const adoptable = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir: adoptable,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, MARKER_SEED_PATH, GUARD_PATH],
    });
    assertChildRan(child, 'seeded-marker');
    assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);
    assert.equal(existsSync(join(adoptable, 'spent')), false);
    const marker = readMarker(adoptable);
    assert.notEqual(marker, null);
    assert.deepEqual(Object.keys(marker).sort(), ['at', 'kind', 'pid', 'reason', 'schema']);
    // the seeded record, not a rewritten one
    assert.equal(marker.pid, 1);
    assert.equal(marker.at, '1970-01-01T00:00:00.000Z');
  });
});

test(
  'a visible marker whose chain cannot be synced is not trusted',
  { skip: process.platform === 'win32' },
  async () => {
    await withEndpoint('ok', async (endpoint) => {
      const untrusted = makeAttemptDir();
      const brokenChild = await runGuardChild({
        attemptDir: untrusted,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(endpoint.url),
        preloads: [SPY_PATH, MARKER_SEED_BROKEN_PATH, GUARD_PATH],
      });
      assert.equal(brokenChild.result, null, 'the guard let the child continue');
      assert.equal(brokenChild.code, 78, `exit ${brokenChild.code}`);
      assert.equal(endpoint.requests.length, 0);
      assert.equal(existsSync(join(untrusted, 'spent')), false);
      assert.equal(readMarker(untrusted)?.pid, 1);
    });
  },
);

test('a marker appearing before an admission blocks the spend', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: { ...singleSpec(endpoint.url), mode: 'seed-marker-then-fetch' },
    });
    assertChildRan(child, 'mid-run-marker');

    // The marker appeared after this process loaded: the admission itself must
    // check it, so no slot is created and nothing is dispatched.
    assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), false);
    assert.equal(readMarker(attemptDir)?.pid, 1);
  });
});

test('a marker landing during the slot write keeps the slot spent and dispatches nothing', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, MARKER_RACE_PATH, GUARD_PATH],
    });
    assertChildRan(child, 'slot-race-marker');

    // The marker landed after the pre-spend check and while the slot was being
    // created: the slot stays spent (it is created and synced), nothing is
    // recorded as admitted, and nothing reaches the transport.
    assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), true);
    assert.equal(statSync(join(attemptDir, 'spent')).size > 0, true);
    assert.equal(readMarker(attemptDir)?.pid, 1, 'the landed marker was overwritten');
    assert.equal(summarize(readEvents(attemptDir)).admitted.length, 0);
  });
});

test('a marker landing during the admitted record write denies before the transport', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [SPY_PATH, MARKER_DURING_ADMITTED_PATH, GUARD_PATH],
    });
    assertChildRan(child, 'admitted-race-marker');

    // The marker landed while the admitted record was being synced, after the
    // pre-admission check: the slot is already spent, so the attempt is
    // disqualified and nothing reaches the transport.
    assert.equal(firstAttempt(child).error?.code, 'evidence_write_failed');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);
    assert.equal(existsSync(join(attemptDir, 'spent')), true);
    assert.equal(statSync(join(attemptDir, 'spent')).size > 0, true);
    assert.equal(readMarker(attemptDir)?.pid, 1, 'the landed marker was overwritten');
    // The admitted record is durable before the marker is seen; the attempt is
    // disqualified by the marker and the denial, never by a missing dispatch.
    const events = summarize(readEvents(attemptDir));
    assert.equal(events.admitted.length, 1);
    assert.equal(events.denied.length >= 1, true);
    assert.equal(events.denied.at(-1).category, 'evidence_write_failed');
  });
});

// POSIX-host simulation only: it needs symlink creation (unprivileged on some
// Windows hosts) and it overrides the platform, so a real win32 host is skipped.
test(
  'a simulated Windows ACL decides attempt-directory trust',
  { skip: process.platform === 'win32' },
  async () => {
    await withEndpoint('ok', async (endpoint) => {
      // The Windows path is exercised through the injected platform, a fake
      // SystemRoot and a stubbed ACL query — never a live Windows host, PATH or
      // working-directory `powershell.exe`, or a real script file.
      for (const [mode, denial, executes] of WINDOWS_ACL_CASES) {
        const attemptDir = makeAttemptDir();
        const requestsBefore = endpoint.requests.length;
        const child = await runGuardChild({
          attemptDir,
          allowedUrl: endpoint.url,
          dshRealpath: ENTRY_PATH,
          spec: singleSpec(endpoint.url),
          preloads: [SPY_PATH, windowsAclPath(mode), GUARD_PATH],
        });
        assertChildRan(child, `windows-acl-${mode}`);

        const execs = child.result.trace.filter((entry) => entry.kind === 'acl-exec');
        if (executes) {
          // Only the absolute system PowerShell may run, with the fixed encoded
          // command: no script file, and no attempt path in the command line.
          assert.equal(execs.length, 1, mode);
          const [exec] = execs;
          assert.equal(isAbsolute(exec.command), true, mode);
          assert.equal(
            exec.command.endsWith(
              sep + ['System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe'].join(sep),
            ),
            true,
            `${mode}: ${exec.command}`,
          );
          assert.deepEqual(exec.args.slice(0, 3), ['-NoProfile', '-NonInteractive', '-EncodedCommand'], mode);
          assert.equal(exec.args.includes('-File'), false, mode);
          assert.equal(exec.args.join(' ').includes(attemptDir), false, mode);
          assert.equal(exec.args.at(-1).length > 20, true, mode);
        } else {
          assert.equal(execs.length, 0, `${mode}: an untrusted executable was run`);
        }

        if (denial === null) {
          assert.equal(firstAttempt(child).status, 200, mode);
          assert.equal(endpoint.requests.length, requestsBefore + 1, mode);
          assert.equal(existsSync(join(attemptDir, 'spent')), true, mode);
          continue;
        }
        assert.equal(firstAttempt(child).error?.code, denial, mode);
        assert.equal(child.result.transport.dispatches, 0, mode);
        assert.equal(endpoint.requests.length, requestsBefore, mode);
        assert.equal(existsSync(join(attemptDir, 'spent')), false, mode);
      }
    });
  },
);

test('a missing global fetch is an unsupported transport, not a bypass', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
      preloads: [STRIP_PATH, GUARD_PATH],
    });
    assertChildRan(child, 'no-fetch');
    assert.equal(firstAttempt(child).error?.code, 'unsupported_transport');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);

    const { loaded, admitted, denied } = summarize(readEvents(attemptDir));
    assert.equal(admitted.length, 0);
    assert.equal(denied.length, 1);
    assert.equal(denied[0].category, 'unsupported_transport');
    assert.equal(loaded.length, 1);
    assert.ok(loaded[0].problems.includes('unsupported_transport'), JSON.stringify(loaded[0].problems));
    assert.equal(existsSync(join(attemptDir, 'spent')), false);
  });
});


test('an unusable guard environment fails closed without creating anything', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const missingUrlDir = makeAttemptDir();
    const missingUrl = await runGuardChild({
      attemptDir: missingUrlDir,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(missingUrl, 'missing-allowed-url');
    assert.equal(firstAttempt(missingUrl).error?.code, 'malformed_env');
    const missingUrlEvents = summarize(readEvents(missingUrlDir));
    assert.equal(missingUrlEvents.admitted.length, 0);
    assert.equal(missingUrlEvents.denied.length, 1);
    assert.equal(missingUrlEvents.denied[0].category, 'malformed_env');
    assert.ok(
      missingUrlEvents.loaded[0].problems.includes('env_missing:allowedUrl'),
      JSON.stringify(missingUrlEvents.loaded[0].problems),
    );
    assert.equal(existsSync(join(missingUrlDir, 'spent')), false);

    const wrongPathDir = makeAttemptDir();
    const wrongPathUrl = `${endpoint.origin}/models`;
    const wrongPath = await runGuardChild({
      attemptDir: wrongPathDir,
      allowedUrl: wrongPathUrl,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(wrongPathUrl),
    });
    assertChildRan(wrongPath, 'allowed-url-not-model-endpoint');
    assert.equal(firstAttempt(wrongPath).error?.code, 'malformed_env');
    assert.ok(
      summarize(readEvents(wrongPathDir)).loaded[0].problems.includes('allowed_url_not_model_endpoint'),
    );

    const queryDir = makeAttemptDir();
    const query = await runGuardChild({
      attemptDir: queryDir,
      allowedUrl: `${endpoint.url}?stream=true`,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(query, 'allowed-url-with-query');
    assert.equal(firstAttempt(query).error?.code, 'malformed_env');
    assert.ok(
      summarize(readEvents(queryDir)).loaded[0].problems.includes('allowed_url_has_query_or_fragment'),
    );

    const insecureTransportDir = makeAttemptDir();
    const cleartextUrl = 'http://0.0.0.0:1/chat/completions';
    const insecureTransport = await runGuardChild({
      attemptDir: insecureTransportDir,
      allowedUrl: cleartextUrl,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(cleartextUrl),
    });
    assertChildRan(insecureTransport, 'cleartext-selected-url');
    assert.equal(firstAttempt(insecureTransport).error?.code, 'malformed_env');
    assert.ok(
      summarize(readEvents(insecureTransportDir)).loaded[0].problems.includes(
        'allowed_url_insecure_transport',
      ),
    );
    assert.equal(existsSync(join(insecureTransportDir, 'spent')), false);

    const absentDir = join(makeAttemptDir(), 'never-created');
    const absent = await runGuardChild({
      attemptDir: absentDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(absent, 'missing-attempt-dir');
    assert.equal(firstAttempt(absent).error?.code, 'attempt_dir_missing');
    assert.equal(existsSync(absentDir), false, 'the guard created the attempt directory');

    // The owner-only mask is POSIX-only: Windows mode bits are synthetic, so
    // the guard relies on the platform's ACLs there instead of this check.
    if (process.platform !== 'win32') {
      const insecureDir = makeAttemptDir();
      chmodSync(insecureDir, 0o755);
      const insecure = await runGuardChild({
        attemptDir: insecureDir,
        allowedUrl: endpoint.url,
        dshRealpath: ENTRY_PATH,
        spec: singleSpec(endpoint.url),
      });
      assertChildRan(insecure, 'insecure-attempt-dir');
      assert.equal(firstAttempt(insecure).error?.code, 'attempt_dir_insecure');
      assert.equal(existsSync(join(insecureDir, 'spent')), false);
    }

    const relative = await runGuardChild({
      attemptDir: 'nexus-relative-attempt',
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: singleSpec(endpoint.url),
    });
    assertChildRan(relative, 'relative-attempt-dir');
    assert.equal(firstAttempt(relative).error?.code, 'attempt_dir_missing');

    assert.equal(endpoint.requests.length, 0);
  });
});

test('the ceiling cannot be replaced and keeps denying after a tamper attempt', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: {
        mode: 'tamper',
        url: endpoint.url,
        otherUrl: `${endpoint.origin}/models`,
        method: 'POST',
        body: '{"model":"deepseek-chat"}',
      },
    });
    assertChildRan(child, 'tamper');
    const tamper = child.result.attempts.find((attempt) => attempt.label === 'tamper');
    assert.notEqual(tamper, undefined);
    assert.equal(tamper.assignThrew, null, 'a polyfill-style assignment must not crash the process');
    assert.equal(typeof tamper.defineThrew, 'string');
    assert.equal(typeof tamper.deleteThrew, 'string');
    assert.equal(tamper.configurable, false);
    assert.equal(tamper.stillFunction, true);

    const after = child.result.attempts.find((attempt) => attempt.label === 'after-tamper');
    assert.equal(after.error?.code, 'unexpected_url');
    assert.equal(child.result.transport.dispatches, 0);
    assert.equal(endpoint.requests.length, 0);
  });
});

test('guard evidence carries no secret, no URL and only the contract fields', async () => {
  await withEndpoint('ok', async (endpoint) => {
    const attemptDir = makeAttemptDir();
    const secretHeader = 'Bearer guard-test-secret-2b7f';
    const secretBody =
      '{"model":"deepseek-chat","messages":[{"role":"user","content":"guard-test-body-5e91"}]}';
    const child = await runGuardChild({
      attemptDir,
      allowedUrl: endpoint.url,
      dshRealpath: ENTRY_PATH,
      spec: {
        ...singleSpec(endpoint.url),
        mode: 'sequence',
        headers: { authorization: secretHeader, 'content-type': 'application/json' },
        body: secretBody,
      },
    });
    assertChildRan(child, 'evidence');

    assert.equal(endpoint.requests.length, 1);
    assert.equal(endpoint.requests[0].headers.authorization, secretHeader);
    assert.equal(endpoint.requests[0].body, secretBody);

    const forbidden = [
      secretHeader,
      'guard-test-secret-2b7f',
      'guard-test-body-5e91',
      endpoint.url,
      endpoint.origin,
      '127.0.0.1',
      MODEL_TARGET,
      'authorization',
      'Bearer',
      'messages',
      'deepseek-chat',
    ];
    const files = listAttemptFiles(attemptDir);
    assert.ok(files.length >= 4, `expected slot + events, found ${files.join(', ')}`);
    for (const file of files) {
      const text = readFileSync(file, 'utf8');
      for (const needle of forbidden) {
        assert.equal(text.includes(needle), false, `${file} contains ${needle}: ${text}`);
      }
    }

    const eventNames = readdirSync(join(attemptDir, 'events'));
    assert.ok(eventNames.length >= 3);
    for (const name of eventNames) {
      assert.match(name, /^(loaded|admitted|denied)-\d+-\d+-[0-9a-f]{8}\.json$/, name);
    }
    const events = readEvents(attemptDir);
    assert.equal(events.length, eventNames.length);
    for (const event of events) {
      assert.equal(event.schema, EVENT_SCHEMA);
      assert.ok(['loaded', 'admitted', 'denied'].includes(event.kind));
      assert.ok(['dsh', 'other'].includes(event.runtime));
      assert.equal(typeof event.at, 'string');
      const keys = Object.keys(event).sort();
      if (event.kind === 'loaded') {
        assert.deepEqual(keys, ['at', 'category', 'kind', 'problems', 'runtime', 'schema']);
      } else {
        assert.deepEqual(keys, ['at', 'category', 'kind', 'runtime', 'schema']);
      }
      if (event.kind === 'loaded') assert.equal(event.category, LOADED_CATEGORY);
      if (event.kind === 'admitted') assert.equal(event.category, ADMITTED_CATEGORY);
      if (event.kind === 'denied') assert.ok(DENIED_CATEGORIES.has(event.category));
    }

    const spent = JSON.parse(readFileSync(join(attemptDir, 'spent'), 'utf8'));
    assert.deepEqual(Object.keys(spent).sort(), ['at', 'category', 'pid', 'schema']);
    assert.equal(spent.schema, SPENT_SCHEMA);
    assert.equal(spent.category, ADMITTED_CATEGORY);
  });
});
