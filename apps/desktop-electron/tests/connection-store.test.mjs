#!/usr/bin/env node
/**
 *
 * Defends D-18 against the legacy-host behavior: the secret is never read
 * back to the renderer projection, there is NO plaintext write fallback,
 * failed encryption is non-destructive, clear removes material and never
 * reimports, and the one-time legacy import encrypts before switching
 * stores. `safeStorage` is stubbed at the store boundary (headless Node
 * has no Electron keychain); the stub preserves the safeStorage contract
 * (isEncryptionAvailable / encryptString / decryptString).
 *
 *   node --test apps/desktop-electron/tests/connection-store.test.mjs
 */
import assert from 'node:assert/strict';
import {
  chmodSync,
  chownSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { publishDocument, parseNativeCoreError } from '@42ch/nexus-native';
import { ConnectionStore, linkTargetParts } from '../dist/connection-store.js';
import { errorCode, errorMessage } from '../dist/desktop-contract.js';

const ENDPOINT = 'https://daemon.example.com:8443';

function xorCipher(key) {
  return {
    isEncryptionAvailable: () => true,
    encryptString(plain) {
      const buf = Buffer.from(plain, 'utf8');
      const out = new Uint8Array(buf.length + 1);
      out[0] = key;
      for (let i = 0; i < buf.length; i++) out[i + 1] = buf[i] ^ key;
      return out;
    },
    decryptString(data) {
      if (data[0] !== key) throw new Error('wrong key');
      const out = Buffer.alloc(data.length - 1);
      for (let i = 1; i < data.length; i++) out[i - 1] = data[i] ^ key;
      return out.toString('utf8');
    },
  };
}

const unavailableStorage = {
  isEncryptionAvailable: () => false,
  encryptString() {
    throw new Error('encryption unavailable');
  },
  decryptString() {
    throw new Error('encryption unavailable');
  },
};

const encryptOnlyStorage = {
  isEncryptionAvailable: () => true,
  encryptString: (plain) => xorCipher(0x5a).encryptString(plain),
  decryptString() {
    throw new Error('ciphertext is not decryptable');
  },
};

function makeDeps(t, overrides = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'nexus-conn-store-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return {
    filePath: join(dir, 'connection-config.enc'),
    storage: xorCipher(0x5a),
    ...overrides,
  };
}

const BASE_CONFIG = { endpointUrl: ENDPOINT, hasApiKey: true, active: true };

function holdNextPublication(t) {
  let armed = null;
  const deps = makeDeps(t, {
    publish: async (path, contents) => {
      if (armed !== null) {
        const pending = armed;
        armed = null;
        pending.started();
        await pending.released;
      }
      return publishDocument(path, contents);
    },
  });
  return {
    deps,
    arm() {
      let release = () => {};
      let started = () => {};
      const released = new Promise((resolve) => {
        release = resolve;
      });
      const began = new Promise((resolve) => {
        started = resolve;
      });
      armed = { released, started };
      return { started: began, release };
    },
  };
}

function foreignGroup() {
  const egid = process.getegid?.();
  return process.getgroups?.().find((gid) => gid !== egid) ?? null;
}


test('saved config round-trips as a redacted projection; secret never read back', async (t) => {
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  const returned = await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  assert.equal(returned.endpointUrl, ENDPOINT);
  assert.equal(returned.hasApiKey, true);
  assert.ok(!('apiKey' in returned), 'projection must not contain the key');
  const loaded = await store.get();
  assert.equal(loaded?.endpointUrl, ENDPOINT);
  assert.equal(loaded?.hasApiKey, true);
  assert.ok(!loaded || !('apiKey' in loaded));

  const onDisk = readFileSync(deps.filePath, 'utf8');
  assert.ok(!onDisk.includes('sk-live-secret'), 'plaintext key must never hit disk');
  assert.ok(onDisk.includes('credential'));

  const auth = store.getAuth();
  assert.equal(auth?.endpointOrigin, 'https://daemon.example.com:8443');
  assert.equal(auth?.apiKey, 'sk-live-secret');
});

test('inactive config yields no main-side auth', async (t) => {
  const store = await ConnectionStore.open(makeDeps(t));
  await store.set({ ...BASE_CONFIG, active: false }, { action: 'replace', value: 'sk-1' });
  assert.equal(store.getAuth(), null);
});

test('credential keep retains the key only for the same endpoint', async (t) => {
  const store = await ConnectionStore.open(makeDeps(t));
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-1' });
  const kept = await store.set(
    { endpointUrl: ENDPOINT, hasApiKey: true, active: true },
    { action: 'keep' },
  );
  assert.equal(kept.hasApiKey, true);
  assert.equal(store.getAuth()?.apiKey, 'sk-1');

  const moved = await store.set(
    { endpointUrl: 'https://other.example.com', hasApiKey: true },
    { action: 'keep' },
  );
  assert.equal(moved.hasApiKey, false);
  assert.equal(store.getAuth(), null);
});

test('empty replace explicitly clears the credential', async (t) => {
  const store = await ConnectionStore.open(makeDeps(t));
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-1' });
  const cleared = await store.set({ ...BASE_CONFIG }, { action: 'replace', value: '' });
  assert.equal(cleared.hasApiKey, false);
  assert.equal(store.getAuth(), null);
});


test('encryption unavailable: set fails with structured error and writes nothing', async (t) => {
  const deps = makeDeps(t, { storage: unavailableStorage });
  const store = await ConnectionStore.open(deps);
  await assert.rejects(
    () => store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-1' }),
    (err) => errorCode(err) === 'secure_storage_unavailable',
  );
  assert.equal(existsSync(deps.filePath), false, 'no file may be written without encryption');
  assert.equal(await store.get(), null);
});

test('failed encryption is non-destructive: previous state survives', async (t) => {
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-before' });

  const broken = await ConnectionStore.open({ ...deps, storage: unavailableStorage });
  await assert.rejects(
    () => broken.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-after' }),
    (err) => errorCode(err) === 'secure_storage_unavailable',
  );
  const healthy = await ConnectionStore.open(deps);
  assert.equal(healthy.getAuth()?.apiKey, 'sk-before');
});


test('clear removes stored material; reopen never reimports legacy (durable tombstone)', async (t) => {
  const deps = makeDeps(t);
  let legacyReads = 0;
  let legacyCleanups = 0;
  const withLegacy = {
    ...deps,
    readLegacy: async () => {
      legacyReads += 1;
      return JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy', active: true });
    },
    cleanupLegacy: async () => {
      legacyCleanups += 1;
    },
  };
  const store = await ConnectionStore.open(withLegacy);
  assert.equal(legacyReads, 1, 'fresh install (no marker, no store): one-time import runs');
  assert.equal(legacyCleanups, 1, 'a successful migration removes the legacy plaintext sources');
  assert.equal(store.getAuth()?.apiKey, 'sk-legacy');
  assert.equal(existsSync(deps.filePath), true);

  await store.delete();
  assert.equal(existsSync(deps.filePath), false);
  assert.equal(await store.get(), null);
  const markerPath = join(deps.filePath, '..', 'connection-config.cleared');
  assert.equal(existsSync(markerPath), true, 'clear writes a durable tombstone');
  assert.ok(!readFileSync(markerPath, 'utf8').includes('sk-legacy'), 'tombstone is non-secret');

  const reopened = await ConnectionStore.open(withLegacy);
  assert.equal(legacyReads, 1, 'cleared tombstone honored: no reimport on reopen');
  assert.equal(legacyCleanups, 1, 'a cleared store owns no material: nothing to clean up');
  assert.equal(await reopened.get(), null);
  assert.equal(reopened.getAuth(), null);
  assert.equal(existsSync(deps.filePath), false, 'no store recreated from legacy');
  assert.equal(existsSync(markerPath), true, 'tombstone survives the reopen');
});

test('cleared tombstone survives a failed encryption attempt non-destructively', async (t) => {
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  await store.delete();
  const markerPath = join(deps.filePath, '..', 'connection-config.cleared');
  assert.equal(existsSync(markerPath), true);

  let cleanups = 0;
  const reopened = await ConnectionStore.open({
    ...deps,
    storage: unavailableStorage,
    readLegacy: async () => JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy' }),
    cleanupLegacy: async () => {
      cleanups += 1;
    },
  });
  assert.equal(await reopened.get(), null);
  assert.equal(existsSync(deps.filePath), false, 'no store file created');
  assert.equal(existsSync(markerPath), true, 'tombstone survives the failed-encryption open');
  assert.equal(cleanups, 0, 'a cleared install removes no legacy source');
});

test('delete failure surfaces as structured error; bytes and prior state survive', async (t) => {
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  assert.equal(existsSync(deps.filePath), true);

  const failing = await ConnectionStore.open({
    ...deps,
    removeFile() {
      const err = new Error('EPERM: operation not permitted');
      err.code = 'EPERM';
      throw err;
    },
  });
  await assert.rejects(
    () => failing.delete(),
    (err) => errorCode(err) === 'secure_store_delete_failed',
  );
  assert.equal(existsSync(deps.filePath), true, 'failed clear must leave the file in place');
  assert.equal(failing.getAuth()?.apiKey, 'sk-live-secret', 'no false clear: state stays intact');
});

test('legacy migration removes both sources only after the encrypted store is persisted and readable', async (t) => {
  const deps = makeDeps(t);
  const legacyPath = join(deps.filePath, '..', 'connection_config.json');
  writeFileSync(legacyPath, JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy', active: true }));

  const observed = [];
  const store = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => readFileSync(legacyPath, 'utf8'),
    cleanupLegacy: async () => {
      const onDisk = JSON.parse(readFileSync(deps.filePath, 'utf8'));
      observed.push({
        plaintextOnDisk: readFileSync(deps.filePath, 'utf8').includes('sk-legacy'),
        decrypted: deps.storage.decryptString(new Uint8Array(Buffer.from(onDisk.credential, 'base64'))),
        legacyStillPresent: existsSync(legacyPath),
      });
      rmSync(legacyPath, { force: true }); // the JSON target the adapter removes
    },
  });

  assert.deepEqual(observed, [
    { plaintextOnDisk: false, decrypted: 'sk-legacy', legacyStillPresent: true },
  ]);
  assert.equal(existsSync(legacyPath), false, 'the legacy plaintext source is gone after migration');
  assert.equal(store.legacyCleanupFailure, null, 'a clean migration claims no cleanup failure');
  const projection = await store.get();
  assert.equal(projection?.hasApiKey, true);
  assert.ok(!projection || !('apiKey' in projection), 'the projection stays redacted');
  assert.equal(store.getAuth()?.apiKey, 'sk-legacy', 'the migrated key is usable from the encrypted store');
});

test('legacy migration removes nothing when encryption or the encrypted write is refused', async (t) => {
  const denied = makeDeps(t, { storage: unavailableStorage });
  const deniedLegacy = join(denied.filePath, '..', 'connection_config.json');
  writeFileSync(deniedLegacy, JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy' }));
  let deniedCleanups = 0;
  await assert.rejects(
    () =>
      ConnectionStore.open({
        ...denied,
        readLegacy: async () => readFileSync(deniedLegacy, 'utf8'),
        cleanupLegacy: async () => {
          deniedCleanups += 1;
        },
      }),
    (err) => errorCode(err) === 'secure_storage_unavailable',
  );
  assert.equal(deniedCleanups, 0, 'no cleanup before the encrypted bytes exist');
  assert.ok(readFileSync(deniedLegacy, 'utf8').includes('sk-legacy'), 'the legacy source is preserved');
  assert.equal(existsSync(denied.filePath), false, 'nothing was written in the clear');

  const unreadable = makeDeps(t, { storage: encryptOnlyStorage });
  const unreadableLegacy = join(unreadable.filePath, '..', 'connection_config.json');
  writeFileSync(unreadableLegacy, JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy' }));
  let unreadableCleanups = 0;
  await assert.rejects(() =>
    ConnectionStore.open({
      ...unreadable,
      readLegacy: async () => readFileSync(unreadableLegacy, 'utf8'),
      cleanupLegacy: async () => {
        unreadableCleanups += 1;
      },
    }),
  );
  assert.equal(unreadableCleanups, 0, 'no cleanup after a refused persist');
  assert.ok(readFileSync(unreadableLegacy, 'utf8').includes('sk-legacy'), 'the legacy source is preserved');
  assert.equal(existsSync(unreadable.filePath), false, 'no unreadable store was published');
});

test('a refused legacy cleanup still activates the encrypted store and keeps the sanitized failure observable', async (t) => {
  const deps = makeDeps(t);
  const legacyPath = join(deps.filePath, '..', 'connection_config.json');
  writeFileSync(legacyPath, JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy', active: true }));

  const refusal = Object.assign(new Error('security: sk-legacy could not be removed'), {
    code: 1,
    stderr: 'security: SecKeychainItemDelete: sk-legacy\n',
  });
  const store = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => readFileSync(legacyPath, 'utf8'),
    cleanupLegacy: async () => {
      throw refusal;
    },
  });

  assert.equal(store.getAuth()?.apiKey, 'sk-legacy', 'the working encrypted session survives the refusal');
  assert.deepEqual(await store.get(), { endpointUrl: ENDPOINT, hasApiKey: true, active: true });

  const failure = store.legacyCleanupFailure;
  assert.ok(failure !== null, 'the refused cleanup is observable, not swallowed');
  assert.equal(errorCode(failure), 'legacy_credential_cleanup_failed');
  for (const surfaced of [errorMessage(failure), String(failure.stack ?? '')]) {
    assert.ok(!surfaced.includes('sk-legacy'), 'no secret may surface');
    assert.ok(!surfaced.includes('SecKeychainItemDelete'), 'no command output may surface');
  }
  assert.ok(
    errorMessage(failure).includes('(1)'),
    'the numeric exit status stays available for diagnosis',
  );

  assert.equal(existsSync(legacyPath), true, 'the plaintext source survives a refused cleanup');
  assert.equal(existsSync(deps.filePath), true, 'the encrypted store is preserved');
  assert.ok(!readFileSync(deps.filePath, 'utf8').includes('sk-legacy'), 'the ciphertext stays plaintext-free');
});

test('a normal reopen finishes an interrupted legacy cleanup idempotently', async (t) => {
  const deps = makeDeps(t);
  const legacyPath = join(deps.filePath, '..', 'connection_config.json');
  writeFileSync(legacyPath, JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy', active: true }));

  const refused = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => readFileSync(legacyPath, 'utf8'),
    cleanupLegacy: async () => {
      throw Object.assign(new Error('cleanup refused'), { code: 'EPERM' });
    },
  });
  assert.equal(refused.getAuth()?.apiKey, 'sk-legacy');
  assert.equal(errorCode(refused.legacyCleanupFailure), 'legacy_credential_cleanup_failed');

  const cleanups = [];
  const reopenDeps = {
    ...deps,
    readLegacy: async () => {
      throw new Error('an authoritative encrypted store must never re-read the legacy source');
    },
    cleanupLegacy: async () => {
      cleanups.push('cleanup');
      rmSync(legacyPath, { force: true }); // already-absent targets are success
    },
  };
  const first = await ConnectionStore.open(reopenDeps);
  assert.equal(first.getAuth()?.apiKey, 'sk-legacy', 'encrypted auth on the recovery open');
  assert.equal(existsSync(legacyPath), false, 'the interrupted cleanup is finished');
  assert.equal(first.legacyCleanupFailure, null, 'a completed cleanup leaves no failure behind');

  const second = await ConnectionStore.open(reopenDeps);
  assert.deepEqual(cleanups, ['cleanup', 'cleanup'], 'every open of the store re-runs the cleanup');
  assert.equal(second.legacyCleanupFailure, null);
  assert.equal(second.getAuth()?.apiKey, 'sk-legacy');
  assert.deepEqual(await second.get(), await first.get());
});

test('a legacy source is never imported without the paired cleanup capability', async (t) => {
  const deps = makeDeps(t);
  const legacyPath = join(deps.filePath, '..', 'connection_config.json');
  writeFileSync(legacyPath, JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy', active: true }));

  let legacyReads = 0;
  const store = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => {
      legacyReads += 1;
      return readFileSync(legacyPath, 'utf8');
    },
  });

  assert.equal(legacyReads, 0, 'no import without a removal capability: the plaintext would survive');
  assert.equal(await store.get(), null);
  assert.equal(store.getAuth(), null);
  assert.equal(existsSync(deps.filePath), false, 'nothing was migrated');
  assert.ok(readFileSync(legacyPath, 'utf8').includes('sk-legacy'), 'the legacy source stays recoverable');
});

test('invalid legacy JSON is skipped without creating a store', async (t) => {
  const deps = makeDeps(t);
  let cleanups = 0;
  const store = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => 'not json',
    cleanupLegacy: async () => {
      cleanups += 1;
    },
  });
  assert.equal(await store.get(), null);
  assert.equal(existsSync(deps.filePath), false);
  assert.equal(cleanups, 0, 'an unimportable legacy record removes nothing');
});

test('encryption unavailable aborts legacy import with structured error and no plaintext write', async (t) => {
  const deps = makeDeps(t);
  let cleanups = 0;
  await assert.rejects(
    () =>
      ConnectionStore.open({
        ...deps,
        storage: unavailableStorage,
        readLegacy: async () => JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy' }),
        cleanupLegacy: async () => {
          cleanups += 1;
        },
      }),
    (err) => errorCode(err) === 'secure_storage_unavailable',
  );
  assert.equal(existsSync(deps.filePath), false, 'legacy secret must never be written in the clear');
  assert.equal(cleanups, 0, 'a refused import removes no legacy source');
});

test('rejected endpoint values never write or replace the stored connection config', async (t) => {
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-keep' });
  const before = readFileSync(deps.filePath, 'utf8');

  for (const endpointUrl of [
    'null',
    'about:blank',
    'file:///etc/passwd',
    'https://*.example.com',
    'http://user:pass@daemon.example.com:8443',
    'https://daemon.example.com?',
    'https://daemon.example.com#',
    'http://@daemon.example.com',
    'http://:@daemon.example.com',
    'https://daemon.example.com/.',
    'https://daemon.example.com/..',
    'https://daemon.example.com:',
    'https://daemon.example.com:8443/v1/daemon',
    'https://daemon.example.com:8443?token=1',
  ]) {
    await assert.rejects(
      () => store.set({ endpointUrl, hasApiKey: true, active: true }, { action: 'replace', value: 'sk-bad' }),
      (err) => errorCode(err) === 'invalid_input',
      `endpoint must be refused: ${endpointUrl}`,
    );
  }

  assert.equal(readFileSync(deps.filePath, 'utf8'), before, 'a rejected endpoint must not rewrite the store');
  assert.deepEqual(await store.get(), { endpointUrl: ENDPOINT, hasApiKey: true, active: true });
  assert.equal(store.getAuth()?.apiKey, 'sk-keep', 'the previous credential survives');
});

test('raw-form endpoints are refused on the persisted load path and never re-imported', async (t) => {
  for (const endpointUrl of [
    'https://daemon.example.com?',
    'https://daemon.example.com#',
    'http://@daemon.example.com',
    'http://:@daemon.example.com',
    'https://daemon.example.com/.',
    'https://daemon.example.com/..',
    'https://daemon.example.com:',
  ]) {
    const deps = makeDeps(t);
    const contents = JSON.stringify({
      version: 1,
      config: { endpointUrl, active: true, hasApiKey: true },
    });
    writeFileSync(deps.filePath, contents);
    let legacyReads = 0;
    const store = await ConnectionStore.open({
      ...deps,
      readLegacy: async () => {
        legacyReads += 1;
        return JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy', active: true });
      },
    });

    assert.equal(await store.get(), null, `not activated: ${endpointUrl}`);
    assert.equal(store.getAuth(), null, `no auth authority: ${endpointUrl}`);
    assert.equal(
      errorCode(store.openFailure),
      'secure_store_corrupt',
      `classified corrupt: ${endpointUrl}`,
    );
    assert.equal(
      errorMessage(store.openFailure),
      'connection store endpoint is not a supported root service URL',
      `endpoint-specific message: ${endpointUrl}`,
    );
    assert.equal(legacyReads, 0, `never replaced by legacy material: ${endpointUrl}`);
    assert.equal(readFileSync(deps.filePath, 'utf8'), contents, `bytes untouched: ${endpointUrl}`);
  }
});

test('a persisted remote endpoint with a trailing slash reloads verbatim with its exact auth origin', async (t) => {
  const deps = makeDeps(t);
  const stored = `${ENDPOINT}/`;
  const store = await ConnectionStore.open(deps);
  await store.set(
    { endpointUrl: stored, hasApiKey: true, active: true },
    { action: 'replace', value: 'sk-remote' },
  );

  const reopened = await ConnectionStore.open(deps);
  assert.deepEqual(await reopened.get(), { endpointUrl: stored, hasApiKey: true, active: true });
  assert.deepEqual(reopened.getAuth(), { endpointOrigin: ENDPOINT, apiKey: 'sk-remote' });
  assert.ok(
    readFileSync(deps.filePath, 'utf8').includes(stored),
    'stored bytes keep the verbatim endpoint identity',
  );
});

test('an invalid stored endpoint is not activated and never triggers the legacy import', async (t) => {
  const deps = makeDeps(t);
  writeFileSync(
    deps.filePath,
    JSON.stringify({ version: 1, config: { endpointUrl: 'null', hasApiKey: false } }),
  );
  let legacyReads = 0;
  let legacyCleanups = 0;
  const store = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => {
      legacyReads += 1;
      return JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy' });
    },
    cleanupLegacy: async () => {
      legacyCleanups += 1;
    },
  });

  assert.equal(legacyReads, 0, 'an existing-but-invalid store must not be replaced by legacy material');
  assert.equal(legacyCleanups, 0, 'an invalid store removes no legacy source');
  assert.equal(await store.get(), null);
  assert.equal(store.getAuth(), null);
  assert.ok(
    readFileSync(deps.filePath, 'utf8').includes('"null"'),
    'the invalid bytes stay on disk for recovery',
  );

  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-new' });
  assert.equal((await ConnectionStore.open(deps)).getAuth()?.apiKey, 'sk-new');
});

test('an unreadable existing store differs from an absent one: no legacy import, bytes preserved', async (t) => {
  const deps = makeDeps(t);
  mkdirSync(deps.filePath); // reading a directory fails with a non-ENOENT error
  let legacyReads = 0;
  let legacyCleanups = 0;
  const unreadable = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => {
      legacyReads += 1;
      return JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy' });
    },
    cleanupLegacy: async () => {
      legacyCleanups += 1;
    },
  });
  assert.equal(legacyReads, 0, 'only ENOENT counts as absent: an unreadable store never imports legacy');
  assert.equal(legacyCleanups, 0, 'an unreadable store removes no legacy source');
  assert.equal(await unreadable.get(), null);
  assert.equal(statSync(deps.filePath).isDirectory(), true, 'the unreadable bytes are preserved');

  const absentDeps = makeDeps(t);
  let absentReads = 0;
  let absentCleanups = 0;
  const imported = await ConnectionStore.open({
    ...absentDeps,
    readLegacy: async () => {
      absentReads += 1;
      return JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy', active: true });
    },
    cleanupLegacy: async () => {
      absentCleanups += 1;
    },
  });
  assert.equal(absentReads, 1, 'an absent store is the one-time legacy import trigger');
  assert.equal(absentCleanups, 1, 'the successful migration removes the legacy sources');
  assert.equal(imported.getAuth()?.apiKey, 'sk-legacy');
});

test('a legacy import with an unsupported endpoint persists nothing and keeps the original bytes', async (t) => {
  const deps = makeDeps(t);
  const legacyPath = join(deps.filePath, '..', 'connection_config.json');
  writeFileSync(legacyPath, JSON.stringify({ endpointUrl: 'nexus://app', apiKey: 'sk-legacy' }));
  let cleanups = 0;
  const store = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => readFileSync(legacyPath, 'utf8'),
    cleanupLegacy: async () => {
      cleanups += 1;
    },
  });

  assert.equal(await store.get(), null);
  assert.equal(store.getAuth(), null);
  assert.equal(
    existsSync(deps.filePath),
    false,
    'no store may be created from an unsupported legacy endpoint',
  );
  assert.equal(cleanups, 0, 'a refused legacy import removes no legacy source');
  assert.ok(readFileSync(legacyPath, 'utf8').includes('sk-legacy'), 'legacy recovery bytes stay untouched');
});


test('openFailure captures the typed classification without changing the inactive-store contract', async (t) => {
  const freshDeps = makeDeps(t);
  const fresh = await ConnectionStore.open(freshDeps);
  assert.equal(fresh.openFailure, null, 'ENOENT is the fresh-install path, not a failure');
  assert.equal(await fresh.get(), null);

  const unreadableDeps = makeDeps(t);
  mkdirSync(unreadableDeps.filePath); // a non-ENOENT read failure
  const unreadable = await ConnectionStore.open(unreadableDeps);
  assert.equal(errorCode(unreadable.openFailure), 'secure_store_unreadable');
  assert.equal(await unreadable.get(), null, 'still not activated');
  assert.equal(unreadable.getAuth(), null);
  assert.equal(statSync(unreadableDeps.filePath).isDirectory(), true, 'the bytes stay on disk');

  const corruptDeps = makeDeps(t);
  writeFileSync(corruptDeps.filePath, '{ not json');
  const corrupt = await ConnectionStore.open(corruptDeps);
  assert.equal(errorCode(corrupt.openFailure), 'secure_store_corrupt');
  assert.equal(await corrupt.get(), null, 'still not activated');
  assert.equal(readFileSync(corruptDeps.filePath, 'utf8'), '{ not json', 'bytes preserved');

  const healthyDeps = makeDeps(t);
  const healthy = await ConnectionStore.open(healthyDeps);
  await healthy.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-1' });
  const reopened = await ConnectionStore.open(healthyDeps);
  assert.equal(reopened.openFailure, null, 'a healthy store reports no failure');
  assert.equal(reopened.getAuth()?.apiKey, 'sk-1');
});


test('a permission-denied store file is openFailure secure_store_unreadable (readFileSync EACCES)', async (t) => {
  if (process.getuid?.() === 0) {
    t.skip('EACCES cannot be simulated for the superuser');
    return;
  }
  const deps = makeDeps(t);
  const bytes = JSON.stringify({ version: 1, config: { endpointUrl: ENDPOINT, hasApiKey: false } });
  writeFileSync(deps.filePath, bytes);
  chmodSync(deps.filePath, 0o000);
  try {
    const denied = await ConnectionStore.open(deps);
    assert.equal(errorCode(denied.openFailure), 'secure_store_unreadable');
    assert.equal(
      errorMessage(denied.openFailure),
      'connection store file could not be read (EACCES)',
    );
    assert.equal(await denied.get(), null, 'a permission-denied store is never activated');
    assert.equal(denied.getAuth(), null);
  } finally {
    chmodSync(deps.filePath, 0o600);
  }
  assert.equal(
    readFileSync(deps.filePath, 'utf8'),
    bytes,
    'a permission denial is not the ENOENT fresh-install path: the bytes stay on disk',
  );
});

test('a corrupt store shape is openFailure secure_store_corrupt (invalid v1 shape or undecryptable credential)', async (t) => {
  const shapeDeps = makeDeps(t);
  const shapeBytes = JSON.stringify({ version: 2, config: { endpointUrl: ENDPOINT, hasApiKey: false } });
  writeFileSync(shapeDeps.filePath, shapeBytes);
  const shapeless = await ConnectionStore.open(shapeDeps);
  assert.equal(errorCode(shapeless.openFailure), 'secure_store_corrupt');
  assert.equal(errorMessage(shapeless.openFailure), 'connection store file is not a valid v1 store');
  assert.equal(await shapeless.get(), null);
  assert.equal(readFileSync(shapeDeps.filePath, 'utf8'), shapeBytes, 'bytes preserved verbatim');

  const credDeps = makeDeps(t, { storage: encryptOnlyStorage });
  const credBytes = JSON.stringify({
    version: 1,
    config: { endpointUrl: ENDPOINT, hasApiKey: true, active: true },
    credential: Buffer.from('ciphertext-that-needs-another-key').toString('base64'),
  });
  writeFileSync(credDeps.filePath, credBytes);
  const undecryptable = await ConnectionStore.open(credDeps);
  assert.equal(errorCode(undecryptable.openFailure), 'secure_store_corrupt');
  assert.equal(errorMessage(undecryptable.openFailure), 'connection store credential is not decryptable');
  assert.equal(await undecryptable.get(), null, 'an undecryptable credential never half-loads');
  assert.equal(undecryptable.getAuth(), null);
  assert.equal(readFileSync(credDeps.filePath, 'utf8'), credBytes, 'bytes preserved verbatim');
});


test('store directory and file use 0700/0600', async (t) => {
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-1' });
  const dirMode = statSync(join(deps.filePath, '..')).mode & 0o777;
  const fileMode = statSync(deps.filePath).mode & 0o777;
  assert.equal(dirMode, 0o700);
  assert.equal(fileMode, 0o600);
});


test('a write-denied store refuses, keeps ciphertext and state, and never leaks the key', async (t) => {
  if (process.getuid?.() === 0) {
    t.skip('EACCES cannot be simulated for the superuser');
    return;
  }
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  const before = readFileSync(deps.filePath);
  chmodSync(deps.filePath, 0o444);

  const logged = [];
  const originalError = console.error;
  console.error = (...args) => logged.push(args.map(String).join(' '));
  let error;
  let wire;
  try {
    error = await store
      .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
      .then(
        () => null,
        (rejection) => rejection,
      );
    wire = await publishDocument(deps.filePath, '{"credential":"sk-envelope-secret"}').then(
      () => null,
      (rejection) => parseNativeCoreError(rejection),
    );
  } finally {
    console.error = originalError;
    chmodSync(deps.filePath, 0o600);
  }

  assert.ok(error, 'a write-denied store must be refused');
  assert.equal(errorCode(error), 'secure_store_publish_refused');
  assert.deepEqual(readFileSync(deps.filePath), before, 'the previous ciphertext survives');
  assert.equal(store.getAuth()?.apiKey, 'sk-live-secret', 'the in-memory state survives');
  const surfaces = [errorMessage(error), ...logged].join('\n');
  assert.ok(!surfaces.includes('sk-live-secret'), 'the stored plaintext key never surfaces');
  assert.ok(!surfaces.includes('sk-next-secret'), 'the refused plaintext key never surfaces');
  assert.equal(wire?.code, 'forbidden', 'the native refusal is a policy refusal');
  assert.deepEqual(wire?.details ?? {}, {}, 'the refusal envelope carries no details');
  assert.ok(
    !JSON.stringify(wire).includes('sk-envelope-secret'),
    'the envelope never echoes the contents',
  );
});

test('a native internal publication fault reports secure_store_publish_failed with retry/reinstall guidance', async (t) => {
  const deps = makeDeps(t, {
    publish: async () => {
      throw new Error(
        JSON.stringify({
          code: 'internal',
          message: 'config publication failed: sk-plaintext-sentinel ciphertext-sentinel',
        }),
      );
    },
  });
  const store = await ConnectionStore.open(deps);
  const error = await store
    .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' })
    .then(
      () => null,
      (rejection) => rejection,
    );

  assert.ok(error, 'an internal fault must be reported');
  assert.equal(errorCode(error), 'secure_store_publish_failed');
  assert.match(errorMessage(error), /internal/);
  assert.match(errorMessage(error), /retry the operation/);
  assert.match(errorMessage(error), /reinstall/);
  assert.ok(!errorMessage(error).includes('sk-live-secret'), 'the key never surfaces');
  assert.ok(!errorMessage(error).includes('sk-plaintext-sentinel'), 'the diagnostic plaintext never surfaces');
  assert.ok(!errorMessage(error).includes('ciphertext-sentinel'), 'the diagnostic ciphertext never surfaces');
  assert.equal(existsSync(deps.filePath), false, 'a failed publication writes nothing');
  assert.equal(await store.get(), null, 'the previous state survives');
});

test('transient and install faults are secure_store_publish_failed and retain only errno tokens', async (t) => {
  for (const [code, retained] of [
    ['ENOSPC', true],
    ['ERR_DLOPEN_FAILED', false],
  ]) {
    const deps = makeDeps(t, {
      publish: async () => {
        throw Object.assign(
          new Error('publisher failed: sk-plaintext-sentinel ciphertext-sentinel'),
          { code },
        );
      },
    });
    const store = await ConnectionStore.open(deps);
    const error = await store
      .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' })
      .then(
        () => null,
        (rejection) => rejection,
      );

    assert.equal(errorCode(error), 'secure_store_publish_failed', `${code} is a retryable fault`);
    assert.match(errorMessage(error), /retry/);
    assert.match(errorMessage(error), /reinstall/);
    assert.equal(
      errorMessage(error).includes(`(${code})`),
      retained,
      `${code} retention follows the errno shape`,
    );
    assert.ok(!errorMessage(error).includes('sk-live-secret'), `${code} carries no key`);
    assert.ok(!errorMessage(error).includes('sk-plaintext-sentinel'), `${code} carries no diagnostic plaintext`);
    assert.ok(!errorMessage(error).includes('ciphertext-sentinel'), `${code} carries no diagnostic ciphertext`);
  }
});

test('a raw permission errno is a permanent secure_store_publish_refused', async (t) => {
  const deps = makeDeps(t, {
    publish: async () => {
      throw Object.assign(
        new Error('EACCES: permission denied: sk-plaintext-sentinel ciphertext-sentinel'),
        { code: 'EACCES' },
      );
    },
  });
  const store = await ConnectionStore.open(deps);
  const error = await store
    .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' })
    .then(
      () => null,
      (rejection) => rejection,
    );

  assert.equal(errorCode(error), 'secure_store_publish_refused');
  assert.match(errorMessage(error), /\(EACCES\)/);
  assert.match(errorMessage(error), /parent directory/);
  assert.match(errorMessage(error), /hard link/);
  assert.match(errorMessage(error), /read-only filesystem/);
  assert.ok(!errorMessage(error).includes('sk-live-secret'), 'the key never surfaces');
  assert.ok(!errorMessage(error).includes('sk-plaintext-sentinel'), 'the diagnostic plaintext never surfaces');
  assert.ok(!errorMessage(error).includes('ciphertext-sentinel'), 'the diagnostic ciphertext never surfaces');
});

test('a failed clear preserves the credential and shares save guidance', async (t) => {
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  const before = readFileSync(deps.filePath);

  const failing = await ConnectionStore.open({
    ...deps,
    publish: async () => {
      throw Object.assign(new Error('ENOSPC: sk-plaintext-sentinel ciphertext-sentinel'), {
        code: 'ENOSPC',
      });
    },
  });
  const saveError = await failing
    .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
    .then(
      () => null,
      (rejection) => rejection,
    );
  const clearError = await failing.delete().then(
    () => null,
    (rejection) => rejection,
  );

  assert.equal(errorCode(saveError), 'secure_store_publish_failed');
  assert.equal(errorCode(clearError), 'secure_store_publish_failed');
  assert.equal(
    errorMessage(clearError),
    errorMessage(saveError),
    'a failed clear and a failed save share operation-neutral guidance',
  );
  assert.match(errorMessage(clearError), /retry the operation/);
  for (const message of [errorMessage(saveError), errorMessage(clearError)]) {
    assert.ok(!message.includes('sk-plaintext-sentinel'), 'the diagnostic plaintext never surfaces');
    assert.ok(!message.includes('ciphertext-sentinel'), 'the diagnostic ciphertext never surfaces');
    assert.ok(!message.includes('sk-next-secret'), 'the refused key never surfaces');
  }
  assert.deepEqual(readFileSync(deps.filePath), before, 'the previous ciphertext survives');
  assert.equal(failing.getAuth()?.apiKey, 'sk-live-secret', 'the credential is preserved');
});

test('a Windows root-relative link target anchors on the store drive', () => {
  const linkPath = 'E:\\home\\nexus\\connection-config.enc';
  assert.deepEqual(linkTargetParts('\\read-only-tree\\new.enc', linkPath, 'win32'), {
    root: 'E:\\',
    parts: ['read-only-tree', 'new.enc'],
  });
  assert.deepEqual(linkTargetParts('/read-only-tree/new.enc', linkPath, 'win32'), {
    root: 'E:\\',
    parts: ['read-only-tree', 'new.enc'],
  });
  assert.deepEqual(linkTargetParts('D:\\read-only-tree\\new.enc', linkPath, 'win32'), {
    root: 'D:\\',
    parts: ['read-only-tree', 'new.enc'],
  });
  assert.deepEqual(
    linkTargetParts('lit\\alias/../new.enc', '/home/u/connection-config.enc', 'linux'),
    { root: '', parts: ['lit\\alias', '..', 'new.enc'] },
  );
  assert.deepEqual(linkTargetParts('/read-only-tree/new.enc', '/home/u/connection-config.enc', 'linux'), {
    root: '/',
    parts: ['read-only-tree', 'new.enc'],
  });
});

test('a native internal fault on a symlink to a non-writable target is still refused', async (t) => {
  if (process.getuid?.() === 0) {
    t.skip('write access cannot be denied to the superuser');
    return;
  }
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  const linkPath = join(dirname(deps.filePath), 'connection-config-link.enc');
  symlinkSync(deps.filePath, linkPath);
  chmodSync(deps.filePath, 0o444);
  const before = readFileSync(deps.filePath);

  const failing = await ConnectionStore.open({
    ...deps,
    filePath: linkPath,
    publish: async () => {
      // Rust maps a read-only target to `internal` without an errno; the
      // desktop probe must still find the resolved target non-writable.
      throw new Error(
        JSON.stringify({ code: 'internal', message: 'config publication failed: filesystem error' }),
      );
    },
  });
  const error = await failing
    .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
    .then(
      () => null,
      (rejection) => rejection,
    );

  assert.equal(errorCode(error), 'secure_store_publish_refused');
  assert.match(errorMessage(error), /\(EACCES\)/);
  assert.deepEqual(readFileSync(deps.filePath), before, 'the previous ciphertext survives');
  assert.equal(failing.getAuth()?.apiKey, 'sk-live-secret', 'the in-memory state survives');
  assert.ok(!errorMessage(error).includes('sk-next-secret'), 'the refused key never surfaces');
});

test('the native publisher keeps a refused classification for a symlink to a non-writable target', async (t) => {
  if (process.getuid?.() === 0) {
    t.skip('write access cannot be denied to the superuser');
    return;
  }
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  const linkPath = join(dirname(deps.filePath), 'connection-config-link.enc');
  symlinkSync(deps.filePath, linkPath);
  chmodSync(deps.filePath, 0o444);

  const failing = await ConnectionStore.open({ ...deps, filePath: linkPath });
  const error = await failing
    .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
    .then(
      () => null,
      (rejection) => rejection,
    );

  assert.equal(errorCode(error), 'secure_store_publish_refused');
  assert.equal(failing.getAuth()?.apiKey, 'sk-live-secret', 'the credential is preserved');
  assert.ok(!errorMessage(error).includes('sk-next-secret'), 'the refused key never surfaces');
});

test('a multi-hop dangling link into a read-only parent is refused', async (t) => {
  if (process.getuid?.() === 0) {
    t.skip('write access cannot be denied to the superuser');
    return;
  }
  const deps = makeDeps(t);
  const dir = dirname(deps.filePath);
  const roDir = join(dir, 'read-only-target');
  mkdirSync(roDir, { mode: 0o700 });
  const hopB = join(dir, 'hop-b');
  symlinkSync(join(roDir, 'connection-config.enc'), hopB);
  const hopA = join(dir, 'hop-a');
  symlinkSync(hopB, hopA);
  chmodSync(roDir, 0o500);
  try {
    const failing = await ConnectionStore.open({
      ...deps,
      filePath: hopA,
      publish: async () => {
        throw new Error(
          JSON.stringify({ code: 'internal', message: 'config publication failed: filesystem error' }),
        );
      },
    });
    const error = await failing
      .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
      .then(
        () => null,
        (rejection) => rejection,
      );

    assert.equal(errorCode(error), 'secure_store_publish_refused');
    assert.match(errorMessage(error), /\(EACCES\)/);
    assert.ok(!errorMessage(error).includes('sk-next-secret'), 'the refused key never surfaces');
  } finally {
    chmodSync(roDir, 0o700);
  }
});

test('a relative link whose .. follows a symlink resolves against the OS target', async (t) => {
  if (process.getuid?.() === 0) {
    t.skip('write access cannot be denied to the superuser');
    return;
  }
  const deps = makeDeps(t);
  const dir = dirname(deps.filePath);
  const roDir = join(dir, 'read-only-tree');
  mkdirSync(join(roDir, 'subdir'), { recursive: true, mode: 0o700 });
  symlinkSync(join(roDir, 'subdir'), join(dir, 'alias'));
  // OS semantics: alias -> <roDir>/subdir, .. -> <roDir>, so the actual target
  // is <roDir>/new.enc — a lexical `alias/..` collapse would wrongly land in dir.
  symlinkSync('alias/../new.enc', deps.filePath);
  chmodSync(roDir, 0o500);
  try {
    const failing = await ConnectionStore.open({
      ...deps,
      publish: async () => {
        throw new Error(
          JSON.stringify({ code: 'internal', message: 'config publication failed: filesystem error' }),
        );
      },
    });
    const error = await failing
      .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
      .then(
        () => null,
        (rejection) => rejection,
      );

    assert.equal(errorCode(error), 'secure_store_publish_refused');
    assert.match(errorMessage(error), /\(EACCES\)/);
    assert.ok(!errorMessage(error).includes('sk-next-secret'), 'the refused key never surfaces');
  } finally {
    chmodSync(roDir, 0o700);
  }
});

test('a diagnostic readlink EIO preserves the sanitized failed classification', async (t) => {
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  const linkPath = join(dirname(deps.filePath), 'eio-link.enc');
  symlinkSync(deps.filePath, linkPath);

  const failing = await ConnectionStore.open({
    ...deps,
    filePath: linkPath,
    readLink: () => {
      throw Object.assign(
        new Error('EIO: /secret/path sk-plaintext-sentinel ciphertext-sentinel'),
        { code: 'EIO' },
      );
    },
    publish: async () => {
      throw new Error(
        JSON.stringify({ code: 'internal', message: 'config publication failed: filesystem error' }),
      );
    },
  });
  const error = await failing
    .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
    .then(
      () => null,
      (rejection) => rejection,
    );

  assert.equal(errorCode(error), 'secure_store_publish_failed');
  assert.match(errorMessage(error), /internal publication fault/);
  assert.match(errorMessage(error), /retry the operation/);
  assert.ok(!errorMessage(error).includes('/secret/path'), 'the diagnostic path never surfaces');
  assert.ok(!errorMessage(error).includes('EIO'), 'the diagnostic errno never surfaces');
  assert.ok(!errorMessage(error).includes('sk-plaintext-sentinel'), 'the diagnostic plaintext never surfaces');
  assert.ok(!errorMessage(error).includes('ciphertext-sentinel'), 'the diagnostic ciphertext never surfaces');
  assert.ok(!errorMessage(error).includes('sk-next-secret'), 'the refused key never surfaces');
  assert.equal(existsSync(deps.filePath), true, 'the encrypted store is still in place');
  assert.equal(failing.getAuth()?.apiKey, 'sk-live-secret', 'the credential is preserved');
});

test('a POSIX literal backslash in a link target is not a separator', async (t) => {
  if (process.platform === 'win32') {
    t.skip('POSIX literal backslash semantics only');
    return;
  }
  if (process.getuid?.() === 0) {
    t.skip('write access cannot be denied to the superuser');
    return;
  }
  const deps = makeDeps(t);
  const dir = dirname(deps.filePath);
  const roDir = join(dir, 'read-only-tree');
  mkdirSync(join(roDir, 'subdir'), { recursive: true, mode: 0o700 });
  // `lit\alias` is ONE POSIX filename component; splitting on '\' would lose it.
  symlinkSync(join(roDir, 'subdir'), join(dir, 'lit\\alias'));
  symlinkSync('lit\\alias/../new.enc', deps.filePath);
  chmodSync(roDir, 0o500);
  try {
    const failing = await ConnectionStore.open({
      ...deps,
      publish: async () => {
        throw new Error(
          JSON.stringify({ code: 'internal', message: 'config publication failed: filesystem error' }),
        );
      },
    });
    const error = await failing
      .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
      .then(
        () => null,
        (rejection) => rejection,
      );

    assert.equal(errorCode(error), 'secure_store_publish_refused');
    assert.match(errorMessage(error), /\(EACCES\)/);
    assert.ok(!errorMessage(error).includes('sk-next-secret'), 'the refused key never surfaces');
  } finally {
    chmodSync(roDir, 0o700);
  }
});

test('an unwritable link directory never reclassifies a writable actual target', async (t) => {
  if (process.getuid?.() === 0) {
    t.skip('write access cannot be denied to the superuser');
    return;
  }
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  const linkDir = join(dirname(deps.filePath), 'link-dir');
  mkdirSync(linkDir, { mode: 0o700 });
  const linkPath = join(linkDir, 'connection-config.enc');
  symlinkSync(deps.filePath, linkPath);
  chmodSync(linkDir, 0o500);

  try {
    const faults = [
      {
        name: 'ENOSPC',
        retained: '(ENOSPC)',
        make: () =>
          Object.assign(new Error('ENOSPC: sk-plaintext-sentinel ciphertext-sentinel'), {
            code: 'ENOSPC',
          }),
      },
      {
        name: 'opaque internal',
        retained: null,
        make: () =>
          new Error(
            JSON.stringify({ code: 'internal', message: 'config publication failed: filesystem error' }),
          ),
      },
    ];
    for (const fault of faults) {
      const failing = await ConnectionStore.open({
        ...deps,
        filePath: linkPath,
        publish: async () => {
          throw fault.make();
        },
      });
      const error = await failing
        .set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-next-secret' })
        .then(
          () => null,
          (rejection) => rejection,
        );

      assert.equal(errorCode(error), 'secure_store_publish_failed', fault.name);
      assert.match(errorMessage(error), /retry the operation/, fault.name);
      if (fault.retained !== null) {
        assert.match(errorMessage(error), new RegExp(`\\(${fault.retained}\\)`), fault.name);
      }
      assert.ok(!errorMessage(error).includes('sk-next-secret'), `${fault.name} carries no key`);
      assert.ok(
        !errorMessage(error).includes('sk-plaintext-sentinel'),
        `${fault.name} carries no diagnostic plaintext`,
      );
    }
  } finally {
    chmodSync(linkDir, 0o700);
  }
});

test('an existing 0640 store keeps its mode and group on set', async (t) => {
  const group = foreignGroup();
  if (group === null) {
    t.skip(
      'no supplementary group distinct from the process egid: a captured-group assertion cannot fail here',
    );
    return;
  }
  const deps = makeDeps(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-1' });
  chmodSync(deps.filePath, 0o640);
  chownSync(deps.filePath, -1, group);
  assert.equal(statSync(deps.filePath).gid, group, 'the fixture group differs from the process egid');

  await store.set({ ...BASE_CONFIG }, { action: 'keep' });

  const after = statSync(deps.filePath);
  assert.equal(after.mode & 0o777, 0o640, 'the captured mode is reapplied');
  assert.equal(after.gid, group, 'the captured group is reapplied');
  assert.equal(store.getAuth()?.apiKey, 'sk-1');
});

function blockMarker(t) {
  const deps = makeDeps(t);
  mkdirSync(join(dirname(deps.filePath), 'connection-config.cleared'));
  return deps;
}

test('a refused cleared marker reports secure_store_publish_refused and keeps the store', async (t) => {
  const deps = blockMarker(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });

  const error = await store.delete().then(
    () => null,
    (rejection) => rejection,
  );

  assert.ok(error, 'a refused marker publication must be reported');
  assert.equal(errorCode(error), 'secure_store_publish_refused');
  assert.equal(existsSync(deps.filePath), true, 'the encrypted store is still in place');
  assert.equal(store.getAuth()?.apiKey, 'sk-live-secret', 'the clear is not reported as done');
  assert.ok(!errorMessage(error).includes('sk-'), 'the refusal names no secret');
});

test('after a refused clear the next open loads the store and imports no legacy material', async (t) => {
  const deps = blockMarker(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  await store.delete().catch(() => {});

  let legacyReads = 0;
  const reopened = await ConnectionStore.open({
    ...deps,
    readLegacy: async () => {
      legacyReads += 1;
      return JSON.stringify({ endpointUrl: ENDPOINT, apiKey: 'sk-legacy', active: true });
    },
    cleanupLegacy: async () => {},
  });

  assert.equal(legacyReads, 0, 'the preserved store owns the credential: no re-import');
  assert.equal(
    reopened.getAuth()?.apiKey,
    'sk-live-secret',
    'a refused clear does not revoke a live credential',
  );
});


test('a completed clear is not undone by an earlier in-flight save', { timeout: 10_000 }, async (t) => {
  const { deps, arm } = holdNextPublication(t);
  const store = await ConnectionStore.open(deps);

  const hold = arm();
  const saving = store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-live-secret' });
  await hold.started; // the save is suspended inside its publication
  const clearing = store.delete();
  hold.release();
  await Promise.all([saving, clearing]);

  assert.equal(await store.get(), null, 'the clear is the last word');
  assert.equal(store.getAuth(), null, 'no credential is active after the clear');
  assert.equal(existsSync(deps.filePath), false, 'the earlier save did not republish the store');
});

test('a keep queued behind a held replace retains the published key', { timeout: 10_000 }, async (t) => {
  const { deps, arm } = holdNextPublication(t);
  const store = await ConnectionStore.open(deps);
  await store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-old' });

  const hold = arm();
  const replacing = store.set({ ...BASE_CONFIG }, { action: 'replace', value: 'sk-new' });
  await hold.started; // the replacement is suspended inside its publication
  const keeping = store.set({ ...BASE_CONFIG }, { action: 'keep' });
  hold.release();
  await Promise.all([replacing, keeping]);

  assert.equal(store.getAuth()?.apiKey, 'sk-new', 'the queued keep read the published key');
  const reopened = await ConnectionStore.open(deps);
  assert.equal(reopened.getAuth()?.apiKey, 'sk-new', 'the published store holds the replacement');
});
