/**
 * P3-T3 upstream request-budget guard — v1.195 current-host contracts §6.3 (local
 * record); tracked pattern: `.agents/knowledge/workflow-patterns/single-live-action-request-guard.md`.
 *
 * This file is a **Node ESM preload**, not a library: loading it installs the
 * ceiling in the current process, and it exports nothing. The supported load
 * mechanism is the one the contract fixes — the driver puts
 *
 *   NODE_OPTIONS=--import=<absolute path to this file>
 *
 * on the environment of each owned real-dsh child (the service child that dsh
 * inherits from, plus every other process in that tree, which is why a
 * non-dsh process is classified rather than silently exempted).
 *
 * What it guarantees, in order:
 *
 *  1. `globalThis.fetch` is replaced before dsh imports. The replacement is a
 *     non-configurable accessor whose setter is ignored, so a later
 *     `fetch = …` polyfill can neither drop the ceiling nor crash the process,
 *     and `delete`/`defineProperty` attempts fail. Every dispatch goes through
 *     the gate.
 *  2. At most ONE request reaches the original fetch in a whole attempt. The
 *     slot is a file named `spent` inside the attempt directory, taken with a
 *     filesystem exclusive create (`wx`) BEFORE the original fetch is called;
 *     that is atomic across processes and made durable (the token, then its
 *     directory entry and the parent's entry for it on POSIX) before the
 *     admission is acknowledged, is
 *     consumed even when DNS/TLS/HTTP fails, is never reset by the guard (no
 *     unlink, no recreate, no reset path) and therefore survives a crash, a
 *     restart and a second launch.
 *  3. The only admissible request is `POST` to the exact preselected model URL
 *     — canonical `href` equality, no wildcard host or suffix matching. The
 *     path is pinned to `/chat/completions`, so `/models`, `/files`, telemetry
 *     and every other endpoint is denied before any network I/O, and cleartext
 *     is accepted only for the deterministic loopback origin (a non-loopback
 *     `http:` selection is a configuration refusal, never cleartext egress).
 *  4. Denials never reach the network. Slot accounting is fail-closed rather
 *     than uniformly free: a denial raised BEFORE the exclusive create
 *     (malformed env, unusable attempt directory, missing `fetch`, non-dsh
 *     runtime, unclassifiable argument, unexpected URL or method, an already
 *     spent slot) never consumes the slot, while a spend whose write, `fsync`,
 *     directory `fsync` or `close` fails denies the dispatch AND leaves the
 *     slot spent — the attempt is over either way and the one authorized call
 *     is never silently retryable. Anything the guard cannot classify, cannot
 *     resolve, cannot record or cannot verify fails closed: the cases above,
 *     plus filesystem errors, are all denials. On Windows, where POSIX mode bits
 *     carry no group/other meaning, the attempt directory's DACL is verified
 *     instead: the owner must be the running user — or SYSTEM/Administrators on a
 *     token that is itself an Administrators member, which is how elevated
 *     processes receive their state directories — an Allow write grant may name
 *     only the owner, the running user, SYSTEM or Administrators, and any ACL
 *     that cannot be proven is an `attempt_dir_insecure` denial. The DACL is queried by a fixed encoded
 *     command run from the absolute system PowerShell under
 *     `<SystemRoot>\System32\WindowsPowerShell\v1.0` — never PATH or the
 *     working directory, and never a writable script file — with the directory
 *     passed as a literal environment value and only SIDs and numeric rights /
 *     propagation flags printed. An `InheritOnly` write ACE grants nothing on
 *     the directory itself but does apply to the records created in it, so it is
 *     ignored only for CREATOR OWNER, SYSTEM and Administrators; any other
 *     inherit-only writer denies like a this-folder writer.
 *  5. The request is forwarded opaque: `originalFetch(input, {...init,
 *     redirect: 'error'})`. `headers`, `body` and `signal` are the caller's own
 *     objects (same references, uninspected, unmodified); only `redirect` is
 *     forced to `error`, so a redirect answer cannot become a second request.
 *     Nothing is retried — the guard never calls the transport twice.
 *  6. Evidence failures are terminal and never silent. If any event cannot be
 *     persisted (loaded, denied or admitted) the attempt is tainted: the
 *     `<attempt-dir>/evidence-failed` marker is written, every later request is
 *     denied before dispatch, and an admission whose own record could not be
 *     written is never dispatched. Every event and marker record is created
 *     `wx`/`0600` and made durable the way the slot is (all bytes, the file's
 *     `fsync`, then its directory entry on POSIX), so a record that is merely
 *     buffered in the page cache never counts as recorded. The marker goes
 *     further, exactly like the slot: its own entry, the attempt directory entry
 *     and the parent entry of that directory are all synced. The chain those
 *     records hang off — the `events` entry, the attempt directory's entry and
 *     the attempt directory's parent entry — is synced at load, before anything
 *     is recorded; a load whose directory sync fails keeps the event channel
 *     usable (the failure is recorded there as `events_dir_unsynced`), writes
 *     the marker (whose own chain is synced the same way) and taints the
 *     attempt, and terminates the child when even that marker cannot be made
 *     durable, so an attempt whose evidence chain is not durable can never
 *     later read as clean. A marker that appeared first (another process
 *     sharing the attempt) is adopted the same way: the visible record and its
 *     chain are synced here, never overwritten, and the attempt is tainted at
 *     load, again before the slot is created, once more after the slot write
 *     before an admission is recorded, and a final time after that admitted
 *     record is durable and before the transport call. Those are in-process
 *     checks, not a lock: a marker that lands between the final check and the
 *     transport call is an irreducible window this contract does not close, and
 *     it is bounded by the already-spent slot (the attempt has consumed its
 *     single request budget, so no second call can follow). A later process with
 *     a healthy filesystem cannot read a disqualified attempt as clean. A visible marker whose chain cannot be synced here
 *     ends the run with the same exit code, rather than being trusted. Syncing
 *     the chain opens the attempt directory and its parent for reading: a
 *     readable parent is a prerequisite, so a parent this process cannot read is
 *     a denial path (ending in exit 78 when the marker cannot be synced), never
 *     an exemption. A run
 *     whose records are incomplete therefore cannot be read as a qualified one
 *     by counting events. If even the marker cannot be written, or if the
 *     ceiling cannot be **locked** (a pre-existing non-configurable `fetch`),
 *     the guard terminates the child with exit code 78 instead of continuing —
 *     a replaceable wrapper or an unrecorded attempt must never be able to leave
 *     a green result behind.
 *
 * Evidence (credential-free, in the attempt directory the driver allocates
 * once and never resets):
 *
 *   <attempt-dir>/spent
 *     `{"schema":"nexus-request-guard-spent/1","pid":<pid>,"at":<iso>,
 *       "category":"model_request_admitted"}` — the consumed slot.
 *   <attempt-dir>/events/<kind>-<pid>-<counter>-<8 hex>.json
 *     `{"schema":"nexus-request-guard-event/1","kind":"loaded"|"admitted"|
 *       "denied","runtime":"dsh"|"other","category":<short enum>,
 *       "at":<iso>}` plus, on `loaded`, `"problems":[<fixed labels>]`.
 *     One file per event, written with `wx`, never rewritten.
 *   <attempt-dir>/evidence-failed
 *     `{"schema":"nexus-request-guard-evidence-failed/1","reason":<fixed enum>,
 *       "kind":<failed event kind or null>,"pid":<pid>,"at":<iso>}` — the
 *     terminal marker of an attempt whose evidence could not be persisted. Its
 *     mere presence disqualifies the attempt, whatever the event counts say.
 *     Written once with `wx`, never rewritten; `reason` is `event_write_failed`
 *     or `fetch_not_replaceable`.
 *
 * The guard reads only the three `NEXUS_WORKFLOW_*` variables below, plus
 * `process.argv[1]`, plus `SystemRoot`/`windir` (Windows ACL query only). It never reads, copies, logs or persists a credential, a
 * URL, a header, a body, a response or an environment dump — not into the
 * evidence and not anywhere else. An event carries a fixed category string and
 * nothing derived from the request.
 *
 * Scope: this bounds the known model transport of the supported sealed runtime
 * (global `fetch`). It is not a network sandbox for hostile code, and it does
 * not cover a runtime that dispatches through another primitive — that drift
 * shows up as a missing `admitted` event and must block the run rather than be
 * worked around.
 *
 * Cost: on Windows the attempt-directory DACL check starts one synchronous
 * PowerShell process on every guard load (bounded by `WINDOWS_ACL_TIMEOUT_MS`).
 * That is a deliberate, documented price: caching or backgrounding it would let
 * a directory be trusted on stale or unverified evidence, which is the failure
 * this check exists to prevent.
 */

import {
  closeSync,
  constants,
  existsSync,
  fstatSync,
  fsyncSync,
  lstatSync,
  mkdirSync,
  openSync,
  realpathSync,
  statSync,
  writeSync,
} from 'node:fs';
import { spawnSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { dirname, isAbsolute, join, parse, resolve, sep } from 'node:path';

const EVENT_SCHEMA = 'nexus-request-guard-event/1';
const SPENT_SCHEMA = 'nexus-request-guard-spent/1';
/** Fixed basename of the consumed slot inside the attempt directory. */
const SPENT_NAME = 'spent';
/** Marker file schema written when evidence could not be persisted. */
const MARKER_SCHEMA = 'nexus-request-guard-evidence-failed/1';
/** Fixed basename of the terminal evidence-failure marker. */
const MARKER_NAME = 'evidence-failed';
/** Exit code used when the child must die rather than continue unrecorded. */
const UNRECORDABLE_EXIT_CODE = 78;
/** Marker `reason` labels (fixed vocabulary). */
const MARKER_REASONS = Object.freeze({
  eventWriteFailed: 'event_write_failed',
  fetchNotReplaceable: 'fetch_not_replaceable',
});
/** The only model path this guard ever admits (contract §6.3 item 2). */
const MODEL_PATH = '/chat/completions';
/** Category recorded with the single admitted request. */
const ADMITTED_CATEGORY = 'model_request_admitted';
/** Category recorded by every process that loads the guard. */
const LOADED_CATEGORY = 'guard_loaded';
/**
 * Attempt-directory permission bits other than the owner's must be clear. POSIX
 * only: on Windows these bits are synthetic (derived from the read-only
 * attribute), so access there is governed by ACLs and the mask is not applied.
 */
const OWNER_ONLY_MASK = 0o077;
/** Hostnames whose cleartext origin is the deterministic loopback test origin. */
const LOOPBACK_HOSTNAMES = new Set(['localhost', '[::1]', '::1']);
/** Bound on the walk from the dsh entry up to its package root. */
const MAX_PACKAGE_WALK = 12;
/** SIDs a Windows attempt directory may grant write access to, besides its owner. */
const WINDOWS_ACL_ALLOWED_SIDS = new Set(['S-1-5-18', 'S-1-5-32-544']);
/**
 * `FileSystemRights` bits that grant write authority on this directory:
 * WriteData, AppendData, WriteExtendedAttributes, DeleteSubdirectoriesAndFiles,
 * WriteAttributes, Delete, ChangePermissions and TakeOwnership, plus the
 * generic bits (GENERIC_WRITE, GENERIC_ALL) that an ACE can carry verbatim and
 * that expand into write access on the records created in the directory.
 */
const WINDOWS_WRITE_RIGHTS_MASK =
  2 | 4 | 16 | 64 | 256 | 65536 | 262144 | 524288 | 0x40000000 | 0x10000000;
/** `PropagationFlags` bit of an ACE that applies only to inherited children. */
const WINDOWS_INHERIT_ONLY_FLAG = 2;
/**
 * Identities whose `InheritOnly` write ACEs may be ignored: they map to the
 * creator of the new records (CREATOR OWNER, S-1-3-0) or to already-trusted
 * principals (SYSTEM, Administrators). Any other inherit-only writer would hold
 * write authority over the `spent`, `events` and marker records this guard
 * creates, so it counts as a writer and denies.
 */
const WINDOWS_INHERIT_ONLY_SAFE_SIDS = new Set(['S-1-3-0', 'S-1-5-18', 'S-1-5-32-544']);
/** Bound on the non-interactive ACL query; a hang is an unverifiable ACL. */
const WINDOWS_ACL_TIMEOUT_MS = 10_000;
/**
 * Fixed ACL query, shipped as an encoded command so no writable script file is
 * ever executed and no path is interpolated into command text. The attempt
 * directory arrives as a literal environment value; the output is one
 * tab-delimited record per Allow ACE (`A`, SID, rights, propagation flags),
 * the owner/current SIDs, the privileged roles the current token holds (`M`
 * lines) and a terminator. SIDs and numbers only — no path, no environment, no
 * request data. Rights and propagation are classified here, in one place: an
 * inherit-only ACE is ignored only for the trusted SIDs and otherwise counts as
 * a writer.
 */
const WINDOWS_ACL_SCRIPT = `$ErrorActionPreference = 'Stop'
$target = $env:NEXUS_GUARD_ACL_PATH
$acl = Get-Acl -LiteralPath $target
$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
$ownerSid = (New-Object System.Security.Principal.NTAccount($acl.Owner)).Translate([System.Security.Principal.SecurityIdentifier]).Value
$currentSid = $identity.User.Value
'O' + [char]9 + $ownerSid
'C' + [char]9 + $currentSid
if ((New-Object System.Security.Principal.WindowsPrincipal($identity)).IsInRole((New-Object System.Security.Principal.SecurityIdentifier('S-1-5-32-544')))) {
  'M' + [char]9 + 'S-1-5-32-544'
}
foreach ($rule in $acl.Access) {
  if ($rule.AccessControlType.ToString() -ne 'Allow') { continue }
  $sid = $rule.IdentityReference.Translate([System.Security.Principal.SecurityIdentifier]).Value
  $rights = [int32]$rule.FileSystemRights
  $flags = 0
  if ($rule.PropagationFlags -ne $null) { $flags = [int32]$rule.PropagationFlags }
  'A' + [char]9 + $sid + [char]9 + $rights + [char]9 + $flags
}
'E' + [char]9 + 'ok'
`;

/** The task environment contract. The only other variables read are
 * `SystemRoot`/`windir`, for the Windows ACL query's trusted executable path. */
const ENV_KEYS = Object.freeze({
  attemptDir: 'NEXUS_WORKFLOW_ATTEMPT_DIR',
  allowedUrl: 'NEXUS_WORKFLOW_ALLOWED_URL',
  dshRealpath: 'NEXUS_WORKFLOW_DSH_REALPATH',
});

/** The complete denial-category vocabulary (short, fixed, secret-free). */
const DENY = Object.freeze({
  malformedEnv: 'malformed_env',
  attemptDirMissing: 'attempt_dir_missing',
  attemptDirInsecure: 'attempt_dir_insecure',
  unsupportedTransport: 'unsupported_transport',
  foreignRuntime: 'foreign_runtime',
  packageChildRuntime: 'package_child_runtime',
  unclassifiableRequest: 'unclassifiable_request',
  unexpectedUrl: 'unexpected_url',
  unexpectedMethod: 'unexpected_method',
  alreadySpent: 'attempt_already_spent',
  filesystemError: 'filesystem_error',
  evidenceWriteFailed: 'evidence_write_failed',
});

const MALFORMED_LABELS = new Set([
  'not_node_runtime',
  ...Object.keys(ENV_KEYS).map((field) => `env_missing:${field}`),
  'dsh_realpath_not_absolute',
  'dsh_entry_unresolvable',
  'allowed_url_malformed',
  'allowed_url_not_http',
  'allowed_url_insecure_transport',
  'allowed_url_has_userinfo',
  'allowed_url_has_query_or_fragment',
  'allowed_url_not_model_endpoint',
  'allowed_url_no_host',
]);

const IS_NODE =
  typeof process === 'object' &&
  process !== null &&
  typeof process.versions === 'object' &&
  process.versions !== null &&
  typeof process.versions.node === 'string';

/** Denial surfaced to the caller as a rejected `fetch`. */
class RequestGuardDenied extends Error {
  constructor(category) {
    super(`nexus request guard denied (${category})`);
    this.name = 'NexusRequestGuardError';
    this.code = category;
  }
}


function readGuardEnv() {
  const values = {};
  const problems = [];
  for (const [field, key] of Object.entries(ENV_KEYS)) {
    const raw = process.env[key];
    if (typeof raw !== 'string' || raw.trim() === '') {
      problems.push(`env_missing:${field}`);
      continue;
    }
    values[field] = raw.trim();
  }
  return { values, problems };
}

function canonicalPath(value) {
  try {
    return realpathSync(isAbsolute(value) ? value : resolve(value));
  } catch {
    return null;
  }
}

function packageRootOf(filePath) {
  let current = dirname(filePath);
  for (let depth = 0; depth < MAX_PACKAGE_WALK; depth += 1) {
    if (existsSync(join(current, 'package.json'))) return current;
    const parent = dirname(current);
    if (parent === current || current === parse(current).root) return null;
    current = parent;
  }
  return null;
}

/**
 * `dsh` is the only runtime that may be admitted. Any other entry is `other`
 * and denied; when that entry sits inside the installed dsh package directory
 * the denial is labelled `package_child_runtime`, which is the same decision
 * with a drift diagnostic attached (a grandchild of dsh doing the fetch is
 * exactly the case that must be visible rather than mysterious).
 */
function classifyRuntime(dshCanonical) {
  const observed = resolveObservedEntry();
  if (dshCanonical !== null && observed !== null && observed === dshCanonical) {
    return { runtime: 'dsh', foreignCategory: null };
  }
  const packageRoot = dshCanonical === null ? null : packageRootOf(dshCanonical);
  const withinInstalledPackage =
    packageRoot !== null && observed?.startsWith(packageRoot + sep);
  return {
    runtime: 'other',
    foreignCategory: withinInstalledPackage ? DENY.packageChildRuntime : DENY.foreignRuntime,
  };
}

function resolveObservedEntry() {
  if (!IS_NODE || !Array.isArray(process.argv)) return null;
  const entry = process.argv[1];
  if (typeof entry !== 'string' || entry === '') return null;
  return canonicalPath(entry);
}

/**
 * Resolves the Windows PowerShell the ACL query may run, from the trusted
 * system location only. A bare `powershell.exe` is never executed: that would
 * let PATH or the working directory supply the binary. Returns the absolute
 * executable and its `SystemRoot`, or null when trust cannot be established —
 * a missing, relative or unresolvable root, a missing/non-file executable, a
 * reparse-point executable, or a resolved path that escapes `System32`.
 */
function resolveWindowsPowerShell() {
  const systemRoot = process.env.SystemRoot ?? process.env.windir ?? null;
  if (typeof systemRoot !== 'string' || systemRoot === '' || !isAbsolute(systemRoot)) return null;
  const expected = join(systemRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
  const expectedTail = ['WindowsPowerShell', 'v1.0', 'powershell.exe'].join(sep).toLowerCase();
  let fd;
  try {
    if (process.platform === 'win32') {
      if (lstatSync(expected).isSymbolicLink()) return null;
      if (!statSync(expected).isFile()) return null;
    } else {
      fd = openSync(expected, constants.O_RDONLY | constants.O_NOFOLLOW);
      if (!fstatSync(fd).isFile()) return null;
    }
    const resolved = realpathSync(expected);
    const resolvedSystem32 = realpathSync(join(systemRoot, 'System32'));
    if (!resolved.toLowerCase().startsWith(`${resolvedSystem32.toLowerCase()}${sep}`)) return null;
    if (!resolved.toLowerCase().endsWith(expectedTail)) return null;
    return { powershell: expected, systemRoot };
  } catch {
    return null;
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

/**
 * Proves a Windows attempt directory grants write access only to its owner,
 * SYSTEM (S-1-5-18) and Administrators (S-1-5-32-544). Returns a fixed problem
 * label when another identity could write or the ACL cannot be proven, and null
 * when it is verified.
 *
 * The query is a fixed encoded command (no script file, so nothing writable is
 * executed and nothing is interpolated), run by the absolute system PowerShell
 * resolved above with a minimal environment. The directory reaches the script
 * as a literal environment value, never in the command line, and the script
 * prints SIDs only — no path, no environment, no request data.
 */
function validateWindowsAttemptDirAcl(dir) {
  const trusted = resolveWindowsPowerShell();
  if (trusted === null) return 'attempt_dir_acl_unverifiable';
  let result;
  try {
    const encoded = Buffer.from(WINDOWS_ACL_SCRIPT, 'utf16le').toString('base64');
    result = spawnSync(
      trusted.powershell,
      ['-NoProfile', '-NonInteractive', '-EncodedCommand', encoded],
      {
        encoding: 'utf8',
        timeout: WINDOWS_ACL_TIMEOUT_MS,
        windowsHide: true,
        env: {
          SystemRoot: trusted.systemRoot,
          windir: trusted.systemRoot,
          // Fixed values under the trusted root: libuv backfills a missing TEMP
          // from the parent process, which would forward a caller-controlled
          // temp path into the query.
          TEMP: join(trusted.systemRoot, 'Temp'),
          TMP: join(trusted.systemRoot, 'Temp'),
          NEXUS_GUARD_ACL_PATH: dir,
        },
      },
    );
  } catch {
    return 'attempt_dir_acl_unverifiable';
  }
  if (result === null || result.error !== undefined || result.status !== 0) {
    return 'attempt_dir_acl_unverifiable';
  }
  if (typeof result.stdout !== 'string') return 'attempt_dir_acl_unverifiable';
  let ownerSid = null;
  let currentSid = null;
  let elevated = false;
  let terminated = false;
  const writers = [];
  for (const line of result.stdout.split(/\r?\n/)) {
    if (line === '') continue;
    const tab = line.indexOf('\t');
    if (tab < 0) return 'attempt_dir_acl_unverifiable';
    const tag = line.slice(0, tab);
    const value = line.slice(tab + 1);
    if (tag === 'O' && ownerSid === null && value !== '') ownerSid = value;
    else if (tag === 'C' && currentSid === null && value !== '') currentSid = value;
    else if (tag === 'M' && value === 'S-1-5-32-544') elevated = true;
    else if (tag === 'A') {
      const fields = value.split('\t');
      if (fields.length !== 3) return 'attempt_dir_acl_unverifiable';
      const [sid, rightsText, flagsText] = fields;
      const rights = Number(rightsText);
      const flags = Number(flagsText);
      if (sid === '' || !Number.isInteger(rights) || !Number.isInteger(flags)) {
        return 'attempt_dir_acl_unverifiable';
      }
      if ((rights & WINDOWS_WRITE_RIGHTS_MASK) === 0) continue;
      // An `InheritOnly` ACE grants nothing on this directory, but it does
      // apply to the records created in it (spent, events, marker). CREATOR
      // OWNER resolves to that creator and SYSTEM/Administrators are trusted,
      // so only those may be ignored; any other identity would hold write
      // authority over the guard's evidence and counts as a writer.
      const inheritOnly = (flags & WINDOWS_INHERIT_ONLY_FLAG) !== 0;
      if (inheritOnly && WINDOWS_INHERIT_ONLY_SAFE_SIDS.has(sid)) continue;
      writers.push(sid);
    } else if (tag === 'E' && value === 'ok') terminated = true;
    else return 'attempt_dir_acl_unverifiable';
  }
  if (!terminated || ownerSid === null || currentSid === null || writers.length === 0) {
    return 'attempt_dir_acl_unverifiable';
  }
  // Mirrors the POSIX ownership gate: the directory must belong to the process
  // that runs the attempt — or, on an elevated token, to the privileged
  // principals Windows gives elevated processes their state directories from
  // (Administrators, SYSTEM). Any other owner is never trusted.
  const ownerIsProcess = ownerSid === currentSid;
  const ownerIsPrivileged = elevated && WINDOWS_ACL_ALLOWED_SIDS.has(ownerSid);
  if (!ownerIsProcess && !ownerIsPrivileged) return 'attempt_dir_other_owner';
  const allowed = new Set([ownerSid, currentSid, ...WINDOWS_ACL_ALLOWED_SIDS]);
  for (const writer of writers) {
    if (!allowed.has(writer)) return 'attempt_dir_acl_insecure';
  }
  return null;
}

function validateAttemptDir(dir) {
  if (!isAbsolute(dir)) return { category: DENY.attemptDirMissing, problem: 'attempt_dir_not_absolute' };
  let fd;
  let stats;
  try {
    if (process.platform === 'win32') stats = statSync(dir);
    else {
      fd = openSync(dir, 'r');
      stats = fstatSync(fd);
    }
  } catch {
    return { category: DENY.attemptDirMissing, problem: 'attempt_dir_missing' };
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
  if (!stats.isDirectory()) return { category: DENY.attemptDirMissing, problem: 'attempt_dir_not_a_directory' };
  if (process.platform === 'win32') {
    // POSIX mode bits are synthetic on Windows, so the owner-only mask proves
    // nothing there; the DACL is verified instead and anything unprovable is a
    // denial, never an exemption.
    const aclProblem = validateWindowsAttemptDirAcl(dir);
    if (aclProblem !== null) return { category: DENY.attemptDirInsecure, problem: aclProblem };
  } else if ((stats.mode & OWNER_ONLY_MASK) !== 0) {
    return { category: DENY.attemptDirInsecure, problem: 'attempt_dir_not_owner_only' };
  }
  if (typeof process.getuid === 'function' && stats.uid !== process.getuid()) {
    return { category: DENY.attemptDirInsecure, problem: 'attempt_dir_other_owner' };
  }
  return { category: null, problem: null };
}

/**
 * Cleartext is only ever the deterministic loopback test origin (§6.3 item 2);
 * a non-loopback `http:` origin is refused as a configuration fault so a
 * mis-set driver URL cannot turn a live model call into cleartext egress.
 */
function validateAllowedUrl(raw) {
  let url;
  try {
    url = new URL(raw);
  } catch {
    return { href: null, problem: 'allowed_url_malformed' };
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    return { href: null, problem: 'allowed_url_not_http' };
  }
  if (url.hostname === '') return { href: null, problem: 'allowed_url_no_host' };
  if (url.protocol === 'http:' && !isLoopbackHostname(url.hostname)) {
    return { href: null, problem: 'allowed_url_insecure_transport' };
  }
  if (url.username !== '' || url.password !== '') {
    return { href: null, problem: 'allowed_url_has_userinfo' };
  }
  if (url.search !== '' || url.hash !== '') {
    return { href: null, problem: 'allowed_url_has_query_or_fragment' };
  }
  if (url.pathname !== MODEL_PATH) return { href: null, problem: 'allowed_url_not_model_endpoint' };
  return { href: url.href, problem: null };
}

/** Is this the deterministic loopback origin (`127.0.0.0/8`, `localhost`, `::1`)? */
function isLoopbackHostname(hostname) {
  if (LOOPBACK_HOSTNAMES.has(hostname)) return true;
  return /^127(\.\d{1,3}){3}$/.test(hostname);
}

function initialize() {
  const state = {
    runtime: 'other',
    foreignCategory: DENY.foreignRuntime,
    attemptDir: null,
    eventsDir: null,
    allowedHref: null,
    problems: [],
    configError: null,
    transportOk: false,
    eventCounter: 0,
    tainted: false,
    taintReason: null,
    markerWritten: false,
  };

  if (!IS_NODE) {
    state.problems.push('not_node_runtime');
    state.configError = DENY.malformedEnv;
    return state;
  }

  const { values, problems } = readGuardEnv();
  state.problems.push(...problems);

  let dshCanonical = null;
  if (values.dshRealpath !== undefined) {
    if (!isAbsolute(values.dshRealpath)) {
      state.problems.push('dsh_realpath_not_absolute');
    } else {
      dshCanonical = canonicalPath(values.dshRealpath);
      if (dshCanonical === null) state.problems.push('dsh_entry_unresolvable');
    }
  }
  const runtime = classifyRuntime(dshCanonical);
  state.runtime = runtime.runtime;
  state.foreignCategory = runtime.foreignCategory ?? DENY.foreignRuntime;

  let dirCategory = null;
  if (values.attemptDir !== undefined) {
    const dir = validateAttemptDir(values.attemptDir);
    if (dir.category === null) {
      state.attemptDir = values.attemptDir;
      const eventsDir = join(values.attemptDir, 'events');
      try {
        mkdirSync(eventsDir, { recursive: true, mode: 0o700 });
        // The channel is usable from here on: a directory-entry sync failure
        // below disqualifies the attempt but must not cost it the ability to
        // record why it was disqualified.
        state.eventsDir = eventsDir;
      } catch {
        state.problems.push('events_dir_unavailable');
        // No event channel exists at all, so there is no `denied` record that
        // could carry this failure: leave the durable disqualifier the taint
        // path owns instead of an attempt a later, durable run could read clean.
        taint(state, null, MARKER_REASONS.eventWriteFailed);
      }
      if (state.eventsDir !== null) {
        // The whole chain a later record depends on, synced before anything is
        // recorded: the `events` entry, the attempt directory's entry, and the
        // attempt directory's own parent entry (the last one `spend` also syncs
        // before it acknowledges an admission).
        try {
          syncDirectoryEntry(values.attemptDir);
          syncDirectoryEntry(dirname(values.attemptDir));
        } catch {
          // Both syncs open a directory for reading, so a readable attempt
          // directory and a readable parent are prerequisites of the durable
          // chain. A parent this process cannot read leaves the chain
          // unprovable: the attempt is tainted, and when the marker's own chain
          // cannot be synced either the child exits 78 by design. Continuing
          // would let an attempt whose disqualifier is not durable read as clean
          // after a power loss, which is the failure this path exists to stop.
          state.problems.push('events_dir_unsynced');
          taint(state, null, MARKER_REASONS.eventWriteFailed);
        }
        if (markerPresent(state)) {
          // A disqualifier that a previous process left behind governs every
          // process sharing this attempt directory: adopt it before any spend or
          // dispatch (the marker is re-synced, never overwritten), so a fresh
          // process with a healthy filesystem cannot read the attempt as clean.
          taint(state, null, MARKER_REASONS.eventWriteFailed);
        }
      }
    } else {
      state.problems.push(dir.problem);
      dirCategory = dir.category;
    }
  }

  if (values.allowedUrl !== undefined) {
    const allowed = validateAllowedUrl(values.allowedUrl);
    if (allowed.href === null) state.problems.push(allowed.problem);
    else state.allowedHref = allowed.href;
  }

  const malformed = state.problems.some((problem) => MALFORMED_LABELS.has(problem));
  if (malformed) state.configError = DENY.malformedEnv;
  else if (dirCategory !== null) state.configError = dirCategory;
  else if (state.attemptDir !== null && state.eventsDir === null) state.configError = DENY.filesystemError;
  return state;
}


/**
 * Flushes one directory entry to the device store. Windows cannot open a
 * directory for `fsync`; there the platform's own metadata journaling is the
 * durability story, exactly as the `spent` slot path already assumes.
 */
function syncDirectoryEntry(dirPath) {
  if (process.platform === 'win32') return;
  const dirFd = openSync(dirPath, 'r');
  try {
    fsyncSync(dirFd);
  } finally {
    closeSync(dirFd);
  }
}

/**
 * Creates `target` exclusively with owner-only bits and makes it durable before
 * returning: every byte reaches the file, the file is synced, then each of
 * `dirs` (child first) is synced so the new entries survive a power loss.
 * Throws on any failure — including a write that cannot progress — so a caller
 * never reports durability it does not have. The payload is encoded once and
 * accounted in bytes: `writeSync` reports bytes, so slicing the string by its
 * UTF-16 length would desynchronise the two and corrupt any non-ASCII record.
 */
function writeDurable(target, payload, dirs) {
  const fd = openSync(target, 'wx', 0o600);
  try {
    const bytes = Buffer.from(payload, 'utf8');
    let written = 0;
    while (written < bytes.length) {
      const wrote = writeSync(fd, bytes.subarray(written));
      if (!(wrote > 0)) throw new Error('guard record write made no progress');
      written += wrote;
    }
    fsyncSync(fd);
  } finally {
    closeSync(fd);
  }
  for (const dir of dirs) syncDirectoryEntry(dir);
}

/**
 * Syncs a record another process created first. Its entry is already visible,
 * but its creator may have failed before syncing it, so it is only trusted once
 * the file and each of `dirs` are durable here. `FlushFileBuffers` on Windows
 * needs a handle with write access, so the existing record is opened `r+` there
 * (non-truncating — its bytes are untouched); POSIX keeps the read-only open.
 */
function syncExisting(target, dirs) {
  const fd = openSync(target, process.platform === 'win32' ? 'r+' : 'r');
  try {
    fsyncSync(fd);
  } finally {
    closeSync(fd);
  }
  for (const dir of dirs) syncDirectoryEntry(dir);
}

/** Has any process sharing this attempt left the terminal evidence marker? */
function markerPresent(state) {
  if (state.attemptDir === null) return false;
  let fd;
  try {
    fd = openSync(join(state.attemptDir, MARKER_NAME), 'r');
    return true;
  } catch (error) {
    if (error !== null && typeof error === 'object' && error.code === 'ENOENT') return false;
    taint(state, null, MARKER_REASONS.eventWriteFailed);
    return true;
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

function writeEvent(state, kind, category, problems = null) {
  if (state.eventsDir === null) return false;
  const name = `${kind}-${process.pid}-${state.eventCounter}-${randomUUID().slice(0, 8)}.json`;
  state.eventCounter += 1;
  const record = {
    schema: EVENT_SCHEMA,
    kind,
    runtime: state.runtime,
    category,
    at: new Date().toISOString(),
  };
  if (problems !== null) record.problems = problems;
  try {
    writeDurable(join(state.eventsDir, name), JSON.stringify(record), [state.eventsDir]);
    return true;
  } catch {
    return false;
  }
}

function writeMarker(state, kind, reason) {
  if (state.markerWritten) return true;
  if (state.attemptDir === null) return false;
  const markerPath = join(state.attemptDir, MARKER_NAME);
  const record = {
    schema: MARKER_SCHEMA,
    reason,
    kind: kind ?? null,
    pid: process.pid,
    at: new Date().toISOString(),
  };
  try {
    // The marker is the disqualifier of an attempt whose directory chain just
    // proved un-syncable, so its own chain must be synced to the end: the
    // marker entry, the attempt directory entry and that directory's parent
    // entry — the same chain `spend` syncs. A marker that only reached the page
    // cache would let the attempt qualify again after a power loss.
    writeDurable(markerPath, JSON.stringify(record), [state.attemptDir, dirname(state.attemptDir)]);
    state.markerWritten = true;
    return true;
  } catch (error) {
    if (error !== null && typeof error === 'object' && error.code === 'EEXIST') {
      // Another process created the marker first. A visible entry is not proof
      // of durability — its creator may have died before syncing it — so the
      // existing record and its chain are synced here, and it is never
      // overwritten. Failing that, the caller's unrecordable path ends the run.
      try {
        syncExisting(markerPath, [state.attemptDir, dirname(state.attemptDir)]);
      } catch {
        return false;
      }
      state.markerWritten = true;
      return true;
    }
    return false;
  }
}

function terminateUnrecordable() {
  try {
    process.exit(UNRECORDABLE_EXIT_CODE);
  } catch {
  }
  try {
    process.kill(process.pid, 'SIGKILL');
  } catch {
  }
}

function taint(state, kind, reason) {
  if (state.tainted) return;
  state.tainted = true;
  state.taintReason = reason;
  if (!writeMarker(state, kind, reason)) terminateUnrecordable();
}

/**
 * A missing evidence channel is not a write failure: it only happens when the
 * configuration was already refused (no admission is possible then, because an
 * admission requires this very write to succeed).
 */
function persistEvent(state, kind, category, problems = null) {
  const written = writeEvent(state, kind, category, problems);
  if (!written && state.eventsDir !== null) taint(state, kind, MARKER_REASONS.eventWriteFailed);
  return written;
}

/**
 * The create is made durable before the caller may dispatch: an acknowledged
 * spend that a power loss can erase would leave the one authorized call spent
 * but not retryable. The token is written to its last byte, then synced, then
 * its directory entry and the parent's entry for that directory are synced; a
 * write that cannot progress denies instead of syncing a truncation. Event and
 * marker records use the same sequence, so their evidence is durable too.
 */
function spend(state) {
  const spentPath = join(state.attemptDir, SPENT_NAME);
  const payload = JSON.stringify({
    schema: SPENT_SCHEMA,
    pid: process.pid,
    at: new Date().toISOString(),
    category: ADMITTED_CATEGORY,
  });
  try {
    writeDurable(spentPath, payload, [state.attemptDir, dirname(state.attemptDir)]);
    return null;
  } catch (error) {
    if (error !== null && typeof error === 'object' && error.code === 'EEXIST') {
      return DENY.alreadySpent;
    }
    return DENY.filesystemError;
  }
}


/**
 * Returns the denial category, or null when the call may be admitted. Nothing
 * about the request is otherwise read, copied or recorded.
 */
function classifyRequest(state, input, init) {
  if (init !== undefined && init !== null && typeof init !== 'object') {
    return DENY.unclassifiableRequest;
  }

  let urlText = null;
  let method = null;
  if (typeof input === 'string') {
    urlText = input;
    method = init === undefined || init === null ? 'GET' : (init.method ?? 'GET');
  } else if (input instanceof URL) {
    urlText = input.href;
    method = init === undefined || init === null ? 'GET' : (init.method ?? 'GET');
  } else if (typeof Request === 'function' && input instanceof Request) {
    urlText = input.url;
    method = init === undefined || init === null ? input.method : (init.method ?? input.method);
  } else if (input !== null && typeof input === 'object' && typeof input.url === 'string') {
    urlText = input.url;
    method = init === undefined || init === null ? (input.method ?? 'GET') : (init.method ?? input.method);
  } else {
    return DENY.unclassifiableRequest;
  }

  let url;
  try {
    url = new URL(urlText);
  } catch {
    return DENY.unclassifiableRequest;
  }
  if (url.href !== state.allowedHref) return DENY.unexpectedUrl;
  if (typeof method !== 'string' || method.toUpperCase() !== 'POST') return DENY.unexpectedMethod;
  return null;
}

/** The forwarded init: the caller's objects, with `redirect` forced to `error`. */
function forwardedInit(init) {
  if (init === undefined || init === null) return { redirect: 'error' };
  return { ...init, redirect: 'error' };
}

function installGuard(state) {
  const captured = typeof globalThis.fetch === 'function' ? globalThis.fetch : null;
  state.transportOk = captured !== null;
  if (!state.transportOk) state.problems.push(DENY.unsupportedTransport);

  const guarded = async (input, init) => {
    const deny = (category) => {
      persistEvent(state, 'denied', category);
      return new RequestGuardDenied(category);
    };
    if (!state.transportOk) throw deny(DENY.unsupportedTransport);
    if (state.tainted) throw deny(DENY.evidenceWriteFailed);
    if (state.configError === DENY.malformedEnv) throw deny(DENY.malformedEnv);
    if (state.runtime !== 'dsh') throw deny(state.foreignCategory);
    if (state.configError !== null) throw deny(state.configError);
    const requestDenial = classifyRequest(state, input, init);
    if (requestDenial !== null) throw deny(requestDenial);
    if (markerPresent(state)) {
      // Another process disqualified this attempt after this process loaded:
      // adopt the marker before the slot exists, so no admission survives it.
      taint(state, null, MARKER_REASONS.eventWriteFailed);
      throw deny(DENY.evidenceWriteFailed);
    }
    const spendFailure = spend(state);
    if (spendFailure !== null) throw deny(spendFailure);
    if (markerPresent(state)) {
      // The marker landed while the slot was being written: the slot stays
      // spent (it was created and synced), nothing is recorded as admitted and
      // this call does not reach the transport.
      taint(state, null, MARKER_REASONS.eventWriteFailed);
      throw deny(DENY.evidenceWriteFailed);
    }
    if (!persistEvent(state, 'admitted', ADMITTED_CATEGORY)) throw deny(DENY.evidenceWriteFailed);
    if (markerPresent(state)) {
      // The marker can also land while the admitted record itself is being
      // written and synced. The slot is already spent, so the attempt is
      // disqualified here. Only the window between this check and the call
      // below remains; it is not closable without an external lock and is
      // bounded by the spent slot.
      taint(state, null, MARKER_REASONS.eventWriteFailed);
      throw deny(DENY.evidenceWriteFailed);
    }
    return captured(input, forwardedInit(init));
  };

  try {
    Object.defineProperty(globalThis, 'fetch', {
      configurable: false,
      enumerable: true,
      get: () => guarded,
      set: () => {},
    });
  } catch {
    state.problems.push(MARKER_REASONS.fetchNotReplaceable);
    taint(state, null, MARKER_REASONS.fetchNotReplaceable);
    terminateUnrecordable();
  }
}

const guardState = initialize();
installGuard(guardState);
persistEvent(guardState, 'loaded', LOADED_CATEGORY, guardState.problems);
