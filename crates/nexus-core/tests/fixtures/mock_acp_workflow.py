#!/usr/bin/env python3
"""Hermetic ACP stdio agent fixture for nexus-agent-host lifecycle tests (v1.186 P1 T1).

Speaks the real ACP wire protocol (newline-delimited JSON-RPC 2.0) over
stdio: `initialize`, `session/new`, `session/prompt`, `session/cancel`.
It is NOT an echo: every prompt returns a deterministic non-echo
transformation (`echo:<prompt>` would be an echo; this returns
`transformed:<prompt>`), so tests can prove real agent output flowed.

Modes (env vars, all optional):
  - BLOCK_PROMPT=1   after receiving session/prompt, never respond (the
                     host's streaming timeout / cancel path is exercised).
  - EOF_AFTER_INIT=1 respond to initialize, then exit 0 immediately —
                     the host must surface EOF as a typed failure, not
                     success.
  - EOF_AFTER_INIT_FROM_RUN=n (n >= 1) as EOF_AFTER_INIT, but only from the
                     n-th fixture start recorded in ACP_FIXTURE_LOG. Lets a
                     test separate a PASSING bounded readiness probe (run 1)
                     from a FAILING later session launch (run n), so
                     post-ready launch failure is distinguished from a broken
                     recipe.
  - DELAYED_CANCEL_ACK=1  wait 2s after session/cancel before exiting (cooperative cancel evidence).
  - OVERSIZED_UPDATE=1    emit a single agent_message_chunk whose UTF-8 byte
                     length exceeds 256KiB while its code-point count does not,
                     so byte-boundary (not character-boundary) overflow is
                     exercised.
  - STALL_AFTER_INIT=1    respond to initialize then stall without further input.
  - DESCENDANT=1     spawn a child process that outlives the fixture; the
                     host's owned process-tree shutdown must reap the exact
                     child (never a reused/unowned PID). By default the
                     fixture kills and reaps that child on every exit path, so
                     tests that expect the descendant to be gone after a
                     surviving-leader teardown stay leak-free.
  - DESCENDANT_SURVIVES=1  leave the DESCENDANT running when the fixture exits
                     on its own AND let it inherit this process' stdout, so a
                     leader can exit while a live same-group descendant stays
                     behind and the ACP output pipe stays open (no EOF can
                     complete a pending request). The test then owns that
                     descendant's cleanup; a host that signals the group reaps
                     it anyway.
  - EXIT_BEFORE_INIT_REPLY_FROM_RUN=n  exit on the n-th (and later) run upon
                     receiving `initialize`, WITHOUT replying, so only the exit
                     watcher can report the death.
  - EXIT_ON_SESSION_NEW_FROM_RUN=n  exit on the n-th (and later) run upon
                     receiving `session/new`, WITHOUT replying — the same
                     watcher evidence for the second handshake step.
  - ACP_FIXTURE_PROMPT_GATE_DIR=<dir>  hold every prompt until the test
                     releases it: the prompt is logged (its evidence recorded)
                     and then the peer waits for `<dir>/release-<n>`, where
                     `<n>` is that prompt's 1-based position among the prompts
                     recorded in ACP_FIXTURE_LOG. This makes a mid-state edit
                     deterministic — the test knows a state boundary has
                     rendered its prompt and the step is genuinely in flight
                     while it edits durable state, without sleeping.
                     `ACP_FIXTURE_PROMPT_GATE_TIMEOUT_S` (default 60) bounds the
                     wait so a missing release can never hang a run.
  - ACP_FIXTURE_STOP_REASON=<reason>  the `stopReason` this fixture reports for
                     a completed `session/prompt`. Accepts exactly the five ACP
                     wire spellings (`end_turn`, `max_tokens`,
                     `max_turn_requests`, `refusal`, `cancelled`); default
                     `end_turn`. Any other value fails fixture setup (exit 2 +
                     a `setup_failed` log line) instead of silently defaulting,
                     so a typo can never masquerade as a successful turn. A
                     fixture knob for tests, not application configuration.
  - ACP_FIXTURE_PROMPT_ERROR=1  answer `session/prompt` with a deterministic
                     JSON-RPC error instead of a stop reason, so the wire-level
                     prompt failure path is selectable. It never invokes a
                     model and never touches the prompt text.

The fixture writes sanitized evidence (cwd, pid, request log) to the path
in ACP_FIXTURE_LOG (one JSON object per line). It never writes secrets.
"""

import json
import os
import subprocess
import sys
import time

LOG_PATH = os.environ.get("ACP_FIXTURE_LOG")
BLOCK_PROMPT = os.environ.get("BLOCK_PROMPT") == "1"
DESCENDANT = os.environ.get("DESCENDANT") == "1"
DESCENDANT_SURVIVES = os.environ.get("DESCENDANT_SURVIVES") == "1"
DELAYED_CANCEL_ACK = os.environ.get("DELAYED_CANCEL_ACK") == "1"
OVERSIZED_UPDATE = os.environ.get("OVERSIZED_UPDATE") == "1"
STALL_AFTER_INIT = os.environ.get("STALL_AFTER_INIT") == "1"
PROMPT_GATE_DIR = os.environ.get("ACP_FIXTURE_PROMPT_GATE_DIR")
PROMPT_GATE_TIMEOUT_S = float(os.environ.get("ACP_FIXTURE_PROMPT_GATE_TIMEOUT_S") or "60")

# The five ACP wire spellings of `stopReason` this fixture can report.
STOP_REASONS = ("end_turn", "max_tokens", "max_turn_requests", "refusal", "cancelled")
# An UNSET knob is the default `end_turn`; an empty value is a value like any
# other, so it fails setup below instead of being taken for unset.
_RAW_STOP_REASON = os.environ.get("ACP_FIXTURE_STOP_REASON")
STOP_REASON = "end_turn" if _RAW_STOP_REASON is None else _RAW_STOP_REASON
# `None` when the knob is usable; otherwise the rejected value. Reported to the
# log and to stderr, then a setup failure — a typo must never look like a
# successful `end_turn` turn.
INVALID_STOP_REASON = None if STOP_REASON in STOP_REASONS else STOP_REASON
PROMPT_ERROR = os.environ.get("ACP_FIXTURE_PROMPT_ERROR") == "1"

def _prior_run_count():
    """Fixture starts already recorded in the shared log (0 for the first)."""
    if not LOG_PATH or not os.path.exists(LOG_PATH):
        return 0
    count = 0
    with open(LOG_PATH, encoding="utf-8") as fh:
        for line in fh:
            try:
                if json.loads(line).get("event") == "start":
                    count += 1
            except json.JSONDecodeError:
                continue
    return count


def _eof_after_init_enabled():
    if os.environ.get("EOF_AFTER_INIT") == "1":
        return True
    from_run = os.environ.get("EOF_AFTER_INIT_FROM_RUN")
    if not from_run:
        return False
    try:
        threshold = int(from_run)
    except ValueError:
        return False
    # Runs are 1-indexed: this start is run number (_prior_run_count() + 1).
    return (_prior_run_count() + 1) >= threshold


def _exit_at_stage(knob):
    """Exit on the n-th (and later) run named by `knob`, before replying.

    Lets a test select WHICH host handshake exit watcher sees the leader's
    death (initialize or session/new), with no reply and no EOF on the output
    pipe to complete the SDK request first.
    """
    from_run = os.environ.get(knob)
    if not from_run:
        return False
    try:
        threshold = int(from_run)
    except ValueError:
        return False
    return (_prior_run_count() + 1) >= threshold


EOF_AFTER_INIT = _eof_after_init_enabled()
# Exit without replying, on the selected run: the host's exit watcher (never an
# EOF on the still-open output pipe) must observe the death.
EXIT_BEFORE_INIT_REPLY = _exit_at_stage("EXIT_BEFORE_INIT_REPLY_FROM_RUN")
EXIT_ON_SESSION_NEW = _exit_at_stage("EXIT_ON_SESSION_NEW_FROM_RUN")

_descendant = None


def log(entry):
    if LOG_PATH:
        with open(LOG_PATH, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(entry) + "\n")


def send(obj):
    # Raw UTF-8 JSON: a 384 KiB update must stay below the client's 1 MiB
    # stdout-line bound instead of inflating past it via \uXXXX escapes.
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def reply(req, result):
    send({"jsonrpc": "2.0", "id": req.get("id"), "result": result})


def reply_error(req, code, message):
    send({"jsonrpc": "2.0", "id": req.get("id"), "error": {"code": code, "message": message}})


def notify(method, params):
    send({"jsonrpc": "2.0", "method": method, "params": params})


def _logged_prompt_count():
    """How many prompts the shared log already records."""
    if not LOG_PATH or not os.path.exists(LOG_PATH):
        return 0
    count = 0
    with open(LOG_PATH, encoding="utf-8") as fh:
        for line in fh:
            try:
                if json.loads(line).get("event") == "prompt":
                    count += 1
            except json.JSONDecodeError:
                continue
    return count


def await_prompt_gate():
    """Hold the prompt just logged until the test releases it (gated mode only).

    The prompt evidence is already durable when this blocks, so a test can
    observe that the state boundary rendered its prompt and then edit durable
    state while the step is genuinely in flight — no sleeping. The release is
    keyed by the prompt's 1-based position in the SHARED log, so a fresh peer
    process for the same run continues the same sequence.
    """
    if not PROMPT_GATE_DIR:
        return
    index = _logged_prompt_count()
    release = os.path.join(PROMPT_GATE_DIR, "release-%d" % index)
    deadline = time.monotonic() + PROMPT_GATE_TIMEOUT_S
    while not os.path.exists(release):
        if time.monotonic() > deadline:
            log({"event": "prompt_gate_timeout", "index": index})
            return
        time.sleep(0.02)
    log({"event": "prompt_released", "index": index})


def main():
    global _descendant
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    if INVALID_STOP_REASON is not None:
        # Fail setup loudly: an unrecognized stop reason would otherwise be
        # answered as a successful turn and hide the test's own typo.
        log({
            "event": "setup_failed",
            "knob": "ACP_FIXTURE_STOP_REASON",
            "value": INVALID_STOP_REASON,
            "allowed": list(STOP_REASONS),
        })
        sys.stderr.write(
            "mock_acp_workflow: invalid ACP_FIXTURE_STOP_REASON %r (allowed: %s)\n"
            % (INVALID_STOP_REASON, ", ".join(STOP_REASONS))
        )
        sys.exit(2)
    log({"event": "start", "pid": os.getpid(), "cwd": os.getcwd()})

    if DESCENDANT:
        # Spawn a child that outlives us; the host must reap the exact
        # owned process tree on shutdown. A descendant that must SURVIVE the
        # leader also inherits this process' stdout, so the ACP output pipe
        # stays open after the leader exits and the host's pending request
        # cannot complete by EOF — the exit watcher must observe the death.
        _descendant = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(3600)"],
            stdout=None if DESCENDANT_SURVIVES else subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        log({"event": "descendant_spawned", "child_pid": _descendant.pid})

    session_id = None
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError:
            continue
        method = req.get("method")
        params = req.get("params") or {}
        log({"event": "request", "method": method, "id": req.get("id")})

        if method == "initialize":
            if EXIT_BEFORE_INIT_REPLY:
                log({"event": "exit_before_init_reply"})
                return
            send({
                "jsonrpc": "2.0",
                "id": req.get("id"),
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": {"loadSession": False},
                    "agentInfo": {"name": "mock-acp-workflow", "version": "1.0.0"},
                },
            })
            if EOF_AFTER_INIT:
                log({"event": "eof_after_init"})
                return
            if STALL_AFTER_INIT:
                log({"event": "stall_after_init"})
                time.sleep(3600)
                return
        elif method == "session/new":
            if EXIT_ON_SESSION_NEW:
                log({"event": "exit_on_session_new"})
                return
            session_id = "mock-session-%d" % os.getpid()
            log({"event": "session_new", "session_id": session_id, "cwd": params.get("cwd")})
            reply(req, {"sessionId": session_id})
        elif method == "session/prompt":
            prompt = ""
            for block in params.get("prompt", []):
                if block.get("type") == "text":
                    prompt += block.get("text", "")
            log({"event": "prompt", "session_id": params.get("sessionId"), "prompt": prompt})
            if PROMPT_ERROR:
                # Deterministic wire-level prompt failure: the JSON-RPC error
                # path is not otherwise selectable from the existing knobs, and
                # this never involves a model.
                log({"event": "prompt_error", "session_id": params.get("sessionId")})
                reply_error(req, -32000, "mock_acp_workflow: deterministic prompt error")
                continue
            # Gated mode: the prompt evidence above is durable before this
            # blocks, so a test can edit durable state while the step is in
            # flight (no-op when the gate is unset).
            await_prompt_gate()
            if BLOCK_PROMPT:
                # Never respond to the prompt, but keep reading stdin so a
                # session/cancel notification is observed and recorded.
                log({"event": "prompt_blocked"})
                for raw_line in sys.stdin:
                    line = raw_line.strip()
                    if not line:
                        continue
                    try:
                        cancel_req = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if cancel_req.get("method") == "session/cancel":
                        log({"event": "cancel", "session_id": cancel_req.get("params", {}).get("sessionId")})
                        if DELAYED_CANCEL_ACK:
                            time.sleep(2)
                        return
                return
            # Deterministic non-echo transformation.
            chunk_text = "transformed:" + prompt
            if OVERSIZED_UPDATE:
                # 96Ki code points x 4 UTF-8 bytes = 384KiB > 256KiB byte budget,
                # while the character count stays below the byte limit.
                chunk_text = "\U0001f389" * (96 * 1024)
            notify("session/update", {
                "sessionId": params.get("sessionId"),
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": chunk_text},
                },
            })
            reply(req, {"stopReason": STOP_REASON})
        elif method == "session/cancel":
            log({"event": "cancel", "session_id": params.get("sessionId")})
            if DELAYED_CANCEL_ACK:
                time.sleep(2)
            # Acknowledge cancellation; the prompt loop above is blocked so
            # the host proceeds to owned process-tree termination.
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": params.get("sessionId"),
                "update": {"sessionUpdate": "agent_message_chunk",
                           "content": {"type": "text", "text": "cancelled"}},
            }})
        else:
            reply_error(req, -32601, "method not found: %s" % method)

    log({"event": "eof"})
    # The descendant's lifetime is owned by the __main__ `finally`, so every
    # exit path — normal return, the initialize-EOF return, an exception, a
    # log-write failure — reaps it; Rust-side records are for assertions, not
    # ownership.


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        # Interactive Ctrl-C during a manual run is a normal exit.
        pass
    finally:
        # The descendant stays in THIS process group on purpose (the host's
        # owned-group teardown semantics depend on it), so a process-group
        # kill would take the fixture down too — SIGKILL the acquired pid
        # and reap it instead. Never dependent on reaching main()'s tail.
        # DESCENDANT_SURVIVES is the one exception: a test that needs a live
        # group member after the leader exits owns that cleanup itself.
        if _descendant is not None and not DESCENDANT_SURVIVES:
            try:
                _descendant.kill()
            except OSError:
                # The descendant already exited; nothing to reap.
                pass
            try:
                _descendant.wait()
            except OSError:
                pass
