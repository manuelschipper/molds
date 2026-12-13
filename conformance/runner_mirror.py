#!/usr/bin/env python3
"""Public-surface conformance through the Runner and Mirror package fixtures."""

import json
import os
import runpy
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import types
from pathlib import Path

from extension_status import assert_status
from postgres_fixture import postgres_container_argv, postgres_is_ready
from runtime_credentials import runtime_environment

ROOT = Path(__file__).resolve().parents[1]
# macOS has no /bin/true or /bin/false; resolve them from PATH.
TRUE = shutil.which("true")
FALSE = shutil.which("false")


def run(command, *, env=None, cwd=None, stdin=None, expected=0, timeout=60):
    result = subprocess.run(
        [str(item) for item in command], env=env, cwd=cwd, input=stdin,
        text=True, capture_output=True, timeout=timeout,
    )
    if result.returncode != expected:
        raise AssertionError(
            f"{command} exited {result.returncode}, expected {expected}\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    return result.stdout.strip()


def published_port(container):
    # Docker chose the host port while binding it, so no other process can take
    # it between the choice and the bind.
    return int(run(["docker", "port", container, "5432/tcp"]).rsplit(":", 1)[1])


def sql(container, statement):
    return run([
        "docker", "exec", "-i", container, "psql", "-U", "molds", "-d", "molds",
        "-X", "-A", "-t", "-v", "ON_ERROR_STOP=1",
    ], stdin=statement)


def molds(env, cwd, *arguments, expected=0):
    output = run([env["MOLDS_BIN"], *arguments], env=env, cwd=cwd, expected=expected)
    if not output:
        return None
    try:
        return json.loads(output)
    except json.JSONDecodeError:
        return output


def apply_bootstrap(container, package):
    sql(container, (package / "bootstrap.sql").read_text())


def assert_bootstrap_required(command, env, cwd, schema):
    result = subprocess.run(
        [str(item) for item in command],
        env=env,
        cwd=cwd,
        text=True,
        capture_output=True,
        timeout=60,
    )
    assert result.returncode == 1, result
    assert f"extension schema {schema} is missing" in result.stderr, result.stderr
    assert 'psql "$MOLDS_ADMIN_URL" -X -v ON_ERROR_STOP=1 -f' in result.stderr


def assert_mirror_reset_precedes_events():
    namespace = runpy.run_path(str(ROOT / "conformance/packages/mirror/molds-mirror"))
    globals_ = namespace["watch"].__globals__
    applied = []
    resets = []
    error = {
        "schema_version": 1,
        "error": "reset_required",
        "exit_code": 24,
        "message": "rebuild",
        "start_cursor": "new:start:0",
    }

    class Process:
        stdout = iter([])
        stderr = iter([json.dumps(error)])
        returncode = 24

        def poll(self):
            return self.returncode

        def wait(self):
            return self.returncode

    globals_["saved_cursor"] = lambda: None
    globals_["require_bound_project"] = lambda: None
    globals_["apply_events"] = lambda events: applied.extend(events)
    globals_["reset_projection"] = lambda cursor: resets.append(cursor)
    globals_["subprocess"] = types.SimpleNamespace(
        Popen=lambda *_, **__: Process(),
        PIPE=subprocess.PIPE,
    )
    try:
        namespace["watch"]()
    except RuntimeError as error:
        assert "restart watch mode" in str(error)
    else:
        raise AssertionError("mirror watch returned success after an epoch reset")
    assert not applied
    assert resets == ["new:start:0"]


def assert_mirror_drains_stderr_concurrently():
    namespace = runpy.run_path(str(ROOT / "conformance/packages/mirror/molds-mirror"))
    globals_ = namespace["watch"].__globals__
    drained = threading.Event()

    class Stdout:
        def __iter__(self):
            if not drained.wait(30):
                raise AssertionError("mirror did not drain stderr while waiting for stdout")
            return iter([])

    def stderr():
        drained.set()
        yield "diagnostic\n"

    stderr_stream = stderr()

    class Process:
        stdout = Stdout()
        stderr = stderr_stream
        returncode = 0

        def poll(self):
            return self.returncode

        def wait(self):
            return self.returncode

    globals_["saved_cursor"] = lambda: None
    globals_["require_bound_project"] = lambda: None
    globals_["subprocess"] = types.SimpleNamespace(
        Popen=lambda *_, **__: Process(),
        PIPE=subprocess.PIPE,
    )
    namespace["watch"]()
    assert drained.is_set()


def main():
    assert_mirror_reset_precedes_events()
    assert_mirror_drains_stderr_concurrently()
    container = f"molds-conformance-mirror-{os.getpid()}"
    temporary = Path(tempfile.mkdtemp(prefix="molds-conformance-mirror-"))
    try:
        run(postgres_container_argv(container))
        port = published_port(container)
        for _ in range(120):
            if postgres_is_ready(container):
                break
            time.sleep(0.25)
        else:
            raise AssertionError("PostgreSQL did not become ready")
        for _ in range(40):
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                    break
            except OSError:
                time.sleep(0.25)
        else:
            raise AssertionError("PostgreSQL port did not become reachable")

        run(["cargo", "build", "-p", "molds"], cwd=ROOT)
        work = temporary / "work"
        work.mkdir()
        # The docker-exec psql shim is a fallback for hosts without a
        # PostgreSQL client; a native psql is an order of magnitude faster
        # for the per-event cursor commits the packages make.
        psql_shim = [] if shutil.which("psql") else [str(ROOT / "conformance/bin")]
        path = os.pathsep.join([
            *psql_shim, str(ROOT / "target/debug"),
            str(ROOT / "conformance/packages/runner"), str(ROOT / "conformance/packages/mirror"),
            os.environ.get("PATH", ""),
        ])
        env = {
            key: value for key, value in os.environ.items() if not key.startswith("MOLDS_")
        }
        admin_url = (
            f"postgres://molds:molds@127.0.0.1:{port}/molds?sslmode=disable"
        )
        env.update({
            "PATH": path,
            "MOLDS_BIN": str(ROOT / "target/debug/molds"),
            "MOLDS_ADMIN_URL": admin_url,
            "MOLDS_ACTOR": "conformance",
            "MOLDS_TEST_POSTGRES_CONTAINER": container,
            "HOME": str(temporary / "home"),
            "XDG_CONFIG_HOME": str(temporary / "config"),
        })
        (temporary / "home").mkdir()
        initialized = molds(env, work, "init", "--json")
        env.update(runtime_environment(initialized["result"]["database_url"]))
        molds(env, work, "projects", "create", "conformance", "--json")
        (work / ".molds-project").write_text("conformance\n", encoding="utf-8")
        molds(env, work, "projects", "create", "other", "--json")
        assert_bootstrap_required(
            [env["MOLDS_BIN"], "runner", "install"],
            env,
            work,
            "ext_runner",
        )
        apply_bootstrap(container, ROOT / "conformance/packages/runner")

        # Runner's seeded routes leave an open project unrestricted: a move
        # they do not list still succeeds, and uninstall removes them.
        molds(env, work, "--project", "other", "runner", "install")
        molds(env, work, "--project", "other", "create", "Vanilla close", "--json")
        molds(
            env, work, "--project", "other", "state", "other-1", "closed",
            "--base-revision", "1", "--json",
        )
        assert sql(
            container,
            "select transition_mode='open' from api_v1.types "
            "where project='other' and is_default;",
        ) == "t"
        molds(env, work, "--project", "other", "runner", "uninstall")
        assert sql(
            container,
            "select not exists(select 1 from api_v1.transitions where project='other');",
        ) == "t"
        apply_bootstrap(container, ROOT / "conformance/packages/runner")

        # Exact pre-existing vocabulary is shared, not extension-owned.
        molds(env, work, "states", "add", "review", "--json")
        molds(env, work, "states", "allow", "open", "review", "--json")
        molds(env, work, "runner", "install")
        runner_status = molds(env, work, "runner", "status", "--json")
        assert_status(runner_status, "ok")
        assert all(item["present"] for item in runner_status["residue"])
        assert [item["kind"] for item in runner_status["residue"]].count("transition") == 2
        run(
            [env["MOLDS_BIN"], "--project", "other", "runner", "uninstall"],
            env=env,
            cwd=work,
            expected=1,
        )
        assert_status(molds(env, work, "runner", "status", "--json"), "ok")
        assert sql(
            container,
            "select not exists(select 1 from ext_runner.seeded "
            "where (kind,name) in (('state','review'),('transition','open->review')));",
        ) == "t"

        # Recover an ambiguous commit between the core write and seed receipt.
        sql(
            container,
            "delete from ext_runner.seeded where "
            "(kind,name) in (('state','failed'),('transition','open->failed'));",
        )
        molds(env, work, "runner", "upgrade")
        assert sql(
            container,
            "select count(*) from ext_runner.seeded where "
            "(kind,name) in (('state','failed'),('transition','open->failed'));",
        ) == "2"

        molds(env, work, "states", "deny", "open", "failed", "--json")
        assert_status(molds(env, work, "runner", "status", "--json"), "degraded")
        molds(env, work, "runner", "upgrade")
        assert_status(molds(env, work, "runner", "status", "--json"), "ok")
        molds(env, work, "create", "Successful build", "--json")
        molds(env, work, "create", "Failed build", "--json")
        molds(env, work, "create", "Large-output build", "--json")
        molds(env, work, "create", "Environment-isolated build", "--json")
        run(
            [
                env["MOLDS_BIN"], "runner", "run", "conformance-1",
                "--attempt", "success-1", "--", TRUE,
            ],
            env=env,
            cwd=work,
        )
        run(
            [
                env["MOLDS_BIN"], "runner", "run", "conformance-2",
                "--attempt", "failure-1", "--", FALSE,
            ],
            env=env,
            cwd=work,
            expected=1,
        )
        run([
            env["MOLDS_BIN"], "runner", "run", "conformance-3",
            "--attempt", "large-output-1", "--",
            sys.executable, "-c",
            "import sys; sys.stdout.write('x' * 1048576)",
        ], env=env, cwd=work)
        run([
            env["MOLDS_BIN"], "runner", "run", "conformance-4",
            "--attempt", "environment-1", "--",
            sys.executable, "-c",
            # The command is arbitrary code: of the runner's own MOLDS_*
            # environment (credentials included) it may see only the attempt id.
            "import os,sys; sys.exit(0 if {k: v for k, v in os.environ.items() "
            "if k.startswith('MOLDS_')} == {'MOLDS_ATTEMPT_ID': 'environment-1'} else 1)",
        ], env=env, cwd=work)
        assert molds(env, work, "show", "conformance-1", "--json")["result"]["document"]["state"] == "review"
        assert molds(env, work, "show", "conformance-2", "--json")["result"]["document"]["state"] == "failed"
        # Consumers route Runner outcomes by these exact event types.
        assert json.loads(sql(
            container,
            "select json_agg(json_build_object('event_type', event_type, 'payload', payload) "
            "order by seq) from api_v1.events where event_type like 'ext.%' "
            "and payload->>'mold' in ('conformance-1', 'conformance-2');",
        )) == [
            {"event_type": "ext.runner.review", "payload": {"mold": "conformance-1", "exit_code": 0}},
            {"event_type": "ext.runner.failed", "payload": {"mold": "conformance-2", "exit_code": 1}},
        ]
        assert molds(env, work, "show", "conformance-3", "--json")["result"]["document"]["state"] == "review"
        # Only the tail of a noisy stream may enter the mold.
        large_trace = json.loads(
            molds(env, work, "show", "conformance-3", "--section", "runner.trace", "--json")["result"]
        )
        assert large_trace["stdout"] == "x" * 32768
        assert molds(env, work, "show", "conformance-4", "--json")["result"]["document"]["state"] == "review"

        molds(env, work, "create", "Replay-safe attempt", "--json")
        attempt_log = temporary / "attempt.log"
        side_effect = [
            sys.executable,
            "-c",
            "import os,pathlib,sys; "
            "pathlib.Path(sys.argv[1]).open('a').write(os.environ['MOLDS_ATTEMPT_ID']+'\\n')",
            str(attempt_log),
        ]
        first_attempt = json.loads(run([
            env["MOLDS_BIN"], "runner", "run", "conformance-5",
            "--attempt", "durable-1", "--", *side_effect,
        ], env=env, cwd=work))
        replayed_attempt = json.loads(run([
            env["MOLDS_BIN"], "runner", "run", "conformance-5",
            "--attempt", "durable-1", "--", *side_effect,
        ], env=env, cwd=work))
        assert not first_attempt["reused"] and replayed_attempt["reused"]
        assert attempt_log.read_text().splitlines() == ["durable-1"]

        molds(env, work, "create", "Active attempt", "--json")
        active_program = [
            sys.executable, "-c", "import time; time.sleep(5)",
        ]
        active_command = [
            env["MOLDS_BIN"], "runner", "run", "conformance-6",
            "--ttl", "30", "--attempt", "active-1", "--",
            *active_program,
        ]
        sql(
            container,
            "insert into ext_runner.attempts("
            "mold,attempt_id,command,ttl_seconds,status,lease_try,owner_id,active_until"
            ") values ('conformance-6','active-1',"
            + sql_literal(json.dumps(active_program))
            + "::jsonb,30,'active',1,gen_random_uuid(),"
            "clock_timestamp()+interval '30 seconds');",
        )
        run(active_command, env=env, cwd=work, expected=1)

        molds(env, work, "create", "Abandoned attempt", "--json")
        retry_command = [
            sys.executable, "-c",
            "import os,sys; sys.exit(os.environ.get('MOLDS_ATTEMPT_ID')!='abandoned-1')",
        ]
        sql(
            container,
            "insert into ext_runner.attempts("
            "mold,attempt_id,command,ttl_seconds,status,lease_try,owner_id,active_until"
            ") values ('conformance-7','abandoned-1',"
            + sql_literal(json.dumps(retry_command))
            + "::jsonb,5,'active',1,gen_random_uuid(),clock_timestamp()-interval '1 second');",
        )
        run([
            env["MOLDS_BIN"], "runner", "run", "conformance-7",
            "--ttl", "5", "--attempt", "abandoned-1", "--", *retry_command,
        ], env=env, cwd=work)
        assert sql(
            container,
            "select lease_try=2 and status='completed' from ext_runner.attempts "
            "where mold='conformance-7' and attempt_id='abandoned-1';",
        ) == "t"

        molds(env, work, "states", "add", "mirrored", "--json")
        molds(env, work, "states", "allow", "open", "mirrored", "--json")
        assert_bootstrap_required(
            [env["MOLDS_BIN"], "mirror", "install"],
            env,
            work,
            "ext_mirror",
        )
        apply_bootstrap(container, ROOT / "conformance/packages/mirror")
        molds(env, work, "--project", "other", "mirror", "install")
        molds(env, work, "--project", "other", "create", "Mirror vanilla close", "--json")
        molds(
            env, work, "--project", "other", "state", "other-2", "closed",
            "--base-revision", "1", "--json",
        )
        molds(env, work, "--project", "other", "mirror", "uninstall")
        assert sql(
            container,
            "select not exists(select 1 from api_v1.transitions where project='other');",
        ) == "t"
        apply_bootstrap(container, ROOT / "conformance/packages/mirror")
        molds(env, work, "mirror", "install")
        mirror_status = molds(env, work, "mirror", "status", "--json")
        assert_status(mirror_status, "ok")
        assert all(item["present"] for item in mirror_status["residue"])
        assert [item["kind"] for item in mirror_status["residue"]].count("transition") == 1
        run(
            [env["MOLDS_BIN"], "--project", "other", "mirror", "uninstall"],
            env=env,
            cwd=work,
            expected=1,
        )
        assert_status(molds(env, work, "mirror", "status", "--json"), "ok")
        assert sql(
            container,
            "select not exists(select 1 from ext_mirror.seeded);",
        ) == "t"
        molds(env, work, "mirror", "upgrade")
        assert_status(molds(env, work, "mirror", "status", "--json"), "ok")
        run(
            [env["MOLDS_BIN"], "docs", "mirror", "--json"],
            env=env,
            cwd=work,
            expected=2,
        )

        # Status remains valid when the core schema gate itself is incompatible.
        digest = sql(container, "select schema_digest from molds_installation;")
        sql(container, "update molds_installation set schema_digest = 'sha256:' || repeat('0', 64);")
        incompatible = molds(env, work, "runner", "status", "--json")
        assert_status(incompatible, "degraded")
        assert incompatible["compatibility"]["compatible"] is False
        sql(container, f"update molds_installation set schema_digest = {sql_literal(digest)};")
        history = [
            {"op": "emit", "event_type": "ext.conformance.history", "payload": {"index": index}}
            for index in range(120)
        ]
        run(
            [env["MOLDS_BIN"], "batch", "--stdin", "--json"],
            env=env,
            cwd=work,
            stdin=json.dumps(history),
        )
        first = molds(env, work, "mirror", "sync")
        second = molds(env, work, "mirror", "sync")
        assert first["processed"] > 100
        assert second["processed"] == 0, "mirror did not reach a stable stream tail"
        mirrored_history = int(sql(
            container,
            "select count(*) from ext_mirror.events where source_type='ext.conformance.history';",
        ))
        assert mirrored_history == 120, "mirror silently lost events before the recent tail"

        applied_before = int(sql(
            container, "select count(*) from api_v1.events where event_type='ext.mirror.applied';"
        ))
        oldest = sql(container, "select cursor from ext_mirror.events order by applied_at limit 1;")
        sql(container, "update ext_mirror.cursor set cursor=" + sql_literal(oldest) + ";")
        replay = molds(env, work, "mirror", "sync")
        assert replay["processed"] > 0
        applied_after = int(sql(
            container, "select count(*) from api_v1.events where event_type='ext.mirror.applied';"
        ))
        assert applied_after == applied_before, "ambiguous-commit retry duplicated public events"

        sql(
            container,
            "update public.projects set stream_epoch="
            "replace(gen_random_uuid()::text,'-','') where name='conformance';",
        )
        rebuilt = molds(env, work, "mirror", "sync")
        assert rebuilt["processed"] > 100
        assert int(sql(
            container,
            "select count(*) from ext_mirror.events where source_type='ext.conformance.history';",
        )) == 120

        failed_watch_env = dict(env, MOLDS_BIN=FALSE)
        run([
            ROOT / "conformance/packages/mirror/molds-mirror", "watch",
        ], env=failed_watch_env, cwd=work, expected=1)

        molds(env, work, "states", "allow", "mirrored", "open", "--json")
        assert_status(molds(env, work, "mirror", "status", "--json"), "ok")
        mirror_uninstall = molds(env, work, "mirror", "uninstall")
        assert set(mirror_uninstall["retained_vocabulary"]) == {
            "open->mirrored", "mirrored",
        }
        runner_uninstall = molds(env, work, "runner", "uninstall")
        assert set(runner_uninstall["retained_vocabulary"]) == {
            "open->review", "review", "failed",
        }
        assert sql(
            container,
            "select exists(select 1 from api_v1.transitions "
            "where project='conformance' and from_state='open' and to_state='review') "
            "and exists(select 1 from api_v1.transitions "
            "where project='conformance' and from_state='open' and to_state='mirrored');",
        ) == "t"
        assert sql(container, "select to_regnamespace('ext_runner') is null and to_regnamespace('ext_mirror') is null;") == "t"
        print("runner/mirror conformance: PASS")
    finally:
        subprocess.run(["docker", "rm", "-f", container], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(temporary, ignore_errors=True)
    return 0


def sql_literal(value):
    return "'" + value.replace("'", "''") + "'"


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (AssertionError, OSError, ValueError) as error:
        print(f"runner/mirror conformance failed: {error}", file=sys.stderr)
        traceback.print_exc()
        raise SystemExit(1)
