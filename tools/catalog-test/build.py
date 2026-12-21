#!/usr/bin/env python3
"""A catalog of sidecars to test with (docs/adr/0035, layer 3).

    build.py <out> <minisign secret key>

Writes <out>/index.json from entries.json, with the SHA-256 of each file in
sidecars/<id>/, copies the files to <out>/<id>/ and signs the index with
minisign. A key made for the test, with no password:

    minisign -G -W -p test.pub -s test.key

then `tessela catalog add test <out> <the key in test.pub>`.
"""
import hashlib, json, shutil, subprocess, sys
from pathlib import Path

here = Path(__file__).resolve().parent
out, secret = Path(sys.argv[1]), sys.argv[2]
out.mkdir(parents=True, exist_ok=True)
entries = json.loads((here / "entries.json").read_text())
for e in entries:
    src = here / "sidecars" / e["id"]
    (out / e["id"]).mkdir(exist_ok=True)
    e["files"] = {}
    for f in sorted(src.iterdir()):
        # Not an editor's or a copy's leftovers (macOS writes ._ files).
        if f.name.startswith(".") or not f.is_file():
            continue
        e["files"][f.name] = hashlib.sha256(f.read_bytes()).hexdigest()
        shutil.copy(f, out / e["id"] / f.name)
(out / "index.json").write_text(json.dumps({"catalog": 1, "sidecars": entries}, ensure_ascii=False, indent=1) + "\n")
subprocess.run(["minisign", "-S", "-s", secret, "-m", str(out / "index.json"),
                "-t", "tessela test catalog"], check=True, stdin=subprocess.DEVNULL)
print(f"{out}: {len(entries)} sidecars")
