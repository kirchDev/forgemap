"""Compare every file under registry/src with the .crate whose checksum is in Cargo.lock."""
import hashlib, os, tarfile, tomllib
from pathlib import Path
R = Path(os.environ["CARGO_HOME"], "registry"); start = Path(os.environ["RUNNER_TEMP"], "round-start").stat().st_mtime
sums = {f"{p['name']}-{p['version']}": p["checksum"] for p in tomllib.loads(Path("Cargo.lock").read_text(encoding="utf-8"))["package"] if "checksum" in p}
packed = {f.name.removesuffix(".crate"): f for f in (R / "cache").rglob("*.crate")}
crates = files = restored = 0; wrong = []
for crate in sorted(d for i in (R / "src").iterdir() for d in i.iterdir()):
    data = packed[crate.name].read_bytes(); assert hashlib.sha256(data).hexdigest() == sums[crate.name], crate.name
    there = {p.relative_to(crate).as_posix(): p for p in crate.rglob("*") if p.is_file()}; mark = there.pop(".cargo-ok")
    with tarfile.open(packed[crate.name]) as t: want = {m.name.split("/", 1)[1]: t.extractfile(m).read() for m in t if m.isfile()}
    if set(want) - set(there) or any(there[n].read_bytes() != want[n] for n in want): wrong.append(crate.name)
    extra = sorted(set(there) - set(want)); crates += 1; files += len(want); restored += mark.stat().st_mtime < start
    if extra: print("extra", crate.name, extra[:5])
print(f"LAB crates {crates}, files {files}, restored {restored}, wrong {wrong}, in Cargo.lock {len(sums)}, packed {len(packed)}"); assert not wrong
