#!/usr/bin/env python3
"""Run the complete local molds conformance matrix."""

import os
import shutil
import subprocess
import sys
import tempfile
import time
import traceback
from pathlib import Path

from postgres_fixture import postgres_container_argv, postgres_is_ready

ROOT = Path(__file__).resolve().parents[1]


def command(arguments, *, env=None, cwd=ROOT):
    result = subprocess.run([str(item) for item in arguments], env=env, cwd=cwd)
    if result.returncode:
        raise RuntimeError(f"{arguments} exited {result.returncode}")


def main():
    if sys.argv[1:]:
        raise RuntimeError("usage: run.py")

    container = f"molds-conformance-core-{os.getpid()}"
    temporary = Path(tempfile.mkdtemp(prefix="molds-conformance-core-"))
    try:
        command(postgres_container_argv(container))
        # Docker chose the host port while binding it, so no other process can
        # take it between the choice and the bind.
        port = int(subprocess.run(
            ["docker", "port", container, "5432/tcp"],
            capture_output=True, text=True, check=True,
        ).stdout.rsplit(":", 1)[1])
        for _ in range(120):
            if postgres_is_ready(container):
                break
            time.sleep(0.25)
        else:
            raise RuntimeError("core test PostgreSQL did not become ready")
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith("MOLDS_")
        }
        env["MOLDS_TEST_DATABASE_URL"] = (
            f"postgres://molds:molds@127.0.0.1:{port}/molds?sslmode=disable"
        )
        env["CARGO_HOME"] = os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))
        env["RUSTUP_HOME"] = os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup"))
        env["XDG_CONFIG_HOME"] = str(temporary / "config")
        env["HOME"] = str(temporary / "home")
        (temporary / "home").mkdir()
        command([
            "cargo", "test", "--workspace", "--all-targets", "--all-features",
            "--", "--test-threads=1",
        ], env=env)
    finally:
        subprocess.run(["docker", "rm", "-f", container], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(temporary, ignore_errors=True)

    command(["cargo", "fmt", "--all", "--", "--check"])
    command(["cargo", "clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"])
    command([sys.executable, ROOT / "conformance/tls.py"])
    command([sys.executable, ROOT / "conformance/runner_mirror.py"])
    command([sys.executable, ROOT / "conformance/package_fixtures.py"])
    command([sys.executable, ROOT / "conformance/database_runbooks.py"])
    command([sys.executable, ROOT / "conformance/local_postgres.py"])
    print("molds local conformance: PASS")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError) as error:
        print(f"molds local conformance failed: {error}", file=sys.stderr)
        traceback.print_exc()
        raise SystemExit(1)
