"""Cross-implementation check: the Rust sealer against the independent Python
verifier (scripts/verify-sealed-snapshot.py). The index is initialised by the
real collector against an unreachable upstream, so it is empty and synthetic;
tests/sealed.rs covers multi-chunk content."""
import json
import os
import subprocess
import sqlite3
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BINARY = str(Path(os.environ.get("MNEME_TEST_BINARY", ROOT / "target/debug/mneme")).resolve())
VERIFY = str(ROOT / "scripts/verify-sealed-snapshot.py")

try:
    import cryptography  # noqa: F401
    HAVE_CRYPTO = True
except ImportError:
    HAVE_CRYPTO = False


def run(*args, check=True):
    return subprocess.run(args, capture_output=True, text=True, check=check)


@unittest.skipUnless(HAVE_CRYPTO and os.path.exists(BINARY), "needs cryptography and a built mneme")
class SealedSnapshotCrossCheck(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.db = os.path.join(self.dir, "index.sqlite")
        # An initialised, empty index: the collector creates the schema, then
        # waits on an upstream that does not exist.
        credential = Path(self.dir) / "credential.json"
        credential.write_text('{"password":"synthetic"}')
        collector = subprocess.Popen([BINARY, "--db", self.db, "collect", "--follow", "--url", "http://127.0.0.1:0",
                                      "--password-file", str(credential)],
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                try:
                    with sqlite3.connect("file:%s?mode=ro" % self.db, uri=True) as db:
                        if db.execute("SELECT connection FROM sources").fetchone():
                            break
                except sqlite3.OperationalError:
                    pass
                time.sleep(0.05)
        finally:
            collector.terminate()
            collector.wait(10)
        key = json.loads(run(BINARY, "snapshot", "keygen", "--out", os.path.join(self.dir, "id")).stdout)
        self.public = key["public_key"]
        self.identity = os.path.join(self.dir, "id")
        self.sealed = os.path.join(self.dir, "s.sealed")
        out = json.loads(run(BINARY, "--db", self.db, "snapshot", "create", "--out", self.sealed,
                             "--seal-to", self.public).stdout)
        self.assertEqual(out["schema"], "mneme.sealed-snapshot.v1")
        self.assertFalse(os.path.exists(self.sealed[:-len(".sealed")] + ".plain-partial"))

    def test_independent_verifier_accepts_and_matches_rust_drill(self):
        report = json.loads(run(sys.executable, VERIFY, self.sealed, "--identity-file", self.identity).stdout)
        self.assertTrue(report["ok"], report)
        drill = json.loads(run(BINARY, "snapshot", "drill", "--from", self.sealed,
                               "--identity-file", self.identity).stdout)
        self.assertTrue(drill["ok"])
        self.assertEqual(report["snapshot_sha256"], drill["snapshot"]["sha256"])
        self.assertEqual(report["counts"], drill["restored"]["counts"])

    def test_independent_verifier_rejects_tampering(self):
        data = bytearray(Path(self.sealed).read_bytes())
        data[-5] ^= 1
        bad = os.path.join(self.dir, "bad.sealed")
        Path(bad).write_bytes(bytes(data))
        result = run(sys.executable, VERIFY, bad, "--identity-file", self.identity, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("failed authentication", result.stdout)

    def test_sealed_restore_creates_a_working_index(self):
        target = os.path.join(self.dir, "restored", "index.sqlite")
        restored = json.loads(run(BINARY, "--db", target, "snapshot", "restore", "--from", self.sealed,
                                  "--identity-file", self.identity).stdout)
        self.assertEqual(restored["restored_to"], target)


if __name__ == "__main__":
    unittest.main()
