import assert from 'node:assert/strict';
import { test } from 'node:test';

import { setEnv } from './env.mjs';

// Each probe key carries the pid and a per-process sequence number, which keeps
// this file's tests apart; ownKey captures and preserves any inherited collision.
let keySeq = 0;
function freshKey(label) {
  keySeq += 1;
  return `NEXUS_SETENV_PROBE_${label}_${process.pid}_${keySeq}`;
}

// Capture the ambient value, clear the key so each test starts from absent, and
// register the restore with t.after — which runs even when an assertion fails, so
// the suites sharing this process see the environment they were given.
function ownKey(t, key) {
  const had = Object.prototype.hasOwnProperty.call(process.env, key);
  const priorValue = process.env[key];
  t.after(() => {
    if (had) process.env[key] = priorValue;
    else delete process.env[key];
  });
  delete process.env[key];
}

test('restores a key that was absent back to absent', (t) => {
  const key = freshKey('ABSENT');
  ownKey(t, key);

  const restore = setEnv({ [key]: 'patched' });
  assert.equal(process.env[key], 'patched');

  restore();
  assert.equal(Object.hasOwn(process.env, key), false);
  assert.equal(process.env[key], undefined);
});

test('restores a present key to its exact prior value', (t) => {
  const key = freshKey('PRESENT');
  ownKey(t, key);
  process.env[key] = 'ambient value with spaces';

  const restore = setEnv({ [key]: 'patched' });
  assert.equal(process.env[key], 'patched');

  restore();
  assert.equal(process.env[key], 'ambient value with spaces');
});

test('preserves an empty-string prior value instead of deleting it', (t) => {
  const key = freshKey('EMPTY');
  ownKey(t, key);
  process.env[key] = '';

  const restore = setEnv({ [key]: 'patched' });
  restore();

  assert.equal(Object.hasOwn(process.env, key), true);
  assert.equal(process.env[key], '');
});

test('an undefined patch value deletes the key and the restorer brings it back', (t) => {
  const key = freshKey('DELETE');
  ownKey(t, key);
  process.env[key] = 'prior';

  const restore = setEnv({ [key]: undefined });
  assert.equal(Object.hasOwn(process.env, key), false);

  restore();
  assert.equal(process.env[key], 'prior');
});

test('an undefined patch value on an absent key leaves it absent after restore', (t) => {
  const key = freshKey('DELETE_ABSENT');
  ownKey(t, key);

  const restore = setEnv({ [key]: undefined });
  assert.equal(Object.hasOwn(process.env, key), false);

  restore();
  assert.equal(Object.hasOwn(process.env, key), false);
});

test('the restorer is idempotent and never clobbers a later write', (t) => {
  const key = freshKey('IDEMPOTENT');
  ownKey(t, key);
  process.env[key] = 'prior';

  const restore = setEnv({ [key]: 'patched' });
  restore();
  assert.equal(process.env[key], 'prior');

  process.env[key] = 'written after restore';
  restore();
  assert.equal(process.env[key], 'written after restore');
});

test('a throw unwinding through finally still restores the environment', (t) => {
  const key = freshKey('THROW');
  ownKey(t, key);

  const restore = setEnv({ [key]: 'patched' });
  assert.throws(
    () => {
      try {
        assert.equal(process.env[key], 'patched');
        throw new Error('suite blew up');
      } finally {
        restore();
      }
    },
    /suite blew up/,
  );

  assert.equal(Object.hasOwn(process.env, key), false);
});

test('one snapshot restores every patched key, present or absent', (t) => {
  const presentKey = freshKey('MULTI_PRESENT');
  const absentKey = freshKey('MULTI_ABSENT');
  const deletedKey = freshKey('MULTI_DELETED');
  ownKey(t, presentKey);
  ownKey(t, absentKey);
  ownKey(t, deletedKey);
  process.env[presentKey] = 'present prior';
  process.env[deletedKey] = 'deleted prior';

  const restore = setEnv({
    [presentKey]: 'patched',
    [absentKey]: 'added',
    [deletedKey]: undefined,
  });
  assert.equal(process.env[presentKey], 'patched');
  assert.equal(process.env[absentKey], 'added');
  assert.equal(Object.hasOwn(process.env, deletedKey), false);

  restore();
  assert.equal(process.env[presentKey], 'present prior');
  assert.equal(Object.hasOwn(process.env, absentKey), false);
  assert.equal(process.env[deletedKey], 'deleted prior');
});
