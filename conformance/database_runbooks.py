#!/usr/bin/env python3
"""Check schema upgrades and published backup, restore, and redaction runbooks."""

import difflib
import hashlib
import json
import os
import shutil
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import traceback
import urllib.parse
from pathlib import Path

from postgres_fixture import postgres_container_argv, postgres_is_ready
from runtime_credentials import runtime_environment


ROOT = Path(__file__).resolve().parents[1]


def run(command, *, env=None, cwd=ROOT, expected=0, timeout=90):
    result = subprocess.run(
        [str(item) for item in command],
        env=env,
        cwd=cwd,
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


def start_postgres(container):
    run(postgres_container_argv(container))
    # Docker chose the host port while binding it, so no other process can take
    # it between the choice and the bind.
    port = int(run(["docker", "port", container, "5432/tcp"]).rsplit(":", 1)[1])
    for _ in range(120):
        ready = postgres_is_ready(container)
        try:
            connected = socket.create_connection(("127.0.0.1", port), timeout=0.25)
        except OSError:
            connected = None
        if connected:
            connected.close()
        if ready and connected:
            return port
        time.sleep(0.25)
    raise AssertionError(f"PostgreSQL {container} did not become ready")


def write_client_shims(directory):
    pg_dump = directory / "pg_dump"
    pg_dump.write_text(
        "#!/bin/sh\n"
        "exec docker exec \"$MOLDS_TEST_POSTGRES_CONTAINER\" "
        "pg_dump -U molds -d molds -Fc\n"
    )
    pg_restore = directory / "pg_restore"
    pg_restore.write_text(
        "#!/bin/sh\n"
        "if test \"${1:-}\" = --list; then\n"
        "  exec docker exec -i \"$MOLDS_TEST_POSTGRES_CONTAINER\" pg_restore --list\n"
        "fi\n"
        "for argument do archive=$argument; done\n"
        "docker exec -i \"$MOLDS_TEST_POSTGRES_CONTAINER\" "
        "pg_restore -U molds -d molds --exit-on-error --single-transaction "
        "--no-owner --no-privileges <\"$archive\"\n"
    )
    pg_dump.chmod(0o700)
    pg_restore.chmod(0o700)


def shell_block(topic, heading):
    section = topic.split(heading, 1)[1]
    return section.split("```sh", 1)[1].split("```", 1)[0].strip()


def sql_block(topic, heading):
    section = topic.split(heading, 1)[1]
    return section.split("```sql", 1)[1].split("```", 1)[0]


def sql(container, statement, database="molds"):
    return run([
        "docker", "exec", container, "psql", "-U", "molds", "-d", database,
        "-X", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-c", statement,
    ])


def target_url(source, port):
    parsed = urllib.parse.urlparse(source)
    return urllib.parse.urlunparse(parsed._replace(
        netloc=f"{parsed.username}:{parsed.password}@127.0.0.1:{port}"
    ))


def catalog(container, database):
    dumped = run([
        "docker", "exec", container, "pg_dump", "-U", "molds", "-d", database,
        "--schema-only", "--schema=public", "--schema=api_v1",
        "--schema=molds_internal",
    ])
    identity = sql(container, "select installation_id from public.molds_installation", database)
    dumped = dumped.replace(f"molds_{identity}_", "molds_INSTALLATION_")
    # Recent PostgreSQL clients generate a random psql restriction key for
    # each dump. It is not a catalog object.
    return "\n".join(
        line for line in dumped.splitlines()
        if not line.startswith(("\\restrict ", "\\unrestrict "))
    )


def check_schema_upgrades(container, binary, env):
    upgrades = sorted((ROOT / "crates/molds-store/src/upgrades").glob("*.sql"))
    if not upgrades:
        print("schema upgrades: SKIP (no registered upgrades)", flush=True)
        return
    fresh_catalog = catalog(container, "molds")
    fresh_digest = sql(container, "select schema_digest from public.molds_installation")
    base_env = {key: value for key, value in os.environ.items() if not key.startswith("MOLDS_")}
    for index, upgrade in enumerate(upgrades):
        source = upgrade.read_text().splitlines()[0].removeprefix("-- Source: ")
        commit, schema_path = source.split(":", 1)
        with tempfile.TemporaryDirectory(prefix="molds-upgrade-source-") as directory:
            directory = Path(directory)
            archive = directory / "source.tar"
            run(["git", "archive", "--format=tar", "--output", archive, commit])
            old_source = directory / "source"
            old_source.mkdir()
            with tarfile.open(archive) as package:
                package.extractall(old_source, filter="data")
            digest = "sha256:" + hashlib.sha256((old_source / schema_path).read_bytes()).hexdigest()
            assert upgrade.stem == digest.removeprefix("sha256:"), upgrade
            run(["cargo", "build", "-p", "molds", "--locked", "--target-dir", directory / "target"],
                env=base_env, cwd=old_source, timeout=600)
            old_binary = directory / "target/debug/molds"
            home = directory / "home"
            home.mkdir()
            database = f"molds_upgrade_{index}"
            sql(container, f"create database {database}")
            try:
                admin_url = urllib.parse.urlparse(env["MOLDS_ADMIN_URL"])
                admin_env = dict(
                    base_env, HOME=str(home), XDG_CONFIG_HOME=str(home / "config"),
                    MOLDS_ADMIN_URL=urllib.parse.urlunparse(admin_url._replace(path=f"/{database}")),
                    MOLDS_ACTOR="conformance-upgrades",
                )
                initialized = json.loads(run([old_binary, "init", "--json"], env=admin_env, cwd=home))
                upgrade_env = dict(admin_env, **runtime_environment(initialized["result"]["database_url"]))
                assert sql(container, "select schema_digest from public.molds_installation",
                           database) == digest
                # Populate through this schema's own binary: new tables or
                # columns never have to be transplanted into historical SQL.
                run([old_binary, "projects", "create", "work", "--json"], env=upgrade_env, cwd=home)
                run([old_binary, "create", "Before upgrade", "--project", "work", "--json"],
                    env=upgrade_env, cwd=home)
                run([old_binary, "set", "work-1", 'kept={"value":7}', "--base-revision", "1", "--json"],
                    env=upgrade_env, cwd=home)
                section = directory / "section.txt"
                section.write_text("Section written by the old binary.\n")
                run([old_binary, "section", "set", "work-1", "Notes", "--file", section,
                     "--base-revision", "2", "--json"], env=upgrade_env, cwd=home)
                before = [json.loads(run([old_binary, "show", "work-1", *args, "--json"],
                                         env=upgrade_env, cwd=home))
                          for args in ([], ["--revision", "1"])]
                # Idempotency keys are permanent, so a claim made before the
                # upgrade must still replay as the same request after it.
                # Binaries from 022228f5 until da9c3c4e fingerprinted a
                # note-less claim with a null note; main never pointed at one,
                # so no kept database holds their receipts and no Source may
                # be taken from that range.
                claim = [old_binary, "lease", "claim", "work-1", "upgrade-replay", "--ttl", "86400",
                         "--idempotency-key", "before-upgrade-claim", "--json"]
                claimed = json.loads(run(claim, env=upgrade_env, cwd=home))["result"]
                # Missing or invalid app credentials must not commit a schema
                # that the old binary can no longer open.
                bad_app = urllib.parse.urlparse(upgrade_env["MOLDS_DATABASE_URL"])
                bad_app = urllib.parse.urlunparse(bad_app._replace(
                    netloc=f"{bad_app.username}:wrong-password@{bad_app.hostname}:{bad_app.port}"
                ))
                for refused_env, args in (
                    (admin_env, []),
                    (admin_env, ["--allow-shared-database"]),
                    (dict(upgrade_env, MOLDS_DATABASE_URL=bad_app), []),
                ):
                    refused = subprocess.run(
                        [str(binary), "init", *args, "--json"], env=refused_env, cwd=home,
                        text=True, capture_output=True, timeout=90,
                    )
                    assert refused.returncode == 1 and not refused.stdout, refused
                    error = json.loads(refused.stderr)
                    assert error["error"] == "environment" and "MOLDS_DATABASE_URL" in error["message"], error
                    assert sql(container, "select schema_digest from public.molds_installation",
                               database) == digest
                    assert json.loads(run([old_binary, "show", "work-1", "--json"],
                                          env=upgrade_env, cwd=home)) == before[0]
                refused = subprocess.run(
                    [str(binary), "show", "work-1", "--json"], env=upgrade_env, cwd=home,
                    text=True, capture_output=True, timeout=90,
                )
                assert refused.returncode == 1 and not refused.stdout, refused
                error = json.loads(refused.stderr)
                assert error["error"] == "environment" and "molds init" in error["message"], error
                run([binary, "init", "--json"], env=upgrade_env, cwd=home)
                assert sql(container, "select schema_digest from public.molds_installation",
                           database) == fresh_digest
                upgraded_catalog = catalog(container, database)
                assert upgraded_catalog == fresh_catalog, "\n".join(difflib.unified_diff(
                    fresh_catalog.splitlines(), upgraded_catalog.splitlines(),
                    fromfile="fresh", tofile=str(upgrade),
                ))
                after = [json.loads(run([binary, "show", "work-1", *args, "--json"],
                                        env=upgrade_env, cwd=home))
                         for args in ([], ["--revision", "1"])]
                assert after == before, (before, after)
                replayed = json.loads(run([binary, *claim[1:]], env=upgrade_env, cwd=home))["result"]
                assert replayed["reused"] and replayed["live"], replayed
                assert replayed["token"] == claimed["token"] and replayed["note"] is None, replayed
                run([binary, "title", "work-1", "After upgrade", "--base-revision",
                     str(after[0]["result"]["document"]["revision"]), "--json"],
                    env=upgrade_env, cwd=home)
                run([binary, "init", "--json"], env=upgrade_env, cwd=home)
                print(f"schema upgrade {digest}: PASS", flush=True)
            finally:
                sql(container, f"drop database {database} with (force)")


def check_redaction(container, binary, env, work):
    """Runs the published redaction scripts inside the container, where psql
    reads redact.txt beside them, and checks no copy of the text survives."""
    secret = "S3CR3T-TOKEN"

    def molds(*arguments, expected=0):
        return run(
            [binary, *arguments, "--project", "work", "--json"],
            env=env, cwd=work, expected=expected,
        )

    def write(verb, id, *arguments):
        current = json.loads(molds("show", id))["result"]["document"]["revision"]
        return molds(*verb, id, *arguments, "--base-revision", current)

    leak = json.loads(molds("create", f"Notes on {secret}"))["result"]["id"]
    content = work / "content.txt"
    content.write_text(f"first {secret} line")
    keyed_set = [
        "section", "set", "--file", content, "--idempotency-key", "leak-set",
    ]
    molds(*keyed_set, leak, "Log", "--base-revision", 1)
    for appended in ("kept", "after"):
        content.write_text(appended)
        molds("section", "append", "--file", content, leak, "Log")
    write(["set"], leak, f'note="{secret}"')
    leak_emit = [
        "events", "emit", "ext.runbook.leak", json.dumps({"token": secret}),
        "--idempotency-key", "leak-emit",
    ]
    molds(*leak_emit)
    molds("lease", "claim", leak, "--note", f"holding {secret}")
    # A block already equal to a redacted one: the redacted chain merges into it.
    equal = json.loads(molds("create", "Equal"))["result"]["id"]
    content.write_text("first [redacted] line")
    molds("section", "set", "--file", content, equal, "Log", "--base-revision", 1)
    sql(container, """
        create statistics public.runbook_stats (mcv) on title, state
          from public.molds;
        analyze public.molds""")

    topic = (ROOT / "crates/molds-cli/src/docs/redaction.md").read_text()
    scripts = work / "redaction"
    scripts.mkdir()
    (scripts / "redact.sql").write_text(sql_block(topic, "## Erase"))
    (scripts / "wal.sql").write_text(
        sql_block(topic, "## Clear old rows and the write-ahead log")
    )
    run(["docker", "cp", scripts, f"{container}:/tmp/redaction"])
    admin = ["-e", "admin_url=postgres://molds:molds@127.0.0.1:5432/molds"]

    def in_container(command, expected=0):
        return run([
            "docker", "exec", "-w", "/tmp/redaction", *admin, container,
            "sh", "-c", command,
        ], expected=expected)

    redact = shell_block(topic, "## Erase")
    epoch = sql(container, "select stream_epoch from public.projects where name='work'")

    # A text in a field key is refused before anything changes.
    write(["set"], leak, "keyed-name=1")
    in_container("printf 'keyed-name\\n' > redact.txt")
    assert "a name holds the text" in in_container(f"{redact} 2>&1", expected=3)
    assert sql(
        container, "select stream_epoch from public.projects where name='work'"
    ) == epoch
    write(["unset"], leak, "keyed-name")

    in_container(f"printf '{secret}\\n' > redact.txt")
    in_container(redact)
    in_container('psql "$admin_url" -X -f wal.sql')
    in_container(
        "grep -rlF -f redact.txt /var/lib/postgresql/data", expected=1,
    )
    assert sql(
        container, "select stream_epoch from public.projects where name='work'"
    ) != epoch

    shown = json.loads(molds("show", leak))["result"]["document"]
    assert shown["title"] == "Notes on [redacted]"
    assert shown["fields"]["note"] == "[redacted]"
    assert shown["sections"] == [
        {"name": "Log", "content": "first [redacted] line\n\nkept\n\nafter"}
    ]
    # Every revision held the text in its title.
    revisions = json.loads(molds("show", leak, "--revisions"))["result"]
    assert {revision["content_hash"] for revision in revisions} == {"redacted"}
    assert sql(container, f"""
        select count(distinct p ->> 1) from public.documents d,
               jsonb_array_elements(d.section_blocks) p
         where d.revision = 2
           and d.mold_seq in ({leak.rsplit("-", 1)[1]}, {equal.rsplit("-", 1)[1]})""") == "1"
    # Section events name the moved blocks, which hold the redacted text.
    assert sql(container, """
        select string_agg(b.content, '|' order by e.seq) from public.events e
          join public.blocks b
            on b.project_id = e.project_id and b.hash = e.payload ->> 'block'
         where e.project_id = (select id from public.projects where name = 'work')
           and e.event_type in ('core.section_set', 'core.section_append')
           and e.mold_seq = """ + leak.rsplit("-", 1)[1]) == "first [redacted] line|kept|after"

    # Fingerprints were replaced: a late retry no longer replays.
    content.write_text(f"first {secret} line")
    molds(*keyed_set, leak, "Log", "--base-revision", 1, expected=23)
    molds(*leak_emit, expected=23)
    # The text stored again is stored as new, not shared with a redacted block.
    write(["section", "set", "--file", content], leak, "Log")
    assert json.loads(molds("show", leak))["result"]["document"]["sections"][0][
        "content"
    ] == f"first {secret} line"


def main():
    suffix = str(os.getpid())
    source_container = f"molds-runbook-source-{suffix}"
    target_container = f"molds-runbook-target-{suffix}"
    lost_target_container = f"molds-runbook-lost-target-{suffix}"
    temporary = Path(tempfile.mkdtemp(prefix="molds-runbooks-"))
    try:
        run(["cargo", "build", "-p", "molds"])
        source_port = start_postgres(source_container)
        target_port = start_postgres(target_container)
        lost_target_port = start_postgres(lost_target_container)

        shim_dir = temporary / "bin"
        shim_dir.mkdir()
        write_client_shims(shim_dir)
        path = os.pathsep.join([
            str(shim_dir),
            str(ROOT / "conformance/bin"),
            str(ROOT / "target/debug"),
            os.environ.get("PATH", ""),
        ])
        base_env = {
            key: value for key, value in os.environ.items()
            if not key.startswith("MOLDS_")
        }
        source_home = temporary / "source-home"
        source_work = temporary / "source-work"
        source_home.mkdir()
        source_work.mkdir()
        source_admin_url = (
            f"postgres://molds:molds@127.0.0.1:{source_port}/molds?sslmode=disable"
        )
        source_env = dict(
            base_env,
            PATH=path,
            HOME=str(source_home),
            XDG_CONFIG_HOME=str(temporary / "source-config"),
            admin_url=source_admin_url,
            MOLDS_ACTOR="conformance-runbooks",
            MOLDS_TEST_POSTGRES_CONTAINER=source_container,
        )
        binary = ROOT / "target/debug/molds"
        source_admin_env = dict(source_env, MOLDS_ADMIN_URL=source_admin_url)
        initialized = json.loads(
            run([binary, "init", "--json"], env=source_admin_env, cwd=source_work)
        )
        source_env.update(
            runtime_environment(initialized["result"]["database_url"])
        )
        source_admin_env.update(source_env)
        run(
            [binary, "projects", "create", "work", "--json"],
            env=source_admin_env,
            cwd=source_work,
        )
        created = json.loads(run(
            [binary, "create", "Before backup", "--project", "work", "--json"],
            env=source_env,
            cwd=source_work,
        ))
        assert created["result"]["id"] == "work-1"
        check_schema_upgrades(source_container, binary, source_admin_env)
        emit_command = [
            binary, "events", "emit", "ext.runbook.before_restore", "{}",
            "--idempotency-key", "restore-emit", "--project", "work", "--json",
        ]
        emitted = json.loads(run(
            emit_command, env=source_env, cwd=source_work,
        ))["result"]
        assert emitted["reused"] is False
        source_event_count = sql(source_container, "select count(*) from public.events")
        source_epoch = sql(
            source_container,
            "select stream_epoch from public.projects where name='work'",
        )

        topic = (ROOT / "crates/molds-cli/src/docs/restore.md").read_text()
        backup_block = shell_block(topic, "## Atomic backup")
        backup_dir = temporary / "backup"
        backup_dir.mkdir()
        victim = backup_dir / "victim"
        victim.write_text("keep\n")
        archive = backup_dir / "molds.dump"
        archive.symlink_to(victim)
        run(["sh", "-c", backup_block], env=source_env, cwd=backup_dir, expected=1)
        assert victim.read_text() == "keep\n"
        archive.unlink()
        run(["sh", "-c", backup_block], env=source_env, cwd=backup_dir)
        assert archive.is_file() and not archive.is_symlink()
        assert stat.S_IMODE(archive.stat().st_mode) == 0o600
        assert not list(backup_dir.glob(".molds.dump.*"))

        target_home = temporary / "target-home"
        target_home.mkdir()
        target_admin_url = (
            f"postgres://molds:molds@127.0.0.1:{target_port}/molds?sslmode=disable"
        )
        target_env = dict(
            base_env,
            PATH=path,
            HOME=str(target_home),
            XDG_CONFIG_HOME=str(temporary / "target-config"),
            admin_url=target_admin_url,
            MOLDS_DATABASE_URL=target_url(
                source_env["MOLDS_DATABASE_URL"], target_port
            ),
            MOLDS_TEST_POSTGRES_CONTAINER=target_container,
        )
        restore_block = shell_block(
            topic, "## Restore into an operator-provisioned empty database"
        )
        run(["sh", "-c", restore_block], env=target_env, cwd=backup_dir)
        retained_block = shell_block(
            topic, "With the retained app URL pointed at the target"
        )
        run(["sh", "-c", retained_block], env=target_env, cwd=backup_dir)
        restored = json.loads(run(
            [binary, "show", "work-1", "--project", "work", "--json"],
            env=target_env,
            cwd=backup_dir,
        ))
        assert restored["result"]["document"]["title"] == "Before backup"
        target_epoch = sql(
            target_container,
            "select stream_epoch from public.projects where name='work'",
        )
        assert target_epoch != source_epoch
        replayed = json.loads(run(
            emit_command, env=target_env, cwd=backup_dir,
        ))["result"]
        assert replayed["reused"] is True
        assert replayed["cursor"] == emitted["cursor"]
        assert replayed["seq"] == emitted["seq"]
        assert sql(target_container, "select count(*) from public.events") == source_event_count
        stale_read = subprocess.run(
            [
                str(binary), "events", "--project", "work",
                "--since", replayed["cursor"], "--json",
            ],
            env=target_env,
            cwd=backup_dir,
            text=True,
            capture_output=True,
            timeout=90,
        )
        assert stale_read.returncode == 24, stale_read.stderr
        assert not stale_read.stdout
        reset = json.loads(stale_read.stderr)
        assert reset["error"] == "reset_required"
        assert reset["start_cursor"] == f"{target_epoch}:work:0"

        lost_target_admin_url = (
            f"postgres://molds:molds@127.0.0.1:{lost_target_port}/molds?sslmode=disable"
        )
        lost_target_home = temporary / "lost-target-home"
        lost_target_home.mkdir()
        lost_target_env = dict(
            base_env,
            PATH=path,
            HOME=str(lost_target_home),
            XDG_CONFIG_HOME=str(temporary / "lost-target-config"),
            admin_url=lost_target_admin_url,
            MOLDS_TEST_POSTGRES_CONTAINER=lost_target_container,
        )
        run(["sh", "-c", restore_block], env=lost_target_env, cwd=backup_dir)
        lost_block = shell_block(topic, "If the app URL was not retained")
        run(["sh", "-c", lost_block], env=lost_target_env, cwd=backup_dir)
        lost_title = sql(
            lost_target_container,
            "select title from api_v1.molds where id='work-1'",
        )
        assert lost_title == "Before backup"
        check_redaction(source_container, binary, source_env, source_work)
        print("database runbook conformance: PASS")
        return 0
    finally:
        for container in (source_container, target_container, lost_target_container):
            subprocess.run(
                ["docker", "rm", "-f", container],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        shutil.rmtree(temporary, ignore_errors=True)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (AssertionError, OSError, RuntimeError, ValueError) as error:
        print(f"database runbook conformance failed: {error}", file=sys.stderr)
        traceback.print_exc()
        raise SystemExit(1)
