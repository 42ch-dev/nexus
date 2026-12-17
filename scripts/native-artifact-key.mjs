#!/usr/bin/env node
// Content identity for the native addon, fixture seed and CLI consumed by PR
// CI. Git blob ids keep the key stable across platforms and independent of
// unrelated TypeScript/docs commits.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';

const INPUTS = [
  'Cargo.toml',
  'Cargo.lock',
  '.cargo',
  'rust-toolchain.toml',
  'rust-toolchain',
  'crates',
  'modules',
  'apps/nexus42',
  'packages/nexus-native/scripts/build.mjs',
  'packages/nexus-native/package.json',
];

const listing = execFileSync('git', ['ls-files', '-s', '--', ...INPUTS], { encoding: 'utf8' });
const rustc = execFileSync('rustc', ['--version'], { encoding: 'utf8' }).trim();
process.stdout.write(createHash('sha256').update(listing).update('\n').update(rustc).digest('hex'));
