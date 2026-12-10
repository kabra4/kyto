"""Worker entry point: IPC connection and command loop."""

from __future__ import annotations

import json
import os
import socket
import sys
from typing import Any, Dict

from kyto_worker.runner import _WorkerRunner
from kyto_worker.shim import _install_pytest_shim_if_needed
from kyto_worker.state import _WORKER_ROOT_DIR


def _connect_ipc(endpoint: str) -> socket.socket:
    if endpoint.startswith("tcp://"):
        host_port = endpoint[len("tcp://"):]
        host, port_str = host_port.rsplit(":", 1)
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        sock.connect((host, int(port_str)))
        return sock
    sock_path = endpoint[len("unix://"):] if endpoint.startswith("unix://") else endpoint
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.connect(sock_path)
    return sock


def main() -> None:
    if len(sys.argv) < 2:
        sys.stderr.write("usage: worker.py <ipc_endpoint>\n")
        sys.exit(2)

    # Remove the temp directory where the embedded worker script was materialized from sys.path
    # so `/tmp` never pollutes module imports or `--import-mode=importlib` module naming!
    worker_dir = _WORKER_ROOT_DIR
    sys.path[:] = [p for p in sys.path if not p or os.path.realpath(p) != worker_dir]

    endpoint = sys.argv[1]
    auth_token = os.environ.get("KYTO_IPC_TOKEN", "")
    pytest_ver = _install_pytest_shim_if_needed()

    sock = _connect_ipc(endpoint)
    rfile = sock.makefile("r", encoding="utf-8", buffering=65536)
    wfile = sock.makefile("w", encoding="utf-8", buffering=65536)

    def send(payload: Dict[str, Any]) -> None:
        wfile.write(json.dumps(payload, separators=(",", ":")) + "\n")
        wfile.flush()

    def recv() -> Dict[str, Any]:
        for raw_line in rfile:
            raw_line = raw_line.strip()
            if raw_line:
                return json.loads(raw_line)
        return {}

    runner = _WorkerRunner(send, recv)

    send(
        {
            "event": "ready",
            "python_version": f"{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}",
            "pytest_version": pytest_ver,
            "auth_token": auth_token,
        }
    )

    try:
        for line in rfile:
            line = line.strip()
            if not line:
                continue
            cmd = json.loads(line)
            kind = cmd.get("cmd")
            if kind == "parse_options":
                runner.handle_parse_options(cmd)
            elif kind == "init":
                runner.handle_init(cmd)
            elif kind == "collect_module":
                runner.handle_collect_module(cmd)
            elif kind == "collect_session":
                runner.handle_collect_session(cmd)
            elif kind == "show_fixtures":
                runner.handle_show_fixtures(cmd)
            elif kind == "run_module":
                runner.handle_run_module(cmd)
            elif kind == "run_session":
                runner.handle_run_session(cmd)
            elif kind == "collect_for_schedule":
                runner.handle_collect_for_schedule(cmd)
            elif kind == "run_items":
                runner.handle_run_items(cmd)
            elif kind == "log_report":
                runner.handle_log_report(cmd)
            elif kind == "teardown_session":
                runner.handle_teardown_session(cmd)
            elif kind == "shutdown":
                break
    except KeyboardInterrupt:
        # Parent coordinator handles SIGINT, reporting, and clean exit code 2.
        pass
    finally:
        if runner.cov_tracer is not None:
            runner.cov_tracer.stop()
        try:
            rfile.close()
            wfile.close()
            sock.close()
        except Exception:
            pass
