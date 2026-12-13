#!/usr/bin/env python3
"""End-to-end conformance for the small executable test packages."""

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from extension_status import assert_status
from postgres_fixture import postgres_container_argv, postgres_is_ready
from runtime_credentials import runtime_environment


ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ("gate", "webhook", "relay")
PACKAGES_ROOT = ROOT / "conformance/packages"


def run(command, *, env=None, cwd=None, stdin=None, expected=0, timeout=90):
    result = subprocess.run(
        [str(item) for item in command],
        env=env,
        cwd=cwd,
        input=stdin,
        text=True,
        capture_output=True,
        timeout=timeout,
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
    return run(
        [
            "docker",
            "exec",
            "-i",
            container,
            "psql",
            "-U",
            "molds",
            "-d",
            "molds",
            "-X",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
        ],
        stdin=statement,
    )


def molds(env, cwd, *arguments, expected=0, stdin=None, timeout=90):
    output = run(
        [env["MOLDS_BIN"], *arguments],
        env=env,
        cwd=cwd,
        expected=expected,
        stdin=stdin,
        timeout=timeout,
    )
    if not output:
        return None
    try:
        return json.loads(output)
    except json.JSONDecodeError:
        return output


def apply_bootstrap(container, name):
    sql(container, (PACKAGES_ROOT / name / "bootstrap.sql").read_text())


def assert_install_refuses_mismatched_schema(container, env, work, name):
    """Install must fail on a database molds refuses, before writing anything."""
    digest = sql(container, "select schema_digest from molds_installation;")
    sql(container, "update molds_installation set schema_digest = 'sha256:' || repeat('0', 64);")
    molds(env, work, name, "install", expected=1)
    assert sql(container, f"select to_regclass('ext_{name}.installation') is null;") == "t"
    sql(container, f"update molds_installation set schema_digest = '{digest}';")


class WebhookHandler(BaseHTTPRequestHandler):
    deliveries = []

    def do_POST(self):
        if self.path == "/redirect":
            self.send_response(307)
            self.send_header("Location", "/events")
            self.end_headers()
            return
        length = int(self.headers.get("Content-Length", "0"))
        event = json.loads(self.rfile.read(length))
        self.deliveries.append(
            {"event": event, "idempotency_key": self.headers["Idempotency-Key"]}
        )
        self.send_response(204)
        self.end_headers()

    def log_message(self, *_):
        pass


def main():
    container = f"molds-examples-{os.getpid()}"
    temporary = Path(tempfile.mkdtemp(prefix="molds-examples-"))
    server = None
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
        work = temporary / "source"
        target = temporary / "target"
        work.mkdir()
        target.mkdir()
        # The docker-exec psql shim is a fallback for hosts without a
        # PostgreSQL client; a native psql is an order of magnitude faster
        # for the per-event cursor commits the packages make.
        psql_shim = [] if shutil.which("psql") else [str(ROOT / "conformance/bin")]
        path = os.pathsep.join(
            [
                *psql_shim,
                str(ROOT / "target/debug"),
                *(str(PACKAGES_ROOT / name) for name in PACKAGES),
                os.environ.get("PATH", ""),
            ]
        )
        env = {
            key: value for key, value in os.environ.items() if not key.startswith("MOLDS_")
        }
        admin_url = (
            f"postgres://molds:molds@127.0.0.1:{port}/molds?sslmode=disable"
        )
        env.update(
            {
                "PATH": path,
                "MOLDS_BIN": str(ROOT / "target/debug/molds"),
                "MOLDS_ADMIN_URL": admin_url,
                "MOLDS_ACTOR": "examples-conformance",
                "MOLDS_TEST_POSTGRES_CONTAINER": container,
                "HOME": str(temporary / "home"),
                "XDG_CONFIG_HOME": str(temporary / "config"),
            }
        )
        (temporary / "home").mkdir()
        initialized = molds(env, work, "init", "--json")
        env.update(runtime_environment(initialized["result"]["database_url"]))
        molds(env, work, "projects", "create", "source", "--json")
        (work / ".molds-project").write_text("source\n", encoding="utf-8")
        molds(env, target, "projects", "create", "target", "--json")

        molds(env, work, "profile", "install", ROOT / "conformance/packages/gate", "--json")
        molds(env, work, "projects", "create", "gateaudit", "--json")
        gate_violations = [
            {"op": "create", "title": f"Violation {index}", "state": "closed"}
            for index in range(101)
        ]
        molds(
            env,
            work,
            "batch",
            "--project",
            "gateaudit",
            "--stdin",
            "--json",
            stdin=json.dumps(gate_violations),
        )
        complete_audit = molds(
            env,
            work,
            "profile",
            "audit",
            "gate@0.1.0",
            "--project",
            "gateaudit",
            "--json",
        )
        assert not complete_audit["result"]["compliant"]
        assert len(complete_audit["result"]["violations"]) == 101
        molds(env, work, "profile", "activate", "gate@0.1.0", "--json")
        gated = molds(env, work, "create", "Gated mold", "--json")["result"]["id"]
        molds(env, work, "state", gated, "closed", "--base-revision", "1", "--json", expected=10)
        molds(
            env, work, "section", "set", gated, "Result", "--stdin",
            "--base-revision", "1", stdin="verified",
        )
        molds(env, work, "state", gated, "closed", "--base-revision", "2", "--json")
        batch_mold = molds(env, work, "create", "Atomic gate", "--json")["result"]["id"]
        batch = [
            {
                "op": "section_set",
                "id": batch_mold,
                "section": "Result",
                "content": "batched",
                "base_revision": 1,
            },
            {
                "op": "state",
                "id": batch_mold,
                "state": "closed",
                "base_revision": 1,
            },
        ]
        molds(env, work, "batch", "--stdin", "--json", stdin=json.dumps(batch))
        audit = molds(env, work, "profile", "audit", "gate@0.1.0", "--json")
        assert audit["result"]["compliant"]
        molds(env, work, "profile", "activate", "default", "--json")
        molds(env, work, "profile", "remove", "gate@0.1.0", "--json")

        apply_bootstrap(container, "webhook")
        bootstrap_only = molds(env, work, "webhook", "status", "--json")
        assert_status(bootstrap_only, "degraded")
        assert not next(
            item
            for item in bootstrap_only["residue"]
            if item["kind"] == "installation"
        )["present"]
        assert_install_refuses_mismatched_schema(container, env, work, "webhook")
        molds(env, work, "webhook", "install")
        assert_status(molds(env, work, "webhook", "status", "--json"), "ok")
        molds(env, work, "--project", "target", "webhook", "uninstall", expected=1)
        assert_status(molds(env, work, "webhook", "status", "--json"), "ok")
        WebhookHandler.deliveries = []
        server = ThreadingHTTPServer(("127.0.0.1", 0), WebhookHandler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        webhook_env = dict(
            env,
            MOLDS_WEBHOOK_URL=f"http://127.0.0.1:{server.server_port}/events",
        )
        redirect_env = dict(
            webhook_env,
            MOLDS_WEBHOOK_URL=f"http://127.0.0.1:{server.server_port}/redirect",
        )
        # Backlog syncs commit one cursor per event through `docker exec
        # psql`, which costs the better part of a second on a slow host; the
        # default 90s ceiling is not enough for a few hundred events.
        molds(redirect_env, work, "webhook", "sync", expected=1, timeout=600)
        assert not WebhookHandler.deliveries
        history = [
            {
                "op": "emit",
                "event_type": "ext.examples.history",
                "payload": {"index": index},
            }
            for index in range(105)
        ]
        molds(
            env,
            work,
            "batch",
            "--stdin",
            "--json",
            stdin=json.dumps(history),
        )
        initial_delivery = molds(webhook_env, work, "webhook", "sync", timeout=600)
        assert initial_delivery["delivered"] == len(WebhookHandler.deliveries) > 0
        assert initial_delivery["delivered"] > 100
        assert all(
            item["idempotency_key"] == item["event"]["cursor"]
            for item in WebhookHandler.deliveries
        )
        assert molds(webhook_env, work, "webhook", "sync")["delivered"] == 0
        before_reset = len(WebhookHandler.deliveries)
        sql(
            container,
            "update public.projects set stream_epoch="
            "replace(gen_random_uuid()::text,'-','') where name='source';",
        )
        molds(webhook_env, work, "webhook", "sync", expected=75)
        assert_status(molds(webhook_env, work, "webhook", "status", "--json"), "degraded")
        molds(webhook_env, work, "webhook", "accept-reset")
        molds(env, work, "create", "After reset", "--json")
        assert molds(webhook_env, work, "webhook", "sync")["delivered"] == 1
        assert len(WebhookHandler.deliveries) == before_reset + 1

        apply_bootstrap(container, "relay")
        assert_install_refuses_mismatched_schema(container, env, work, "relay")
        molds(env, work, "relay", "install")
        assert_status(molds(env, work, "relay", "status", "--json"), "ok")
        molds(env, work, "--project", "target", "relay", "uninstall", expected=1)
        assert_status(molds(env, work, "relay", "status", "--json"), "ok")
        relay_env = dict(
            env,
            MOLDS_RELAY_URL=env["MOLDS_DATABASE_URL"],
            MOLDS_RELAY_EXT_URL=env["MOLDS_EXT_URL"],
            MOLDS_RELAY_RO_URL=env["MOLDS_RO_URL"],
            MOLDS_RELAY_INSTALLATION_ID=env["MOLDS_INSTALLATION_ID"],
            MOLDS_RELAY_PROJECT="target",
        )
        molds(env, work, "states", "add", "relay-ready", "--json")
        source_mold = molds(
            env,
            work,
            "create",
            "Shared mold",
            "--state",
            "relay-ready",
            "--json",
        )["result"]["id"]
        first_relay = molds(relay_env, work, "relay", "sync", "--state", "relay-ready", timeout=600)
        assert first_relay["relayed"] == 1
        destination_mold = sql(
            container,
            "select id from api_v1.molds where project='target' order by seq;",
        )
        assert destination_mold
        destination_count = lambda: int(
            sql(container, "select count(*) from api_v1.molds where project='target';")
        )
        assert destination_count() == 1

        molds(
            env, work, "section", "set", source_mold, "Finding", "--stdin",
            "--base-revision", "1", stdin="shared",
        )
        assert molds(
            relay_env, work, "relay", "sync", "--state", "relay-ready", timeout=600
        )["relayed"] == 1
        assert molds(
            relay_env, work, "relay", "sync", "--state", "relay-ready", timeout=600
        )["relayed"] == 0
        source_revision = molds(env, work, "show", source_mold, "--json")["result"][
            "document"
        ]["revision"]
        origin_revision = int(
            sql(
                container,
                "select fields->'ext.relay.origin'->>'revision' from api_v1.molds "
                f"where project='target' and id='{destination_mold}';",
            )
        )
        assert origin_revision == source_revision

        sql(
            container,
            "delete from ext_relay.mappings; "
            "update ext_relay.cursor set cursor="
            "(select stream_epoch || ':source:0' from public.projects where name='source');",
        )
        molds(relay_env, work, "relay", "sync", "--state", "relay-ready", timeout=600)
        assert destination_count() == 1
        previous_epoch = sql(
            container,
            "select fields->'ext.relay.origin'->>'epoch' from api_v1.molds "
            f"where project='target' and id='{destination_mold}';",
        )
        sql(
            container,
            "update public.projects set stream_epoch="
            "replace(gen_random_uuid()::text,'-','') where name='source';",
        )
        molds(relay_env, work, "relay", "sync", "--state", "relay-ready", timeout=600)
        assert destination_count() == 1
        current_epoch = sql(
            container,
            "select fields->'ext.relay.origin'->>'epoch' from api_v1.molds "
            f"where project='target' and id='{destination_mold}';",
        )
        assert current_epoch != previous_epoch

        loop_mold = molds(
            env,
            work,
            "create",
            "Already relayed",
            "--state",
            "relay-ready",
            "--json",
        )["result"]["id"]
        molds(
            env,
            work,
            "set",
            loop_mold,
            'ext.relay.origin={"upstream":"elsewhere"}',
            "--base-revision",
            "1",
            "--json",
        )
        molds(relay_env, work, "relay", "sync", "--state", "relay-ready", timeout=600)
        assert destination_count() == 1

        relay_uninstall = molds(relay_env, work, "relay", "uninstall")
        assert relay_uninstall["retained_destination_molds"] == 1
        molds(webhook_env, work, "webhook", "uninstall")
        assert (
            sql(
                container,
                "select to_regnamespace('ext_relay') is null "
                "and to_regnamespace('ext_webhook') is null;",
            )
            == "t"
        )
        print("package fixtures conformance: PASS")
    finally:
        if server:
            server.shutdown()
            server.server_close()
        subprocess.run(
            ["docker", "rm", "-f", container],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        shutil.rmtree(temporary, ignore_errors=True)
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (AssertionError, OSError, RuntimeError, ValueError) as error:
        print(f"package fixtures conformance failed: {error}", file=sys.stderr)
        traceback.print_exc()
        raise SystemExit(1)
