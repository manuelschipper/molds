#!/usr/bin/env python3
"""Record the homepage terminal demo into demo.json.

Every command the demo shows runs for real: this script starts a disposable
PostgreSQL container, points the `molds` on PATH at it under a throwaway HOME,
plays each scene, and saves what each command printed, its exit code, and the
events it appended. build.py inlines the result; the page only replays it.
Re-record after a change to any output the demo shows. Requires a `docker`
command: Docker, or Podman behind a `docker` script (see conformance/README.md).
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "conformance"))
from postgres_fixture import postgres_container_argv, postgres_is_ready  # noqa: E402

# Run before the first scene and not shown.
SETUP = [
    "molds projects create work",
    "molds types add task",
    "molds states add review --type task",
    "molds types default task",
]

# A step runs `cmd` in bash as the actor named by its pane. `save` keeps the
# first output field as a shell variable that later commands show as "$NAME".
SCENES = [
    {"id": "one-mold", "panes": ["planner"], "steps": [
        {"pane": "planner", "cmd": 'molds create "Ship login rate limiting"'},
        {"pane": "planner", "cmd": "molds section set work-1 Plan --base-revision 1 --stdin <<< 'Cap failed logins at 5 per minute per IP.'"},
        {"pane": "planner", "cmd": "molds show work-1"},
    ]},
    {"id": "stale-writes", "panes": ["agent-a", "agent-b"], "steps": [
        {"pane": "agent-a", "cmd": "molds section set work-1 Plan --base-revision 2 --stdin <<< 'Cap failed logins at 5 per minute per IP; lock out after 20.'"},
        {"pane": "agent-b", "cmd": "molds section set work-1 Plan --base-revision 2 --stdin <<< 'Cap failed logins at 5 per minute per IP and per account.'"},
        {"pane": "agent-b", "cmd": "molds show work-1 --section Plan"},
        {"pane": "agent-b", "cmd": "molds section set work-1 Plan --base-revision 3 --stdin <<< 'Cap failed logins at 5 per minute per IP and per account; lock out after 20.'"},
    ]},
    {"id": "retries", "panes": ["agent-a"], "steps": [
        {"pane": "agent-a", "cmd": 'molds create "Add audit log" --idempotency-key audit-log-1'},
        {"pane": "agent-a", "cmd": 'molds create "Add audit log" --idempotency-key audit-log-1'},
        {"pane": "agent-a", "cmd": 'molds create "Add audit trail" --idempotency-key audit-log-1'},
    ]},
    {"id": "leases", "panes": ["worker-1", "worker-2"], "steps": [
        {"pane": "worker-1", "cmd": 'molds lease claim work-1 review --ttl 3 --note "pid 4242 on build-3"',
         "save": "TOKEN"},
        {"pane": "worker-2", "cmd": "molds lease claim work-1 review --ttl 60"},
        {"pane": "worker-1", "cmd": "sleep 4"},
        {"pane": "worker-2", "cmd": "molds lease claim work-1 review --ttl 60"},
        {"pane": "worker-1", "cmd": 'molds state work-1 review --base-revision 4 --lease "$TOKEN"'},
    ]},
    {"id": "workflow", "panes": ["lead", "agent-a"], "steps": [
        {"pane": "lead", "cmd": "molds states allow open review"},
        {"pane": "lead", "cmd": "molds states allow review closed"},
        {"pane": "lead", "cmd": "molds states mode restricted"},
        {"pane": "agent-a", "cmd": "molds state work-2 closed --base-revision 1"},
        {"pane": "agent-a", "cmd": "molds state work-2 review --base-revision 1"},
    ]},
    {"id": "sql", "panes": ["lead"], "steps": [
        {"pane": "lead", "cmd": "molds sql \"select id, state, revision, updated_by from api_v1.molds"
                                " where project = 'work' order by id\""},
    ]},
    {"id": "build", "panes": ["agent", "worker"], "steps": [
        {"pane": "agent", "cmd": "molds docs start | head -n 4"},
        {"pane": "agent", "cmd": "molds types add epic"},
        {"pane": "agent", "cmd": "molds types edges allow task part-of epic"},
        {"pane": "agent", "cmd": 'molds create "Harden login" --type epic'},
        {"pane": "agent", "cmd": 'molds create "Rate-limit logins"'},
        {"pane": "agent", "cmd": "molds edge add work-4 part-of work-3"},
        {"pane": "worker", "cmd": "molds lease claim work-4 build", "save": "TOKEN"},
        {"pane": "worker", "cmd": 'molds state work-4 review --base-revision 2 --lease "$TOKEN"'},
    ]},
]


def shell(cmd, env):
    return subprocess.run(["bash", "-c", cmd], env=env, capture_output=True, text=True)


def main():
    container = f"molds-homepage-demo-{os.getpid()}"
    home = Path(tempfile.mkdtemp(prefix="molds-homepage-demo-"))
    try:
        subprocess.run(postgres_container_argv(container), check=True, stdout=subprocess.DEVNULL)
        for _ in range(60):
            if postgres_is_ready(container):
                break
            time.sleep(0.5)
        else:
            sys.exit("PostgreSQL did not become ready")
        port = subprocess.run(["docker", "port", container, "5432"], check=True, capture_output=True,
                              text=True).stdout.split()[0].rsplit(":", 1)[1]
        env = {"PATH": os.environ["PATH"], "HOME": str(home), "XDG_CONFIG_HOME": str(home / ".config"),
               "MOLDS_PROJECT": "work", "MOLDS_ACTOR": "lead"}
        init = shell("molds init", {**env, "MOLDS_ADMIN_URL":
                     f"postgres://molds:molds@127.0.0.1:{port}/molds?sslmode=disable"})
        env["MOLDS_DATABASE_URL"] = re.search(r"MOLDS_DATABASE_URL='([^']+)'", init.stdout).group(1)
        for cmd in SETUP:
            assert shell(cmd, env).returncode == 0, cmd
        cursor = json.loads(shell("molds events --json", env).stdout)["result"]["resume_cursor"]

        scenes = []
        for scene in SCENES:
            steps = []
            for step in scene["steps"]:
                run = shell(step["cmd"], {**env, "MOLDS_ACTOR": step["pane"]})
                if "save" in step:
                    env[step["save"]] = run.stdout.split("\t", 1)[0]
                page = json.loads(shell(f"molds events --since '{cursor}' --json", env).stdout)["result"]
                cursor = page["resume_cursor"]
                steps.append({
                    "pane": step["pane"], "cmd": step["cmd"],
                    "out": run.stdout + run.stderr, "exit": run.returncode,
                    "events": [{"type": e["event_type"], "mold": e["mold"], "revision": e["payload"].get("revision"),
                                "actor": e["actor"]} for e in page["events"]],
                })
            scenes.append({"id": scene["id"], "panes": scene["panes"], "steps": steps})
        version = shell("molds --version", env).stdout.strip()
        (HERE / "demo.json").write_text(json.dumps({"recorded_with": version, "scenes": scenes}, indent=1) + "\n")
        print(HERE / "demo.json")
    finally:
        subprocess.run(["docker", "rm", "-f", container], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(home)


if __name__ == "__main__":
    main()
