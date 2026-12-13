#!/usr/bin/env python3
"""PostgreSQL TLS verification and explicit plaintext fallback."""

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import traceback
import uuid
from pathlib import Path
from urllib.parse import urlsplit

from postgres_fixture import postgres_container_argv, postgres_is_ready
from runtime_credentials import runtime_environment
from session import SessionClient, measure_session

ROOT = Path(__file__).resolve().parents[1]


def run(arguments, *, env=None, expected=0):
    result = subprocess.run(
        [str(item) for item in arguments],
        cwd=ROOT,
        env=env,
        text=True,
        capture_output=True,
    )
    if result.returncode != expected:
        raise AssertionError(
            f"{arguments} exited {result.returncode}, expected {expected}\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    return result.stdout.strip()


def run_failure(arguments, *, env):
    result = subprocess.run(
        [str(item) for item in arguments],
        cwd=ROOT,
        env=env,
        text=True,
        capture_output=True,
    )
    if result.returncode == 0:
        raise AssertionError(f"{arguments} unexpectedly succeeded\nstdout:\n{result.stdout}")
    # The database, role, and container are all named molds_tls, so a bare
    # "tls" would also match an unrelated PostgreSQL rejection that names them.
    if "tls handshake" not in result.stderr.lower():
        raise AssertionError(
            f"{arguments} failed outside TLS verification\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def wait_ready(container):
    for _ in range(120):
        if postgres_is_ready(container, user="molds_tls"):
            return
        time.sleep(0.25)
    raise RuntimeError("TLS test PostgreSQL did not become ready")


def openssl(arguments):
    run(["openssl", *arguments])


def generate_certificates(temporary):
    ca_key = temporary / "ca.key"
    ca_cert = temporary / "ca.crt"
    server_key = temporary / "server.key"
    server_request = temporary / "server.csr"
    server_cert = temporary / "server.crt"
    wrong_ca_key = temporary / "wrong-ca.key"
    wrong_ca_cert = temporary / "wrong-ca.crt"

    openssl([
        "req", "-x509", "-newkey", "rsa:2048", "-nodes",
        "-keyout", ca_key, "-out", ca_cert, "-days", "1",
        "-subj", "/CN=molds TLS conformance CA",
    ])
    openssl([
        "req", "-new", "-newkey", "rsa:2048", "-nodes",
        "-keyout", server_key, "-out", server_request,
        "-subj", "/CN=127.0.0.1",
        "-addext", "subjectAltName=IP:127.0.0.1",
    ])
    openssl([
        "x509", "-req", "-in", server_request,
        "-CA", ca_cert, "-CAkey", ca_key, "-CAcreateserial",
        "-out", server_cert, "-days", "1", "-copy_extensions", "copy",
    ])
    openssl([
        "req", "-x509", "-newkey", "rsa:2048", "-nodes",
        "-keyout", wrong_ca_key, "-out", wrong_ca_cert, "-days", "1",
        "-subj", "/CN=molds untrusted conformance CA",
    ])
    return ca_cert, server_cert, server_key, wrong_ca_cert


def configure_tls(container, server_cert, server_key):
    certificate_path = "/var/lib/postgresql/molds-server.crt"
    key_path = "/var/lib/postgresql/molds-server.key"
    run(["docker", "cp", server_cert, f"{container}:{certificate_path}"])
    run(["docker", "cp", server_key, f"{container}:{key_path}"])
    run(["docker", "exec", container, "chown", "postgres:postgres", certificate_path, key_path])
    run(["docker", "exec", container, "chmod", "0600", key_path])
    for setting in [
        "ssl = 'on'",
        f"ssl_cert_file = '{certificate_path}'",
        f"ssl_key_file = '{key_path}'",
    ]:
        run([
            "docker", "exec", container, "psql",
            "-U", "molds_tls", "-d", "molds_tls",
            "-v", "ON_ERROR_STOP=1", "-c", f"alter system set {setting};",
        ])
    run(["docker", "restart", container])
    wait_ready(container)
    assert server_ssl_setting(container) == "on"


def server_ssl_setting(container):
    return run([
        "docker", "exec", container, "psql",
        "-U", "molds_tls", "-d", "molds_tls",
        "-Atqc", "show ssl",
    ])


def query_schema(binary, url, home, cert_file):
    env = clean_env()
    cert_dir = home / "empty-certs"
    cert_dir.mkdir(parents=True, exist_ok=True)
    env.update({
        "MOLDS_ACTOR": "conformance-tls",
        "MOLDS_DATABASE_URL": url,
        "SSL_CERT_FILE": str(cert_file),
        "SSL_CERT_DIR": str(cert_dir),
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / "xdg"),
    })
    output = run([
        binary, "--json", "sql",
        "select 1 as ready from api_v1.schema",
    ], env=env)
    assert json.loads(output)["result"]["rows"] == [{"ready": 1}]
    # App writes adopt the authenticated discovery connection.
    run([binary, "projects", "create", "tlsreuse", "--json"], env=env)

    with SessionClient(binary, env, ROOT) as session:
        for _ in range(2):
            response = session.request(["sql", "select 1 as ready from api_v1.schema"])
            assert response["exit_code"] == 0, response
            assert response["envelope"]["result"]["rows"] == [{"ready": 1}]

    request = home / "read.json"
    request.write_text(json.dumps({"queries": [
        {"name": "schema", "sql": "select 1 as ready from api_v1.schema"},
    ]}))
    output = run([binary, "read", "--file", request, "--json"], env=env)
    assert json.loads(output)["result"]["results"] == [
        {"name": "schema", "rows": [{"ready": 1}], "truncation": None},
    ]


def clean_env():
    return {
        key: value
        for key, value in os.environ.items()
        if not key.startswith("MOLDS_") and key not in {"SSL_CERT_FILE", "SSL_CERT_DIR"}
    }


def main():
    suffix = f"{os.getpid()}-{uuid.uuid4().hex[:8]}"
    container = f"molds-tls-{suffix}"
    temporary = Path(tempfile.mkdtemp(prefix="molds-tls-"))
    port = free_port()
    binary = ROOT / "target/debug/molds"
    tls_url = (
        f"postgres://molds_tls:molds_tls@127.0.0.1:{port}/molds_tls"
        "?sslmode=require"
    )
    try:
        run(["cargo", "build", "-p", "molds"])
        ca_cert, server_cert, server_key, wrong_ca_cert = generate_certificates(temporary)
        run(postgres_container_argv(container, user="molds_tls", host_port=port))
        wait_ready(container)
        configure_tls(container, server_cert, server_key)

        init_env = clean_env()
        init_env.update({
            "MOLDS_ADMIN_URL": tls_url,
            "SSL_CERT_FILE": str(ca_cert),
            "HOME": str(temporary / "init-home"),
            "XDG_CONFIG_HOME": str(temporary / "init-config"),
        })
        initialized = json.loads(run([binary, "init", "--json"], env=init_env))
        runtime = runtime_environment(initialized["result"]["database_url"])
        app_url = runtime["MOLDS_DATABASE_URL"]
        query_schema(binary, app_url, temporary / "init-home", ca_cert)
        session_env = dict(init_env, MOLDS_DATABASE_URL=app_url)
        session_env.pop("MOLDS_ADMIN_URL")
        measure_session(binary, session_env, ROOT)

        untrusted_env = clean_env()
        untrusted_env.update({
            "MOLDS_DATABASE_URL": app_url,
            "SSL_CERT_FILE": str(wrong_ca_cert),
            "HOME": str(temporary / "init-home"),
            "XDG_CONFIG_HOME": str(temporary / "untrusted-config"),
        })
        run_failure([
            binary, "--json", "sql", "select 1 as ready from api_v1.schema",
        ], env=untrusted_env)
        with SessionClient(binary, untrusted_env, ROOT) as session:
            response = session.request(["sql", "select 1"])
            assert response["exit_code"] != 0
            assert "tls handshake" in response["envelope"]["message"].lower()

        mismatch_env = clean_env()
        parsed_app = urlsplit(app_url)
        mismatch_url = (
            f"{parsed_app.scheme}://{parsed_app.username}:{parsed_app.password}"
            f"@wrong.invalid:{port}{parsed_app.path}"
            f"?sslmode=require&hostaddr=127.0.0.1"
        )
        mismatch_env.update({
            "MOLDS_DATABASE_URL": mismatch_url,
            "SSL_CERT_FILE": str(ca_cert),
            "HOME": str(temporary / "init-home"),
            "XDG_CONFIG_HOME": str(temporary / "mismatch-config"),
        })
        run_failure([
            binary, "--json", "sql", "select 1 as ready from api_v1.schema",
        ], env=mismatch_env)

        run([
            "docker", "exec", container, "psql",
            "-U", "molds_tls", "-d", "molds_tls",
            "-v", "ON_ERROR_STOP=1", "-c", "alter system set ssl = 'off';",
        ])
        run(["docker", "restart", container])
        wait_ready(container)
        assert server_ssl_setting(container) == "off"

        plaintext_url = app_url.replace("sslmode=require", "sslmode=disable")
        query_schema(
            binary, plaintext_url, temporary / "init-home", ca_cert
        )
        query_schema(
            binary, plaintext_url, temporary / "init-home", Path("/dev/null")
        )
        base_url = app_url.split("?", 1)[0]
        for name, url in [("default", base_url), ("prefer", f"{base_url}?sslmode=prefer")]:
            plaintext_env = clean_env()
            plaintext_env.update({
                "MOLDS_DATABASE_URL": url,
                "SSL_CERT_FILE": str(ca_cert),
                "HOME": str(temporary / "init-home"),
                "XDG_CONFIG_HOME": str(temporary / f"{name}-config"),
            })
            run_failure([
                binary, "--json", "sql",
                "select 1 as ready from api_v1.schema",
            ], env=plaintext_env)
    finally:
        subprocess.run(
            ["docker", "rm", "-f", container],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        shutil.rmtree(temporary, ignore_errors=True)

    print(
        "molds TLS conformance: PASS "
        "(trusted, untrusted, hostname mismatch, explicit disable, default refusal)"
    )
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (AssertionError, OSError, RuntimeError) as error:
        print(f"molds TLS conformance failed: {error}", file=sys.stderr)
        traceback.print_exc()
        raise SystemExit(1)
