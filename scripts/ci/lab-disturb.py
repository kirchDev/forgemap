"""lab-disturb.py JOB delete|garbage|control, or --search PATH"""
import json, re, subprocess, sys
from pathlib import Path
MARK = "LABSTOERUNG"
if sys.argv[1] == "--search":
    root = Path(sys.argv[2]); files = [f for f in ([root] if root.is_file() else root.rglob("*")) if f.is_file()]
    found = [str(f) for f in files if MARK.encode() in f.read_bytes()]
    print(f"LAB searched {len(files)} files, {sum(f.stat().st_size for f in files)} bytes, mark found in {found}"); sys.exit(bool(found) or not files)
job, mode = sys.argv[1:]
action = Path(".github/actions/plan/action.yml").read_text(encoding="utf-8")
_, jobs, *groups, _ = re.findall(r"'([^']*)'", re.search(r"\n +exclude: >-\n((?: {10}.*\n)+)", action)[1])
entries = json.loads(jobs.format(*groups))[job]
if mode == "control":
    entries = [{"site": "apps/www/nuxt.config.ts", "delivery": "scripts/release/assets.py"}.get(job, "minisign.pub")]
files = [f for f in subprocess.check_output(["git", "ls-files", "-z"], text=True, encoding="utf-8").split("\0") if any(f.startswith(e) if e.endswith("/") else f == e for e in entries)]
hit = {e for e in entries for f in files if (f.startswith(e) if e.endswith("/") else f == e)}
assert hit == set(entries), set(entries) - hit
for f in files:
    path = Path(f)
    if mode == "garbage": path.write_bytes(f"{MARK} {f}\n".encode() + bytes(range(128, 256)) + b"{[<\n")
    else: path.unlink()
for directory in sorted({p for f in files for p in Path(f).parents if p.name}, key=lambda p: -len(p.parts)):
    if directory.is_dir() and not any(directory.iterdir()): directory.rmdir()
print(f"LAB {job} {mode}: {len(files)} files of {len(entries)} entries: {' '.join(sorted(entries))}")
