# SPDX-License-Identifier: Apache-2.0
"""tools/spawn-server.py writes instance.json whole or not at all.

The test stops the writer in the middle of the file (json.dump is wrapped: it writes the first
half of the text, then looks at instance.json, then writes the rest), so the result does not
depend on timing: a script that writes the target path itself shows half a file there.
"""

import importlib.util
import json
import os
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("spawn_server", os.path.join(HERE, "spawn-server.py"))
spawn_server = importlib.util.module_from_spec(spec)
spec.loader.exec_module(spawn_server)


class Stop(Exception):
    pass


class InstanceJsonIsAtomic(unittest.TestCase):
    def test_reader_never_sees_part_of_instance_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            template, d = os.path.join(tmp, "template"), os.path.join(tmp, "run")
            os.mkdir(template)
            with open(os.path.join(template, "config.json"), "w") as f:
                json.dump({"listen": "x", "native_listen": "y"}, f)
            target = os.path.join(d, "instance.json")
            seen = []
            real_dump = json.dump

            def dump(value, f, *a, **k):
                if "listen" in value:  # config.json: not the file under test
                    return real_dump(value, f, *a, **k)
                text = json.dumps(value)
                f.write(text[: len(text) // 2])
                f.flush()
                # The reader's view of the target path, half way through the write.
                seen.append(open(target).read() if os.path.exists(target) else None)
                f.write(text[len(text) // 2 :])

            env = {"OLIVIADB_TEST_DIR": template, "OLIVIADB_SERVER_BIN": "/bin/true"}
            with mock.patch.dict(os.environ, env), mock.patch.object(json, "dump", dump), mock.patch.object(
                os, "execv", side_effect=Stop
            ), mock.patch.object(os, "chdir"), mock.patch.object(os, "dup2"), mock.patch.object(os, "open", return_value=3):
                with self.assertRaises(Stop):
                    spawn_server.main([d])
            self.assertEqual(len(seen), 1)
            self.assertIsNone(seen[0], f"a reader saw part of instance.json: {seen[0]!r}")
            with open(target) as f:
                info = json.load(f)
            self.assertEqual(sorted(info), ["ca", "native_addr", "url"])
            self.assertEqual(sorted(os.listdir(d)), ["config.json", "instance.json"], "a temporary file was left")


if __name__ == "__main__":
    unittest.main()
