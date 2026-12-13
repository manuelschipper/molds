#!/usr/bin/env python3
"""Run one molds flow against a disposable PostgreSQL and print the evidence."""

import argparse
import json
import os
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "conformance"))
from postgres_fixture import (  # noqa: E402
    POSTGRES_IMAGE, postgres_container_argv, postgres_is_ready,
)

STEP_TIMEOUT_SECONDS = 60
EXCERPT_LINES = 20
EXCERPT_CHARS = 2000

HELP = """\
Builds this worktree's molds, starts a disposable PostgreSQL 16 container
through `docker` (Docker, or Podman behind a `docker` script),
runs `molds init` against it, runs every step of FLOW, prints each step's
command, exit code, output excerpt, and PASS or FAIL, and removes the
container and temporary folders on exit, failure, or interrupt. Runs at the
same time never share a container, port, or folder.

Each step runs from an empty work directory under a temporary HOME,
XDG_CONFIG_HOME, and TMPDIR, with every MOLDS_* variable removed except
MOLDS_DATABASE_URL, the disposable database's app URL, and with stdin empty
unless the step gives `stdin`. Steps share the one database, in order. Each
step runs in its own process group; when it exits, times out, or the harness
is interrupted, anything left in that group gets SIGTERM, then SIGKILL after
5 seconds.

A flow file is JSON:

  {
    "description": "What the flow shows.",
    "steps": [
      {
        "name": "a stale base revision is refused",
        "run": ["molds", "title", "demo-1", "New", "--base-revision", "1", "--json"],
        "stdin": "optional text for the command's standard input",
        "expect": {
          "exit": 20,
          "json": {"/error": "cas_conflict"},
          "text": "optional substring"
        }
      }
    ]
  }

`run` is an argv list; a first element of `molds` is the built binary.
`expect.exit` defaults to 0. `expect.json` maps JSON Pointers (RFC 6901) to
the exact values expected in the JSON envelope (a boolean never equals a
number), read from stdout when the
command exits 0 and from stderr otherwise. `expect.text` must appear in stdout
or stderr. A step that runs longer than %d seconds fails. Every step runs even
after one fails.

Exit status: 0 when every step passed, 1 when a step failed, 2 when the flow
file or the harness itself failed.
""" % STEP_TIMEOUT_SECONDS


class HarnessError(Exception):
    pass


def main():
    parser = argparse.ArgumentParser(
        description=HELP, formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("flow", metavar="FLOW", type=Path, help="the flow file to run")
    flow_path = parser.parse_args().flow

    # Turn SIGTERM and SIGHUP into SystemExit so the finally block below tears
    # down; SIGINT already raises KeyboardInterrupt.
    for number in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, lambda received, frame: sys.exit(128 + received))

    try:
        flow = load_flow(flow_path)
    except HarnessError as error:
        print(f"verify: {error}", file=sys.stderr)
        return 2

    container = f"molds-verify-{os.getpid()}-{uuid.uuid4().hex[:8]}"
    temporary = Path(tempfile.mkdtemp(prefix="molds-verify-"))
    try:
        binary = build_molds()
        database_url = start_database(container, binary, temporary)
        return run_flow(flow_path, flow, binary, database_url, temporary)
    except HarnessError as error:
        print(f"verify: {error}", file=sys.stderr)
        return 2
    finally:
        subprocess.run(
            # -v also removes the anonymous volume the image declares for
            # its data directory.
            ["docker", "rm", "-f", "-v", container],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        shutil.rmtree(temporary, ignore_errors=True)


def load_flow(path):
    try:
        flow = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise HarnessError(f"cannot read flow {path}: {error}")
    steps = flow.get("steps") if isinstance(flow, dict) else None
    if not isinstance(steps, list) or not steps:
        raise HarnessError(f"{path}: `steps` must be a nonempty list")
    for index, step in enumerate(steps, 1):
        run = step.get("run") if isinstance(step, dict) else None
        if (
            not isinstance(run, list) or not run
            or not all(isinstance(item, str) for item in run)
        ):
            raise HarnessError(f"{path}: step {index}: `run` must be a nonempty list of strings")
        if not isinstance(step.get("expect", {}), dict):
            raise HarnessError(f"{path}: step {index}: `expect` must be an object")
        unknown = set(step) - {"name", "run", "stdin", "expect"}
        unknown |= set(step.get("expect", {})) - {"exit", "json", "text"}
        if unknown:
            raise HarnessError(f"{path}: step {index}: unknown keys {sorted(unknown)}")
    return flow


def build_molds():
    print("verify: building molds", file=sys.stderr)
    build = run_owned(
        ["cargo", "build", "-p", "molds", "--locked", "--message-format=json-render-diagnostics"],
        cwd=ROOT, env=os.environ,
    )
    if build.returncode:
        raise HarnessError(f"cargo build failed:\n{build.stderr}")
    # Cargo names the binary it built, wherever CARGO_TARGET_DIR points.
    for line in build.stdout.splitlines():
        message = json.loads(line)
        if message.get("reason") == "compiler-artifact" and message["target"]["name"] == "molds" \
                and message.get("executable"):
            return message["executable"]
    raise HarnessError("cargo build reported no molds executable")


def start_database(container, binary, temporary):
    print("verify: starting PostgreSQL", file=sys.stderr)
    start = subprocess.run(postgres_container_argv(container), capture_output=True, text=True)
    if start.returncode:
        raise HarnessError(f"docker run failed:\n{start.stderr}")
    # Docker chose the host port while binding it, so a concurrent run cannot
    # take it between the choice and the bind.
    published = subprocess.run(
        ["docker", "port", container, "5432/tcp"], capture_output=True, text=True,
    )
    port = int(published.stdout.splitlines()[0].rsplit(":", 1)[1])
    for _ in range(120):
        if postgres_is_ready(container) and port_open(port):
            break
        time.sleep(0.25)
    else:
        raise HarnessError("PostgreSQL did not become ready")

    for directory in ("home", "work", "tmp"):
        (temporary / directory).mkdir()
    env = step_environment(temporary)
    env["MOLDS_ADMIN_URL"] = f"postgres://molds:molds@127.0.0.1:{port}/molds?sslmode=disable"
    init = run_owned(
        [binary, "init", "--json"], cwd=temporary / "work", env=env,
        timeout=STEP_TIMEOUT_SECONDS,
    )
    if init.returncode is None:
        raise HarnessError(f"molds init timed out after {STEP_TIMEOUT_SECONDS} s")
    if init.returncode:
        raise HarnessError(f"molds init exited {init.returncode}:\n{init.stderr}")
    return json.loads(init.stdout)["result"]["database_url"]


def port_open(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.25):
            return True
    except OSError:
        return False


def step_environment(temporary):
    env = {key: value for key, value in os.environ.items() if not key.startswith("MOLDS_")}
    env["HOME"] = str(temporary / "home")
    env["XDG_CONFIG_HOME"] = str(temporary / "home" / ".config")
    # molds puts a child runtime's isolated HOME here, so even one left by a
    # killed process goes with the temporary folder.
    env["TMPDIR"] = str(temporary / "tmp")
    return env


def run_owned(argv, *, cwd, env, stdin=None, timeout=None):
    """Runs argv in its own process group and stops whatever is left of that
    group when it exits, times out, or the harness is interrupted, so no
    descendant outlives the harness. The returncode is None on timeout."""
    process = subprocess.Popen(
        argv, cwd=cwd, env=env, text=True, start_new_session=True,
        stdin=subprocess.DEVNULL if stdin is None else subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        stdout, stderr = process.communicate(stdin, timeout=timeout)
        returncode = process.returncode
    except subprocess.TimeoutExpired:
        stop_group(process)
        try:
            stdout, stderr = process.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            # Only a process that left the group can still hold the pipes.
            stdout, stderr = "", ""
        returncode = None
    finally:
        stop_group(process)
    return subprocess.CompletedProcess(argv, returncode, stdout, stderr)


def stop_group(process):
    """SIGTERM gives molds the chance to forward the signal to an external
    command and remove its isolated HOME; SIGKILL ends what remains."""
    for number in (signal.SIGTERM, signal.SIGKILL):
        deadline = time.monotonic() + 5
        try:
            os.killpg(process.pid, number)
            while time.monotonic() < deadline:
                # Reap the group leader: its zombie would keep the group alive.
                process.poll()
                os.killpg(process.pid, 0)
                time.sleep(0.05)
        except ProcessLookupError:
            return


def run_flow(flow_path, flow, binary, database_url, temporary):
    env = step_environment(temporary)
    env["MOLDS_DATABASE_URL"] = database_url
    print(f"flow: {flow_path}")
    if flow.get("description"):
        print(f"description: {flow['description']}")
    print(f"molds: {worktree_revision()}")
    print(f"postgres: {POSTGRES_IMAGE}")

    passed = 0
    for index, step in enumerate(flow["steps"], 1):
        argv = list(step["run"])
        if argv[0] == "molds":
            argv[0] = binary
        print()
        print(f"step {index}: {step.get('name', '')}".rstrip())
        print(f"$ {shlex.join(step['run'])}")
        try:
            result = run_owned(
                argv, cwd=temporary / "work", env=env, stdin=step.get("stdin"),
                timeout=STEP_TIMEOUT_SECONDS,
            )
        except OSError as error:
            print(f"FAIL: {error}")
            continue
        if result.returncode is not None:
            print(f"exit {result.returncode}")
        for stream, text in (("stdout", result.stdout), ("stderr", result.stderr)):
            if text.strip():
                print(f"{stream}:")
                print(excerpt(text))
        if result.returncode is None:
            print(f"FAIL: timed out after {STEP_TIMEOUT_SECONDS} s")
            continue
        failures = check(step.get("expect", {}), result)
        if failures:
            for failure in failures:
                print(f"FAIL: {failure}")
        else:
            passed += 1
            print("PASS")

    total = len(flow["steps"])
    print()
    print(f"{'PASS' if passed == total else 'FAIL'}: {passed}/{total} steps passed")
    return 0 if passed == total else 1


def worktree_revision():
    head = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True, text=True,
    ).stdout.strip()
    dirty = subprocess.run(
        ["git", "status", "--porcelain"], cwd=ROOT, capture_output=True, text=True,
    ).stdout.strip()
    return f"{head} (uncommitted changes)" if dirty else head


def excerpt(text):
    lines = text.rstrip("\n").splitlines()
    shown = "\n".join(f"  {line}" for line in lines[:EXCERPT_LINES])
    if len(shown) > EXCERPT_CHARS:
        shown = shown[:EXCERPT_CHARS] + " …"
    if len(lines) > EXCERPT_LINES:
        shown += f"\n  … {len(lines) - EXCERPT_LINES} more lines"
    return shown


def check(expect, result):
    failures = []
    exit_code = expect.get("exit", 0)
    if result.returncode != exit_code:
        failures.append(f"exit: expected {exit_code}, got {result.returncode}")
    if "text" in expect and expect["text"] not in result.stdout + result.stderr:
        failures.append(f"text: {expect['text']!r} not in output")
    if expect.get("json"):
        stream = result.stdout if result.returncode == 0 else result.stderr
        try:
            envelope = json.loads(stream)
        except ValueError:
            return failures + ["json: output is not one JSON document"]
        for pointer, expected in expect["json"].items():
            try:
                actual = resolve(envelope, pointer)
            except LookupError:
                failures.append(f"json {pointer}: absent")
                continue
            if not json_equal(actual, expected):
                failures.append(
                    f"json {pointer}: expected {json.dumps(expected)}, got {json.dumps(actual)}"
                )
    return failures


def json_equal(left, right):
    """Compares JSON values exactly; Python alone counts True == 1."""
    if isinstance(left, bool) or isinstance(right, bool):
        return type(left) is type(right) and left == right
    if isinstance(left, dict) and isinstance(right, dict):
        return left.keys() == right.keys() and all(json_equal(left[key], right[key]) for key in left)
    if isinstance(left, list) and isinstance(right, list):
        return len(left) == len(right) and all(map(json_equal, left, right))
    if isinstance(left, (dict, list)) or isinstance(right, (dict, list)):
        return False
    return left == right


def resolve(document, pointer):
    """Resolves an RFC 6901 JSON Pointer, raising LookupError when absent."""
    if pointer == "":
        return document
    if not pointer.startswith("/"):
        raise LookupError(pointer)
    for token in pointer[1:].split("/"):
        token = token.replace("~1", "/").replace("~0", "~")
        if isinstance(document, list):
            if not token.isdigit() or int(token) >= len(document):
                raise LookupError(pointer)
            document = document[int(token)]
        elif isinstance(document, dict) and token in document:
            document = document[token]
        else:
            raise LookupError(pointer)
    return document


if __name__ == "__main__":
    raise SystemExit(main())
