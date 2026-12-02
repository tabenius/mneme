#!/usr/bin/env python3
"""Independent verifier for mneme.sealed-snapshot.v1.

A second implementation that shares no code with Mneme: Python's
`cryptography` for X25519/HKDF/AES-GCM and the standard library's sqlite3. It
decrypts a sealed snapshot with an identity file and requires that:
- every chunk authenticates (header bound, order and end fixed);
- the plaintext hashes to the sealed manifest's sha256;
- SQLite `integrity_check` is ok and `user_version` matches the manifest;
- the session, message and tool-run counts match the manifest.

It prints one JSON report, never transcript text, and exits non-zero on any
failure. The plaintext is kept only with --keep PATH (created 0600, never
overwritten); otherwise it lives in a private temp dir that is removed.

Usage: verify-sealed-snapshot.py SEALED --identity-file KEY [--keep PATH]
"""
import argparse
import base64
import hashlib
import json
import os
import shutil
import sqlite3
import stat
import sys
import tempfile

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

SCHEMA = "mneme.sealed-snapshot.v1"
SUITE = "X25519-HKDF-SHA256-AES256GCM-STREAM64K"
CHUNK, TAG = 65536, 16


def b64u(text):
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def fail(message):
    print(json.dumps({"schema": "mneme.sealed-snapshot.independent-verify.v1", "ok": False, "error": message}))
    sys.exit(1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("sealed")
    ap.add_argument("--identity-file", required=True)
    ap.add_argument("--keep")
    a = ap.parse_args()

    st = os.stat(a.identity_file)
    if not stat.S_ISREG(st.st_mode) or st.st_mode & 0o077:
        fail("identity file must be a regular owner-only file")
    with open(a.identity_file) as handle:
        secret = X25519PrivateKey.from_private_bytes(b64u(handle.read().strip()))
    public = secret.public_key().public_bytes_raw()

    sealed_hash = hashlib.sha256()
    with open(a.sealed, "rb") as f:
        line = f.readline(64 * 1024)
        if not line.endswith(b"\n"):
            fail("missing or oversized header")
        sealed_hash.update(line)
        header = json.loads(line)
        if header.get("schema") != SCHEMA or header.get("suite") != SUITE or header.get("chunk_size") != CHUNK:
            fail("not a %s file with a known suite" % SCHEMA)
        if header.get("recipient") != hashlib.sha256(public).hexdigest():
            fail("sealed to a different key")
        epk = b64u(header["epk"])
        prefix = b64u(header["nonce_prefix"])
        shared = secret.exchange(X25519PublicKey.from_public_bytes(epk))
        key = HKDF(algorithm=hashes.SHA256(), length=32, salt=epk + public, info=SCHEMA.encode()).derive(shared)
        aead, aad = AESGCM(key), hashlib.sha256(line).digest()

        scratch = tempfile.mkdtemp(prefix="mneme-ivfy-")
        try:
            plain_path = a.keep or os.path.join(scratch, "snapshot.sqlite")
            fd = os.open(plain_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            plain_hash, counter = hashlib.sha256(), 0
            with os.fdopen(fd, "wb") as out:
                chunk = f.read(CHUNK + TAG)
                while True:
                    if len(chunk) < TAG:
                        fail("sealed snapshot truncated")
                    sealed_hash.update(chunk)
                    following = f.read(CHUNK + TAG) if len(chunk) == CHUNK + TAG else b""
                    last = not following
                    nonce = prefix + counter.to_bytes(4, "big") + (b"\x01" if last else b"\x00")
                    try:
                        data = aead.decrypt(nonce, chunk, aad)
                    except Exception:  # noqa: BLE001 -- InvalidTag: altered, reordered, truncated
                        fail("chunk %d failed authentication" % counter)
                    plain_hash.update(data)
                    out.write(data)
                    if last:
                        break
                    counter, chunk = counter + 1, following
            manifest = header["snapshot"]
            if plain_hash.hexdigest() != manifest.get("sha256"):
                fail("plaintext digest does not match the sealed manifest")
            db = sqlite3.connect("file:%s?mode=ro" % plain_path, uri=True)
            try:
                integrity = db.execute("PRAGMA integrity_check").fetchone()[0]
                version = db.execute("PRAGMA user_version").fetchone()[0]
                counts = {
                    "sessions": db.execute("SELECT count(*) FROM sessions WHERE deleted=0").fetchone()[0],
                    "messages": db.execute("SELECT count(*) FROM messages").fetchone()[0],
                    "tool_runs": db.execute("SELECT count(*) FROM tool_runs").fetchone()[0],
                }
            finally:
                db.close()
            problems = []
            if integrity != "ok":
                problems.append("integrity_check: %s" % integrity)
            if version != manifest.get("index_user_version"):
                problems.append("user_version %s != %s" % (version, manifest.get("index_user_version")))
            for name, value in counts.items():
                if value != manifest.get("counts", {}).get(name):
                    problems.append("%s count %s != %s" % (name, value, manifest.get("counts", {}).get(name)))
            report = {
                "schema": "mneme.sealed-snapshot.independent-verify.v1",
                "ok": not problems,
                "verifier": "python-cryptography+sqlite3",
                "sealed_sha256": sealed_hash.hexdigest(),
                "snapshot_sha256": plain_hash.hexdigest(),
                "chunks": counter + 1,
                "counts": counts,
                "problems": problems,
                "kept": a.keep,
            }
            print(json.dumps(report))
            sys.exit(0 if report["ok"] else 1)
        finally:
            shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    main()
