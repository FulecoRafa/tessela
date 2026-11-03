"""What a service does with the socket at its path. Standard library only.

    python3 sdk/python/test_marathon_service.py
"""

import os
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).parent
SERVICE = 'from marathon_service import Service; Service("s").run()'


def running_at(path: Path) -> bool:
    try:
        with socket.socket(socket.AF_UNIX) as probe:
            probe.connect(str(path))
        return True
    except OSError:
        return False


class Socket(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.path = Path(self.dir.name) / "s.sock"
        self.children = []

    def tearDown(self):
        for c in self.children:
            c.kill()
            c.wait()
            c.stderr.close()
        self.dir.cleanup()

    def start(self) -> subprocess.Popen:
        env = {**os.environ, "MARATHON_SERVICES_DIR": self.dir.name}
        child = subprocess.Popen(
            [sys.executable, "-c", SERVICE], cwd=HERE, env=env, stderr=subprocess.PIPE, text=True
        )
        self.children.append(child)
        return child

    def wait_until_serving(self, inode=None):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if running_at(self.path) and self.path.stat().st_ino != inode:
                return
            time.sleep(0.02)
        self.fail("it never served")

    def stop(self, child):
        child.send_signal(signal.SIGTERM)
        child.wait(10)

    def test_a_live_one_is_left_alone_and_the_second_says_why(self):
        self.start()
        self.wait_until_serving()
        before = self.path.stat().st_ino
        second = self.start()
        _, said = second.communicate(timeout=10)
        self.assertNotEqual(second.returncode, 0)
        self.assertIn("served by another process", said)
        self.assertEqual(self.path.stat().st_ino, before)
        self.assertTrue(running_at(self.path))

    def test_one_nobody_answers_on_is_replaced(self):
        with socket.socket(socket.AF_UNIX) as left:
            left.bind(str(self.path))
        self.start()
        self.wait_until_serving()

    def test_it_takes_its_own_away_when_it_ends(self):
        child = self.start()
        self.wait_until_serving()
        self.stop(child)
        self.assertFalse(self.path.exists())

    def test_it_does_not_take_away_one_that_replaced_it(self):
        child = self.start()
        self.wait_until_serving()
        self.path.unlink()
        with socket.socket(socket.AF_UNIX) as newer:
            newer.bind(str(self.path))
            self.stop(child)
            self.assertTrue(self.path.exists())


if __name__ == "__main__":
    unittest.main()
