# SPDX-License-Identifier: Apache-2.0
"""tools/free_port.py: the test server's port cannot be a client's ephemeral port."""

import socket
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import free_port


class FreePort(unittest.TestCase):
    def test_below_the_ephemeral_range_and_free_on_both_loopbacks(self):
        first = free_port.ephemeral_first()
        for _ in range(50):
            p = free_port.free_port()
            self.assertGreaterEqual(p, free_port.LOW)
            self.assertLess(p, min(first, 32768))
            # A listener on 127.0.0.1 can take it, and nothing answers on [::1].
            with socket.create_server(("127.0.0.1", p)):
                pass
            if socket.has_ipv6:
                s = socket.socket(socket.AF_INET6)
                try:
                    with self.assertRaises(OSError):
                        s.connect(("::1", p))
                finally:
                    s.close()

    def test_a_port_held_on_ipv6_loopback_is_not_given(self):
        if not socket.has_ipv6:
            self.skipTest("no IPv6")
        with socket.create_server(("::1", 0), family=socket.AF_INET6) as ls:
            self.assertFalse(free_port.free_on_both(ls.getsockname()[1]))


if __name__ == "__main__":
    unittest.main()
