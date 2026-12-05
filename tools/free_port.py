#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""A free TCP port for a test server on this machine, outside the system's ephemeral range.

A server that listens on 127.0.0.1 is reached by clients given ``localhost``, which try
``[::1]`` first. If the port were an ephemeral one, the system could hand that same port to a
client's socket on ``[::1]``: the connection then reaches itself (TCP simultaneous open) and
the client reads back its own TLS ClientHello (``SSL: UNEXPECTED_MESSAGE``) -- once in some
thousands of connections. A port below every ephemeral range (Linux 32768-60999, macOS and
Windows 49152-65535, or the range the system reports) that is free on 127.0.0.1 and on ::1
cannot be given to a client socket and is not served by anything else on either address.
"""

import errno
import random
import socket
import subprocess

LOW = 20000


def ephemeral_first() -> int:
    """The first port of the system's ephemeral range (32768 when it cannot be read)."""
    try:
        with open("/proc/sys/net/ipv4/ip_local_port_range") as f:
            return int(f.read().split()[0])
    except OSError:
        pass
    try:
        out = subprocess.run(["sysctl", "-n", "net.inet.ip.portrange.first"], capture_output=True, text=True)
        return int(out.stdout.strip())
    except (OSError, ValueError):
        return 32768


def free_on_both(port: int) -> bool:
    """Nothing listens on the port on 127.0.0.1, nor on ::1 where the system has IPv6."""
    held = []
    try:
        for family, host in ((socket.AF_INET, "127.0.0.1"), (socket.AF_INET6, "::1")):
            try:
                s = socket.socket(family)
            except OSError:
                continue  # no IPv6: nothing to collide with there
            held.append(s)
            try:
                s.bind((host, port))
            except OSError as e:
                if family == socket.AF_INET6 and e.errno == errno.EADDRNOTAVAIL:
                    continue  # ::1 not configured: nothing to collide with there
                return False
        return True
    finally:
        for s in held:
            s.close()


def free_port() -> int:
    top = min(ephemeral_first(), 32768)
    for _ in range(1000):
        p = random.randrange(LOW, top)
        if free_on_both(p):
            return p
    raise SystemExit(f"free_port: no free port in {LOW}-{top - 1}")


if __name__ == "__main__":
    print(free_port())
