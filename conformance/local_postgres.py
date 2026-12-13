#!/usr/bin/env python3
"""Local mode on this platform: init with no URLs, restart, reconcile, reset."""

import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import tarfile
import time
import traceback
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# The published logical backup and local restore runbooks run with the caller's
# PostgreSQL 16 client tools; the local build bundles none, and a newer
# pg_dump writes settings a 16 server rejects.
CLIENT_TOOLS = ("pg_dump", "pg_restore", "psql", "jq")


def run(arguments, *, env=None, cwd=ROOT, expected=0):
    result = subprocess.run(
        [str(item) for item in arguments],
        cwd=cwd,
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


def shell_block(topic, heading):
    section = topic.split(heading, 1)[1]
    return section.split("```sh", 1)[1].split("```", 1)[0].strip()


def cold_copy_checks(binary, env, work, cluster):
    """Exercise real fast shutdown, cold-copy recovery, and start exclusion."""
    def molds(*arguments, expected=0):
        return run([binary, *arguments, "--json"], env=env, cwd=work, expected=expected)

    pid_file = cluster / "data/postmaster.pid"
    pid = pid_file.read_text()
    empty_path = work / "empty-path"
    empty_path.mkdir()
    missing_ps = subprocess.run(
        [binary, "local", "stop", "--json"],
        env={**env, "PATH": str(empty_path)}, cwd=work, text=True, capture_output=True,
    )
    assert missing_ps.returncode == 1, missing_ps
    error = json.loads(missing_ps.stderr)
    assert error["error"] == "environment", error
    assert "ps -ww -o command= -p" in error["message"], error
    assert pid_file.read_text() == pid

    archive = work / "molds-local.tar"
    backed_up = json.loads(molds("local", "backup", archive))
    assert backed_up["result"]["server_running"] is True, backed_up
    assert pid_file.exists()
    assert archive.stat().st_mode & 0o777 == 0o600
    with tarfile.open(archive) as backup:
        assert "data/PG_VERSION" in backup.getnames()
        assert "data/postmaster.pid" not in backup.getnames()
        assert backup.extractfile("admin-url").read() == (cluster / "admin-url").read_bytes()
    restarted_pid = pid_file.read_text()
    assert restarted_pid != pid
    before = archive.read_bytes()
    molds("local", "backup", archive, expected=2)
    assert archive.read_bytes() == before
    assert pid_file.read_text() == restarted_pid

    molds("local", "stop")
    molds("local", "stop")
    assert not pid_file.exists()
    # After a release pins a newer minor version, the server still runs from
    # the old version directory and only that one holds pg_ctl.
    pinned = next(cluster.glob("*/bin/pg_ctl")).parents[1]
    older = pinned.with_name("16.0.0")
    pinned.rename(older)
    try:
        run([older / "bin/pg_ctl", "--pgdata", cluster / "data", "--log",
             cluster / "postgres.log", "--wait", "start"])
        molds("local", "stop")
        assert not pid_file.exists()
    finally:
        older.rename(pinned)
    stopped =json.loads(molds("local", "backup", work / "stopped.tar"))
    assert stopped["result"]["server_running"] is False, stopped
    assert not pid_file.exists()
    molds("show", "work-1")

    # A copy error must restore the running state and leave no partial archive.
    unreadable = cluster / "data/unreadable-backup-probe"
    unreadable.write_text("copy must fail here")
    unreadable.chmod(0)
    try:
        molds("local", "backup", work / "failed.tar", expected=1)
        assert pid_file.exists()
        assert not (work / "failed.tar").exists()
        molds("show", "work-1")
    finally:
        unreadable.chmod(0o600)
        unreadable.unlink()

    # Pause pg_ctl after shutdown, while backup owns the start lock. An
    # ordinary command must wait with the server down and archive unpublished.
    # A destination created during the copy must survive publication unchanged.
    pg_ctl = next(cluster.glob("*/bin/pg_ctl"))
    real_pg_ctl = pg_ctl.with_name("pg_ctl-real")
    entered = work / "backup-stopped"
    release = work / "release-backup"
    pg_ctl.rename(real_pg_ctl)
    pg_ctl.write_text(
        '#!/bin/sh\n"$(dirname "$0")/pg_ctl-real" "$@" || exit $?\n'
        'for argument do\n'
        '  if test "$argument" = stop; then\n'
        '    touch "$BACKUP_ENTERED"\n'
        '    while test ! -e "$BACKUP_RELEASE"; do sleep 0.05; done\n'
        '  fi\n'
        'done\n'
    )
    pg_ctl.chmod(0o700)
    paused_env = {**env, "BACKUP_ENTERED": str(entered), "BACKUP_RELEASE": str(release)}
    backup = subprocess.Popen(
        [binary, "local", "backup", work / "locked.tar", "--json"],
        env=paused_env, cwd=work, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    reader = None
    try:
        deadline = time.monotonic() + 30
        while not entered.exists():
            assert backup.poll() is None, backup.communicate()
            assert time.monotonic() < deadline, "backup did not stop PostgreSQL"
            time.sleep(0.05)
        reader = subprocess.Popen(
            [binary, "show", "work-1", "--json"],
            env=env, cwd=work, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        time.sleep(0.3)
        assert reader.poll() is None
        assert not pid_file.exists()
        assert not (work / "locked.tar").exists()
        (work / "locked.tar").write_text("concurrent destination")
        release.touch()
        stdout, stderr = backup.communicate(timeout=30)
        assert backup.returncode == 1, (stdout, stderr)
        assert not stdout
        assert json.loads(stderr)["error"] == "environment"
        assert (work / "locked.tar").read_text() == "concurrent destination"
        stdout, stderr = reader.communicate(timeout=30)
        assert reader.returncode == 0, (stdout, stderr)
    finally:
        release.touch()
        if backup.poll() is None:
            backup.communicate(timeout=30)
        if reader is not None and reader.poll() is None:
            reader.communicate(timeout=30)
        pg_ctl.unlink()
        real_pg_ctl.rename(pg_ctl)

    # Execute the published cold-copy restore without any PostgreSQL client.
    molds("create", "after cold backup")
    topic = (ROOT / "crates/molds-cli/src/docs/restore.md").read_text()
    runbook_env = {**env, "PATH": f"{binary.parent}:{env['PATH']}"}
    run(
        ["sh", "-c", shell_block(topic, "## Restore a local cold copy")],
        env=runbook_env, cwd=work,
    )
    listed = json.loads(molds("list"))
    assert "after cold backup" not in [mold["title"] for mold in listed["result"]["molds"]]
    molds("show", "work-1")


def wait_for_slow_statement_threshold(cluster, expected):
    """Wait until new sessions see `expected`; pg_reload_conf only signals the server."""
    admin_url = (cluster / "admin-url").read_text().strip()
    deadline = time.monotonic() + 10
    while (value := run(["psql", admin_url, "-XAtc", "show log_min_duration_statement"])) \
            != expected:
        assert time.monotonic() < deadline, value
        time.sleep(0.1)


def upgrade_chain():
    """Each upgrade schema.rs registers, as {source digest: (target digest, SQL file)}."""
    registry = (ROOT / "crates/molds-store/src/schema.rs").read_text()
    return {
        source: (target, ROOT / "crates/molds-store/src" / path)
        for source, target, path in re.findall(
            r'from: "(sha256:[0-9a-f]{64})",\s*to: "(sha256:[0-9a-f]{64})",'
            r'\s*sql: include_str!\(\s*"([^"]+)"',
            registry,
        )
    }


def upgrade_backup_checks(binary, env, work, cluster):
    """Local init backs up before a schema upgrade, and only then."""
    def molds(*arguments, expected=0):
        return run([binary, *arguments, "--json"], env=env, cwd=work, expected=expected)

    admin_url = (cluster / "admin-url").read_text().strip()
    maintenance_url = admin_url.replace("/molds?", "/postgres?")

    def admin_sql(statement):
        return run(["psql", admin_url, "-v", "ON_ERROR_STOP=1", "-Atc", statement])

    current = admin_sql("select schema_digest from public.molds_installation")
    installation_id = admin_sql("select installation_id from public.molds_installation")
    # Start from the oldest digest schema.rs registers, so init runs the whole
    # chain it would run on a kept database.
    chain = upgrade_chain()
    if not chain:
        again = json.loads(molds("init"))
        assert again["result"]["backup"] is None, again
        print("local upgrade backup check: SKIP (no registered upgrades)", flush=True)
        return
    targets = {target for target, _ in chain.values()}
    [source] = [digest for digest in chain if digest not in targets]
    digest = source
    while digest in chain:
        digest = chain[digest][0]
    assert digest == current, f"the registered upgrade chain ends at {digest}, not {current}"
    # Build that schema from the Git source its upgrade file names, in a new
    # `molds` database with this installation's identity, as that schema's
    # init would have; the current database waits aside.
    commit, schema_path = chain[source][1].read_text().splitlines()[0] \
        .removeprefix("-- Source: ").split(":", 1)
    old_schema = subprocess.run(
        ["git", "show", f"{commit}:{schema_path}"], cwd=ROOT, capture_output=True, check=True,
    ).stdout
    assert "sha256:" + hashlib.sha256(old_schema).hexdigest() == source, chain[source][1]
    install = work / "older-schema.sql"
    install.write_bytes(
        b"set local search_path = pg_catalog, public;\n" + old_schema
        + f"\ninsert into public.molds_installation (installation_id, schema_digest) "
          f"values ('{installation_id}', '{source}');\n".encode()
    )
    run(["psql", maintenance_url, "-X", "-v", "ON_ERROR_STOP=1",
         "-c", "alter database molds rename to molds_current", "-c", "create database molds"])
    run(["psql", admin_url, "-X", "-q", "-1", "-v", "ON_ERROR_STOP=1", "-f", install])
    backups = cluster.parent / "backups"

    # A failed backup leaves the old schema in place and publishes no archive.
    unreadable = cluster / "data/unreadable-upgrade-probe"
    unreadable.write_text("copy must fail here")
    unreadable.chmod(0)
    try:
        failure = subprocess.run(
            [binary, "init", "--json"], env=env, cwd=work, text=True, capture_output=True,
        )
    finally:
        unreadable.chmod(0o600)
        unreadable.unlink()
    assert failure.returncode == 1 and not failure.stdout, failure
    assert "nothing was upgraded" in json.loads(failure.stderr)["message"], failure.stderr
    assert admin_sql("select schema_digest from public.molds_installation") == source
    assert list(backups.glob("*.tar")) == [], list(backups.iterdir())

    upgraded = json.loads(molds("init"))
    archive = Path(upgraded["result"]["backup"])
    assert archive.parent == backups, archive
    assert archive.name.endswith(f"-{source.removeprefix('sha256:')}.tar"), archive
    assert backups.stat().st_mode & 0o777 == 0o700
    assert archive.stat().st_mode & 0o777 == 0o600
    with tarfile.open(archive) as backup:
        assert "data/PG_VERSION" in backup.getnames()
    # The receipt is what lets `local backups prune` delete the archive.
    receipt = archive.with_suffix(".receipt.json")
    assert receipt.stat().st_mode & 0o777 == 0o600
    assert json.loads(receipt.read_text())["sha256"] == \
        "sha256:" + hashlib.sha256(archive.read_bytes()).hexdigest(), receipt
    [listed] = json.loads(molds("local", "backups", "list"))["result"]["backups"]
    assert listed["path"] == str(archive) and listed["source_digest"] == source, listed
    assert admin_sql("select schema_digest from public.molds_installation") == current
    molds("projects", "create", "work")
    molds("create", "after upgrade")
    status = json.loads(molds("status"))
    assert status["result"]["issues"] == [], status

    again = json.loads(molds("init"))
    assert again["result"]["backup"] is None, again
    assert sorted(backups.iterdir()) == sorted([archive, receipt])

    run(["psql", maintenance_url, "-X", "-v", "ON_ERROR_STOP=1",
         "-c", "drop database molds with (force)",
         "-c", "alter database molds_current rename to molds"])
    molds("show", "work-1")
    pruned = json.loads(molds("local", "backups", "prune", "--keep", "0"))["result"]
    assert [backup["path"] for backup in pruned["pruned"]] == [str(archive)], pruned
    assert list(backups.iterdir()) == []


def main():
    if sys.argv[1:]:
        raise RuntimeError("usage: local_postgres.py")
    missing = [tool for tool in CLIENT_TOOLS if not shutil.which(tool)]
    if missing:
        raise RuntimeError(f"install PostgreSQL 16 client tools and jq; missing {missing}")
    for tool in CLIENT_TOOLS[:3]:
        version = run([tool, "--version"])
        if " 16." not in version:
            raise RuntimeError(f"{tool} must be PostgreSQL 16, not {version!r}")
    run(["cargo", "build", "-p", "molds"])
    binary = ROOT / "target/debug/molds"
    temporary = Path(tempfile.mkdtemp(prefix="molds-local-postgres-"))
    home = temporary / "home"
    work = temporary / "work"
    home.mkdir()
    work.mkdir()
    # No database URL from the caller, so init takes the local path.
    env = {"HOME": str(home), "PATH": os.environ["PATH"], "MOLDS_ACTOR": "local-conformance"}
    # The caller's PostgreSQL download cache, when set, lets repeated runs skip
    # the download; without it the fresh HOME's platform cache starts empty.
    if os.environ.get("MOLDS_POSTGRES_CACHE_DIR"):
        env["MOLDS_POSTGRES_CACHE_DIR"] = os.environ["MOLDS_POSTGRES_CACHE_DIR"]
    cluster = home / ".molds/postgres"
    credential = home / ".molds/database-url"

    def molds(*arguments, environment=env, expected=0):
        return run([binary, *arguments], env=environment, cwd=work, expected=expected)

    try:
        # Local init must refuse a host without a working `ps` before
        # downloading PostgreSQL or creating ~/.molds/postgres.
        empty_path = work / "empty-init-path"
        empty_path.mkdir()
        missing_ps_init = subprocess.run(
            [binary, "init", "--json"],
            env={**env, "PATH": str(empty_path)}, cwd=work, text=True, capture_output=True,
        )
        assert missing_ps_init.returncode == 1, missing_ps_init
        assert not missing_ps_init.stdout, missing_ps_init
        missing_ps_error = json.loads(missing_ps_init.stderr)
        assert missing_ps_error["error"] == "environment", missing_ps_error
        assert "procps" in missing_ps_error["message"], missing_ps_error
        assert "MOLDS_ADMIN_URL" in missing_ps_error["message"], missing_ps_error
        assert not cluster.exists(), "init must not create local postgres dir without ps"

        initialized = json.loads(molds("init", "--json"))
        # The generated URL is saved, owner-only, instead of printed.
        assert initialized["result"]["database_url"] is None, initialized
        assert initialized["result"]["backup"] is None, initialized
        assert credential.stat().st_mode & 0o777 == 0o600
        pinned_version = re.search(
            r'const VERSION: &str = "([^"]+)";',
            (ROOT / "crates/molds-cli/src/local_postgres.rs").read_text(),
        ).group(1)
        assert (cluster / pinned_version / "bin/postgres").is_file(), list(cluster.iterdir())
        server_version = run([
            "psql", (cluster / "admin-url").read_text().strip(), "-XAtc", "show server_version",
        ])
        expected_minor = pinned_version.removesuffix(".0")
        assert server_version == expected_minor or server_version.startswith(f"{expected_minor} "), (
            server_version, expected_minor
        )
        print(f"Local PostgreSQL version: {server_version} (pinned {pinned_version}): PASS", flush=True)
        molds("projects", "create", "work", "--json")
        (work / ".molds-project").write_text("work\n")
        molds("create", "first mold")
        wait_for_slow_statement_threshold(cluster, "1s")

        credentials = molds("docs", "credentials")
        read = run(
            ["sh", "-c", shell_block(credentials, "## Read with psql")],
            env={**env, "PATH": f"{binary.parent}:{env['PATH']}"}, cwd=work,
        )
        assert re.search(r"^ work-1\s+\| open\s+\|\s+1$", read, re.MULTILINE), read
        print("README direct psql read with the saved app URL: PASS", flush=True)

        # A stopped server, as after a reboot, starts on the next command.
        pg_ctl = next(cluster.glob("*/bin/pg_ctl"))
        run([pg_ctl, "--pgdata", cluster / "data", "--wait", "stop"])
        shown = json.loads(molds("show", "work-1", "--json"))
        assert shown["result"]["document"]["title"] == "first mold", shown

        # Rerunning init reconciles with the saved URL and keeps it. On a
        # cluster created without the slow statement log, it turns the log on
        # with a reload, not a restart.
        run([
            "psql", (cluster / "admin-url").read_text().strip(), "-X", "-v", "ON_ERROR_STOP=1",
            "-c", "alter system reset log_min_duration_statement",
            "-c", "select pg_reload_conf()",
        ])
        wait_for_slow_statement_threshold(cluster, "-1")
        postmaster = (cluster / "data/postmaster.pid").read_text()
        saved = credential.read_text()
        again = json.loads(molds("init", "--json"))
        assert again["result"]["database_url"] is None, again
        assert credential.read_text() == saved
        wait_for_slow_statement_threshold(cluster, "1s")
        assert (cluster / "data/postmaster.pid").read_text() == postmaster
        run(["psql", (cluster / "admin-url").read_text().strip(), "-XAtc",
             "select pg_sleep(1.1) /* slow statement probe */"])
        log = (cluster / "postgres.log").read_text()
        assert re.search(r"duration: [0-9.]+ ms  statement: .*slow statement probe", log), log

        # A reset saves a new URL, and the old one stops authenticating.
        molds("init", "--reset-credentials", "--json")
        assert credential.read_text() != saved
        molds(
            "show", "work-1", "--json",
            environment={**env, "MOLDS_DATABASE_URL": saved.strip()},
            expected=1,
        )
        status = json.loads(molds("status", "--json"))
        assert status["result"]["issues"] == [], status

        cold_copy_checks(binary, env, work, cluster)
        upgrade_backup_checks(binary, env, work, cluster)

        # A credential file naming another database is the user's: local
        # init refuses to reset over it.
        saved = credential.read_text()
        credential.write_text("postgres://app:secret@db.example.invalid/molds\n")
        molds("init", "--reset-credentials", "--json", expected=1)
        assert credential.read_text() == "postgres://app:secret@db.example.invalid/molds\n"
        credential.write_text(saved)

        # An explicit administrator URL initializes its own database and never
        # adopts the saved local app URL.
        # The cluster's empty `postgres` database stands in for one the
        # operator provides.
        admin_url = (cluster / "admin-url").read_text().strip()
        hosted_url = admin_url.replace("/molds?", "/postgres?")
        run([
            "psql", hosted_url, "-X", "-v", "ON_ERROR_STOP=1",
            "-c", "create role database_owner login createrole password 'fixture-password'",
            "-c", "alter database postgres owner to database_owner",
        ])
        owner_url = "postgres://database_owner:fixture-password@" + hosted_url.split("@", 1)[1]
        init_command = shell_block(molds("docs", "setup"), "## Your PostgreSQL").splitlines()[0]
        refused = subprocess.run(
            ["sh", "-c", init_command.replace("'<admin-url>'", '"$owner_url"')],
            env={**env, "PATH": f"{binary.parent}:{env['PATH']}", "owner_url": owner_url},
            cwd=work, text=True, capture_output=True,
        )
        assert refused.returncode == 1 and "PostgreSQL superuser" in refused.stderr, refused.stderr
        assert "ALTER ROLE ... NOSUPERUSER" in refused.stderr, refused.stderr
        assert run([
            "psql", owner_url, "-XAt", "-c",
            "select to_regclass('public.molds_installation') is null",
        ]) == "t"
        print(f"Hosted setup as a non-superuser database owner: PASS ({refused.stderr.strip()})",
              flush=True)

        other = json.loads(molds(
            "init", "--json",
            environment={**env, "MOLDS_ADMIN_URL": hosted_url},
        ))
        assert other["result"]["database_url"], other

        # After a reboot the stale postmaster.pid can name an unrelated live
        # process; the next command still starts the server.
        run([pg_ctl, "--pgdata", cluster / "data", "--wait", "stop"])
        unrelated = subprocess.Popen(["sleep", "60"])
        try:
            (cluster / "data/postmaster.pid").write_text(f"{unrelated.pid}\n")
            molds("show", "work-1", "--json")
        finally:
            unrelated.kill()

        # On hosts that hide other users' processes, ps can report no match
        # for a live PID that this user has no permission to signal.
        try:
            os.kill(1, 0)
        except PermissionError:
            molds("local", "stop", "--json")
            hidden_ps = work / "hidden-ps"
            hidden_ps.mkdir()
            ps = hidden_ps / "ps"
            ps.write_text("#!/bin/sh\nexit 1\n")
            ps.chmod(0o755)
            pid_file = cluster / "data/postmaster.pid"
            pid_file.write_text("1\n")
            hidden_env = {**env, "PATH": f"{hidden_ps}:{env['PATH']}"}
            molds("local", "stop", "--json", environment=hidden_env)
            assert not pid_file.exists()
            pid_file.write_text("1\n")
            molds("show", "work-1", "--json", environment=hidden_env)
            assert int(pid_file.read_text().splitlines()[0]) > 1

        # Another listener on the port while the server is stopped is not
        # mistaken for it: the command fails naming the local server.
        run([pg_ctl, "--pgdata", cluster / "data", "--wait", "stop"])
        port = int(admin_url.rsplit(":", 1)[1].split("/", 1)[0])
        with socket.create_server(("127.0.0.1", port)):
            failure = subprocess.run(
                [binary, "show", "work-1", "--json"],
                env=env, cwd=work, text=True, capture_output=True,
            )
        assert failure.returncode == 1, failure
        assert "molds init" in json.loads(failure.stderr)["message"], failure.stderr

        # init moves the cluster off a port another process holds, and the
        # saved app URL follows it.
        with socket.create_server(("127.0.0.1", port)):
            molds("init", "--json")
        assert f":{port}/" not in credential.read_text()
        molds("show", "work-1", "--json")

        # The published backup, then the local restore runbook: a mold
        # created after the backup is gone once the backup is restored.
        topic = (ROOT / "crates/molds-cli/src/docs/restore.md").read_text()
        runbook_env = {
            **env,
            "admin_url": (cluster / "admin-url").read_text().strip(),
            "MOLDS_BIN": str(binary),
            "PATH": f"{binary.parent}:{env['PATH']}",
        }
        run(["sh", "-c", shell_block(topic, "## Atomic backup")], env=runbook_env, cwd=work)
        molds("create", "after backup")
        del runbook_env["admin_url"]
        run(
            ["sh", "-c", shell_block(topic, "## Restore into the local PostgreSQL")],
            env=runbook_env, cwd=work,
        )
        molds("show", "work-1", "--json")
        listed = json.loads(molds("list", "--json"))
        titles = [mold["title"] for mold in listed["result"]["molds"]]
        assert "after backup" not in titles, titles
    finally:
        for pg_ctl in cluster.glob("*/bin/pg_ctl"):
            subprocess.run(
                [pg_ctl, "--pgdata", cluster / "data", "--mode", "fast", "--wait", "stop"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
        shutil.rmtree(temporary, ignore_errors=True)
    print("molds local PostgreSQL conformance: PASS")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (AssertionError, OSError, RuntimeError) as error:
        print(f"molds local PostgreSQL conformance failed: {error}", file=sys.stderr)
        traceback.print_exc()
        raise SystemExit(1)
