#!/usr/bin/env node
/**
 * `--embedded-mcp` was a dead CLI flag: the parser accepted it and `main.ts`
 * forwarded it, but `startService` never read `config.embeddedMcp`. Retirement
 * must be observable, so the parser now rejects it like any other unknown
 * argument instead of silently accepting a no-op.
 */
import assert from 'node:assert/strict';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';

const serviceRoot = join(dirname(fileURLToPath(import.meta.url)), '..');
const { parseCliArgs } = await import(join(serviceRoot, 'dist/config.js'));

test('--embedded-mcp is rejected as an unknown argument', () => {
  assert.throws(
    () => parseCliArgs(['--home', '/tmp/nexus-home', '--embedded-mcp']),
    /unknown argument: --embedded-mcp/,
  );
});

test('a valid argument list does not carry the retired embeddedMcp field', () => {
  const args = parseCliArgs(['--home', '/tmp/nexus-home']);
  assert.equal(Object.hasOwn(args, 'embeddedMcp'), false);
});
