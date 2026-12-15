/**
 * Regression guard for retired CLI daemon command copy.
 *
 * `docs/specs/cli/cli-spec.md` §6.3/§7.1: there is no `nexus42 daemon` command
 * group; shipped copy must not teach users to run a retired command. Local
 * service lifecycle belongs to the desktop app or the dev shortcut.
 */
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(TEST_DIR, '../../../../..');
const RETIRED_DAEMON_COMMAND = /nexus42\s+daemon\s+(?:start|api-key)\b/g;
const TEST_FILE = /\.(test|spec)\.(ts|tsx|js|jsx|mjs)$/;

function collectCopyFiles(root: string, extensions: readonly string[]): string[] {
  const files: string[] = [];
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    if (entry.name === 'node_modules') continue;
    const fullPath = path.join(root, entry.name);
    if (entry.isDirectory()) {
      files.push(...collectCopyFiles(fullPath, extensions));
    } else if (
      extensions.some((extension) => entry.name.endsWith(extension)) &&
      !TEST_FILE.test(entry.name)
    ) {
      files.push(fullPath);
    }
  }
  return files;
}

function retiredDaemonCommandHits(source: string): string[] {
  return [...source.matchAll(RETIRED_DAEMON_COMMAND)].map((match) => match[0]);
}

const COPY_SURFACES = [
  ...collectCopyFiles(path.join(REPO_ROOT, 'apps/web/src'), ['.ts', '.tsx', '.json', '.md']),
  ...collectCopyFiles(path.join(REPO_ROOT, 'packages/nexus-ui/src'), [
    '.ts',
    '.tsx',
    '.json',
    '.md',
  ]),
  path.join(REPO_ROOT, 'apps/web/README.md'),
];

describe('retired nexus42 daemon command copy guard', () => {
  it('ships no retired daemon command spelling', () => {
    expect(COPY_SURFACES.length).toBeGreaterThan(0);
    const hits = COPY_SURFACES.flatMap((file) =>
      retiredDaemonCommandHits(readFileSync(file, 'utf8')).map(
        (hit) => `${path.relative(REPO_ROOT, file)}: ${hit}`,
      ),
    );
    expect(hits).toEqual([]);
  });

  it('flags a sample containing a retired daemon command spelling', () => {
    expect(retiredDaemonCommandHits('Run `nexus42 daemon start`, then retry.')).toEqual([
      'nexus42 daemon start',
    ]);
    expect(retiredDaemonCommandHits('Get the key with `nexus42 daemon api-key`.')).toEqual([
      'nexus42 daemon api-key',
    ]);
  });
});
