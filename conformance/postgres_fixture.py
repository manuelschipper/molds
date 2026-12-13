"""The disposable PostgreSQL server every conformance gate starts.

Each gate keeps its own container lifecycle: naming, readiness polling, retry
limits, and cleanup. This module owns only what they must agree on: the image
pin, the container startup argv, and the readiness probe.
"""

import subprocess

POSTGRES_IMAGE = (
    "postgres:16-alpine@sha256:"
    "20edbde7749f822887a1a022ad526fde0a47d6b2be9a8364433605cf65099416"
)


def postgres_container_argv(container, *, user="molds", host_port=""):
    """Returns the `docker run` argv for a disposable server whose user,
    password, and database are all named `user`.

    An empty `host_port` lets Docker choose one; read it back with
    `docker port`.
    """
    return [
        "docker", "run", "-d", "--name", container,
        "-p", f"127.0.0.1:{host_port}:5432",
        "-e", f"POSTGRES_PASSWORD={user}", "-e", f"POSTGRES_USER={user}",
        "-e", f"POSTGRES_DB={user}", POSTGRES_IMAGE,
        # A credential reset waits out the server's authentication_timeout
        # (60 s by default) plus 5 s, and the suites reset many times.
        # Not lower than a few seconds: one store test holds a login
        # mid-authentication while a reset runs its first pass.
        "-c", "authentication_timeout=5s",
    ]


def postgres_is_ready(container, *, user="molds"):
    """Probes once whether the container's final server accepts TCP connections.

    -h forces a TCP check: the entrypoint's temporary initdb server answers
    pg_isready over the unix socket long before the final server listens, so a
    socket-based probe passes too early.
    """
    ready = subprocess.run(
        [
            "docker", "exec", container,
            "pg_isready", "-h", "127.0.0.1", "-U", user, "-d", user,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    return ready.returncode == 0
