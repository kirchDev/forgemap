"""Transfer the generated files as a single stream. Publish only verified regular files."""
import hashlib
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def pack(root, archive):
    if not root.is_dir() or root.is_symlink() or any(
        p.is_symlink() or not (p.is_dir() or p.is_file()) for p in root.rglob("*")
    ):
        raise ValueError("Expected a site directory containing only regular files")
    subprocess.run(
        ["tar", "--sort=name", "--hard-dereference", "-I", "zstd -1 -T4 -q",
         "-cf", archive, "-C", root, "."], check=True,
    )
    return digest(archive)


def unpack(file, root, expected):
    if digest(file) != expected:
        raise ValueError("Site archive does not match the build")
    root.mkdir(parents=True)
    with subprocess.Popen(["zstd", "-dc", file], stdout=subprocess.PIPE) as stream:
        with tarfile.open(fileobj=stream.stdout, mode="r|") as archive:
            for entry in archive:
                if entry.isdir():
                    continue
                path = Path(entry.name)
                if not entry.isfile() or path.is_absolute() or ".." in path.parts:
                    raise ValueError(f"Unexpected site entry {entry.name}")
                target = root / path
                target.parent.mkdir(parents=True, exist_ok=True)
                with target.open("xb") as out:
                    shutil.copyfileobj(archive.extractfile(entry), out)
        while stream.stdout.read(1024 * 1024):
            pass
        if stream.wait() != 0:
            raise ValueError("Could not unpack the site")


if __name__ == "__main__":
    if sys.argv[1] == "pack":
        print(pack(Path(sys.argv[2]), Path(sys.argv[3])))
    elif sys.argv[1] == "unpack":
        unpack(Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4])
    else:
        raise SystemExit("Unknown site archive operation")
