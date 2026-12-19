#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Start a second OliviaDB server of the test server's kind, in a directory of its own, so a test
can stop it and start it again (the same directory, the same ports, the same data).

    spawn-server.py DIR [--max-frame N]

Needs what tools/test-server.sh exports when it started a server from a core build:
OLIVIADB_TEST_DIR (the first server's configuration, certificate and schema) and
OLIVIADB_SERVER_BIN. The first call for a DIR copies those, picks two free ports (HTTPS and the
native protocol over TLS, same certificate and keys as the first server) and writes
DIR/instance.json ({"url", "native_addr", "ca"}) whole or not at all (it is written to a file of
the same directory and renamed, so a test that sees the file sees all of it); every call then becomes the server (exec: the
process id of this command is the server's). The server's log is DIR/server.log. DL/I is left out.
Exit 2 when the test server was not started from a core build (an image or a URL was given).
"""

import json
import os
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from free_port import free_port


def write_json_atomic(path: str, value: object) -> None:
    """Writes `value` as JSON to `path` so that no reader sees a part of it: the text goes to a
    temporary file of the same directory (the same file system), which then replaces `path`."""
    tmp = f"{path}.{os.getpid()}.tmp"
    try:
        with open(tmp, "w") as f:
            json.dump(value, f)
        os.replace(tmp, path)
    except BaseException:
        if os.path.exists(tmp):
            os.remove(tmp)
        raise


def main(argv: list[str]) -> int:
    if not argv or argv[0].startswith("-"):
        print(__doc__, file=sys.stderr)
        return 2
    d = os.path.abspath(argv[0])
    max_frame = int(argv[argv.index("--max-frame") + 1]) if "--max-frame" in argv else None
    template, binary = os.environ.get("OLIVIADB_TEST_DIR"), os.environ.get("OLIVIADB_SERVER_BIN")
    if not template or not binary or not os.path.exists(os.path.join(template, "config.json")):
        print("spawn-server: the test server was not started from a core build", file=sys.stderr)
        return 2
    os.makedirs(d, exist_ok=True)
    cfg_path = os.path.join(d, "config.json")
    if not os.path.exists(cfg_path):
        for name in os.listdir(template):
            src = os.path.join(template, name)
            if os.path.isfile(src) and name not in ("config.json", "server.log"):
                shutil.copy(src, os.path.join(d, name))
        with open(os.path.join(template, "config.json")) as f:
            cfg = json.load(f)
        port, nport = free_port(), free_port()
        while nport == port:
            nport = free_port()
        cfg["listen"], cfg["native_listen"] = f"127.0.0.1:{port}", f"127.0.0.1:{nport}"
        cfg.pop("dli", None)
        if max_frame is not None:
            cfg["native_limits"] = {"max_frame": max_frame}
        with open(cfg_path, "w") as f:
            json.dump(cfg, f)
        write_json_atomic(
            os.path.join(d, "instance.json"),
            {
                "url": f"https://localhost:{port}",
                "native_addr": f"localhost:{nport}",
                "ca": os.path.join(d, os.path.basename(os.environ.get("OLIVIADB_CA_FILE") or "ca.pem")),
            },
        )
    os.chdir(d)
    log = os.open("server.log", os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
    os.dup2(log, 2)
    os.execv(binary, [binary, "--config", "config.json"])


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
