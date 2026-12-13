"""Actual-process client harness for the public caller-owned session protocol."""
import json
import socket
import subprocess
import threading
import time
from urllib.parse import urlsplit, urlunsplit


class SessionClient:
    def __init__(self, binary, env, cwd):
        self.child = subprocess.Popen(
            [str(binary), "session"], env=env, cwd=cwd,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        self.sequence = 0
        self.terminal_exit = None

    def request(self, argv, stdin=None):
        if self.terminal_exit is not None:
            raise RuntimeError("session has ended; outcome must be resolved explicitly")
        self.sequence += 1
        identifier = str(self.sequence)
        request = {"id": identifier, "argv": argv}
        if stdin is not None:
            request["stdin"] = stdin
        frame = (json.dumps(request, ensure_ascii=False) + "\n").encode()
        assert len(frame) <= 4 * 1024 * 1024
        self.child.stdin.write(frame)
        self.child.stdin.flush()
        frame = self.child.stdout.readline(16 * 1024 * 1024 + 1)
        if not frame or len(frame) > 16 * 1024 * 1024 or not frame.endswith(b"\n"):
            raise RuntimeError("session response lost or oversized; write outcome uncertain")
        response = json.loads(frame)
        assert response["id"] == identifier
        if response["terminal"]:
            self.terminal_exit = response["exit_code"]
        return response

    def __enter__(self):
        return self

    def __exit__(self, *exception):
        self.child.stdin.close()
        if exception[0] is not None:
            self.child.terminate()
        try:
            code = self.child.wait(timeout=10)
            if exception[0] is None:
                expected = self.terminal_exit if self.terminal_exit is not None else 0
                assert code == expected, self.child.stderr.read().decode()
                assert not self.child.stdout.read()
        finally:
            if self.child.poll() is None:
                self.child.kill()
                self.child.wait()
            self.child.stdout.close()
            self.child.stderr.close()


class DelayedProxy:
    """Count TCP connections and delay server packets, including TLS/auth setup."""
    def __init__(self, url, delay):
        self.listener = socket.socket()
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen()
        self.listener.settimeout(0.1)
        parsed = urlsplit(url)
        self.target = (parsed.hostname, parsed.port)
        self.url = urlunsplit(parsed._replace(netloc=(
            f"{parsed.username}:{parsed.password}@127.0.0.1:{self.listener.getsockname()[1]}"
        )))
        self.delay = delay
        self.connections = 0
        self.stopped = threading.Event()
        self.workers = []
        self.thread = threading.Thread(target=self.accept)

    def accept(self):
        while not self.stopped.is_set():
            try:
                client, _ = self.listener.accept()
            except socket.timeout:
                continue
            upstream = socket.create_connection(self.target)
            self.connections += 1
            for source, target, delay in [(client, upstream, 0), (upstream, client, self.delay)]:
                worker = threading.Thread(target=self.forward, args=(source, target, delay))
                self.workers.append(worker)
                worker.start()

    def forward(self, source, target, delay):
        try:
            while data := source.recv(65536):
                time.sleep(delay)
                target.sendall(data)
        except OSError:
            pass
        finally:
            try:
                target.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.stopped.set()
        self.thread.join(timeout=5)
        self.listener.close()
        for worker in self.workers:
            worker.join(timeout=5)
        assert not any(worker.is_alive() for worker in self.workers)


def measure_session(binary, env, cwd):
    query = "select pg_backend_pid() as pid, session_user as role"
    for delay in [0, 0.01]:
        with DelayedProxy(env["MOLDS_DATABASE_URL"], delay) as proxy:
            measured = dict(env, MOLDS_DATABASE_URL=proxy.url)
            started = time.monotonic()
            pids = set()
            for _ in range(3):
                result = subprocess.run(
                    [str(binary), "sql", query, "--json"], env=measured, cwd=cwd,
                    capture_output=True, text=True, check=True,
                )
                pids.add(json.loads(result.stdout)["result"]["rows"][0]["pid"])
            one_shot_seconds = time.monotonic() - started
            one_shot_connections = proxy.connections
            assert len(pids) == 3
            started = time.monotonic()
            with SessionClient(binary, measured, cwd) as session:
                first = session.request(["sql", query])
                assert first["exit_code"] == 0, first
                pid = first["envelope"]["result"]["rows"][0]["pid"]
                for _ in range(2):
                    response = session.request(["sql", query])
                    assert response["exit_code"] == 0, response
                    assert response["envelope"]["result"]["rows"][0]["pid"] == pid
            session_seconds = time.monotonic() - started
            session_connections = proxy.connections - one_shot_connections
            assert session_connections < one_shot_connections, (
                session_connections, one_shot_connections,
            )
            print(json.dumps({
                "session_measurement": {
                    "server_packet_delay_seconds": delay,
                    "requests": 3,
                    "one_shot_connections": one_shot_connections,
                    "session_connections": session_connections,
                    "one_shot_seconds": round(one_shot_seconds, 3),
                    "session_seconds": round(session_seconds, 3),
                }
            }), flush=True)
