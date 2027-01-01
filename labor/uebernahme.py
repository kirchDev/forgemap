"""uebernahme.py paket | satz | gleich | haengt | klein N | teil N | voll N   Labor fuer den Wechsel auf das neue duxt. Liest Caches nur, veroeffentlicht nichts.

A = heutiger Stand mit duxt 0.31.0. B = derselbe Stand mit dem neuen duxt und zwei Render-Threads. Jeder Bau beginnt ohne Zwischenstaende, wie in der CI.
haengt = B mit einer Seite, die auf etwas wartet, das nie kommt. Der Bau muss 60 bis 180 s nach ihrem Beginn von selbst rot enden und sie nennen."""
import base64, hashlib, json, os, re, shutil, signal, subprocess, sys, tarfile, threading, time
from pathlib import Path

STAND = "334d5b0a1ecbf69ad4e06832f1693e455bab1784"  # dev
DUXT = os.environ["DUXT"]  # ein Commit aus kirchDev/duxt oder eine veroeffentlichte Version
VERSION = re.fullmatch(r"\d+\.\d+\.\d+(-[\w.-]+)?", DUXT) is not None  # eine Version kommt ueber die Lockfile von npm, genau wie spaeter in der PR
HIER = Path(__file__).resolve().parent
TEMP = Path(os.environ["RUNNER_TEMP"])
PAKET, SAETZE = TEMP / "paket/duxt.tar", {"alt": TEMP / "satz-alt", "neu": TEMP / "satz-neu"}
CACHE = Path("apps/www/node_modules/.cache/nuxt-seo/og-image")
HOECHSTENS = 180  # Sekunden vom Beginn der haengenden Seite bis zum Ende des Baus. Der Patch zaehlt gut 60 s ab der letzten Arbeit des Threads.


def sh(*befehl, **mehr):
    return subprocess.run(befehl, check=True, text=True, **mehr)


def packen():
    """Legt das Paket einmal fuer alle Jobs an, mit genau den Dateien, die duxt veroeffentlicht."""
    quelle = TEMP / "duxt"
    if VERSION:
        sh("npm", "pack", "--silent", f"@kirchdev/duxt@{DUXT}", "--pack-destination", str(TEMP))
        print("INTEGRITAET sha512-" + base64.b64encode(hashlib.sha512(next(TEMP.glob("kirchdev-duxt-*.tgz")).read_bytes()).digest()).decode(), flush=True)
        quelle.mkdir()
        sh("tar", "-xzf", str(next(TEMP.glob("kirchdev-duxt-*.tgz"))), "-C", str(quelle), "--strip-components=1")
    else:
        klon = TEMP / "klon"
        klon.mkdir()
        sh("curl", "-fsSL", "--retry", "3", "--max-time", "60", "-o", str(TEMP / "duxt.tgz"), f"https://codeload.github.com/kirchDev/duxt/tar.gz/{DUXT}")
        sh("tar", "-xzf", str(TEMP / "duxt.tgz"), "-C", str(klon), "--strip-components=1", "--wildcards", "*/packages/duxt/*")
        paket = klon / "packages/duxt"
        quelle.mkdir()
        for name in ["package.json", *json.loads((paket / "package.json").read_text())["files"]]:
            (shutil.copytree if (paket / name).is_dir() else shutil.copy2)(paket / name, quelle / name)
    PAKET.parent.mkdir()
    with tarfile.open(PAKET, "w") as t:
        for d in sorted(quelle.rglob("*")):
            if d.is_file():
                t.add(d, d.relative_to(quelle), filter=lambda i: (setattr(i, "mtime", 0), setattr(i, "uid", 0), setattr(i, "gid", 0), setattr(i, "uname", ""), setattr(i, "gname", ""), i)[-1])
    print("PAKET", DUXT, hashlib.sha256(PAKET.read_bytes()).hexdigest(), flush=True)


def einrichten(name, commit, neu):
    """Ein eigener Arbeitsbaum je Variante, damit sich die Pakete nicht mischen."""
    ort = TEMP / name
    sh("git", "worktree", "add", "--quiet", "--detach", str(ort), commit)
    if neu and VERSION:
        sh(sys.executable, str(HIER / "lockfile_klein.py"), "apps/www", DUXT, cwd=ort)
        sh("git", "diff", "--stat", cwd=ort)
    sh("pnpm", "install", "--frozen-lockfile", "--silent", cwd=ort / "apps/www")
    if neu and not VERSION:
        ziel = (ort / "apps/www/node_modules/@kirchdev/duxt").resolve()
        alt = json.loads((ziel / "package.json").read_text())
        shutil.rmtree(ziel)
        ziel.mkdir()
        with tarfile.open(PAKET) as t:
            t.extractall(ziel, filter="data")
        frisch = json.loads((ziel / "package.json").read_text())
        assert all(alt.get(f) == frisch.get(f) for f in ("dependencies", "peerDependencies", "engines")), "andere Abhaengigkeiten"
    return ort


def bau(ort, quelle, satz, threads=None, ablegen=None):
    www = ort / "apps/www"
    for ordner in (".nuxt", ".output", ".data", "node_modules/.cache"):
        shutil.rmtree(www / ordner, ignore_errors=True)
    if satz:
        shutil.copytree(SAETZE[satz], ort / CACHE)
    vorher = {k.name for k in (ort / CACHE).glob("*.png")}
    umgebung = {**os.environ, "DOCS_SOURCE": quelle, "FORGEMAP_OG_CACHE": "true", "LINE": "v0.28", **({"DUXT_PRERENDER_WORKERS": str(threads)} if threads else {})}
    with open(TEMP / "bau.log", "w+") as log:
        start = time.monotonic()
        kind = subprocess.Popen(["pnpm", "generate"], cwd=www, env=umgebung, stdout=log, stderr=subprocess.STDOUT, text=True)
        _, ende, nutzung = os.wait4(kind.pid, 0)
        dauer = time.monotonic() - start
        log.seek(0)
        text = log.read()
    if ende:
        sys.exit(text[-6000:])
    pruefung = subprocess.run([sys.executable, "scripts/ci/site-check.py", quelle], cwd=ort, capture_output=True, text=True)
    m = re.search(r"Prerendered (\d+) routes in (?:(\d+)m )?([\d.]+)s", text)
    if ablegen:
        shutil.copytree(www / ".output/public", ablegen)
    return {"sekunden": round(dauer, 2), "cpu": round(nutzung.ru_utime + nutzung.ru_stime, 1), "rss_mb": nutzung.ru_maxrss // 1024, "routen": int(m[1]) if m else None, "rendern": int(m[2] or 0) * 60 + float(m[3]) if m else None,
            "karten_vorher": len(vorher), "karten_neu": len({k.name for k in (ort / CACHE).glob("*.png")} - vorher), "pruefung": pruefung.returncode, "meldung": (pruefung.stdout.strip().splitlines() or [""])[-1]}


def zeigen(**mehr):
    print("ERGEBNIS", json.dumps(mehr), flush=True)


aufgabe = sys.argv[1]
if aufgabe == "paket":
    packen()
elif aufgabe == "satz":
    neu = einrichten("neu", STAND, True)
    zeigen(aufgabe="satz", variante="B", quelle="releases", **bau(neu, "releases", None, 2, TEMP / "ausgabe-neu"))
    shutil.copytree(neu / CACHE, SAETZE["neu"])
elif aufgabe == "gleich":
    alt, neu = einrichten("alt", STAND, False), einrichten("neu", STAND, True)
    print("DUXT im Baum", json.loads((neu / "apps/www/node_modules/@kirchdev/duxt/package.json").read_text())["version"], flush=True)
    zeigen(aufgabe="gleich", variante="A", quelle="releases", **bau(alt, "releases", "alt", None, TEMP / "ausgabe-alt"))
    zeigen(aufgabe="gleich", variante="B ohne Threads", quelle="releases 1/4", **bau(neu, "releases 1/4", "neu"))
    zeigen(aufgabe="gleich", variante="B", quelle="checkout", **bau(neu, "checkout", "neu", 2))
    print("SEITEN alt gegen neu", flush=True)
    enden = [subprocess.run([*befehl, str(TEMP / "ausgabe-alt"), str(TEMP / "ausgabe-neu")]).returncode
             for befehl in ([sys.executable, str(HIER / "vergleich.py")], ["node", str(HIER / "karten.mjs")], [sys.executable, str(HIER / "nebendateien.py")])]
    sys.exit(any(enden))
elif aufgabe == "haengt":
    neu, seite = einrichten("neu", STAND, True), "/getting-started/installation"
    shutil.copy(HIER / "lab-block.server.ts", neu / "apps/www/app/plugins")
    shutil.copytree(SAETZE["neu"], neu / CACHE)
    start, beginn, gemeldet, wecker = time.monotonic(), None, None, None
    kind = subprocess.Popen(["pnpm", "generate"], cwd=neu / "apps/www", text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True,
                            env={**os.environ, "DOCS_SOURCE": "checkout", "FORGEMAP_OG_CACHE": "true", "DUXT_PRERENDER_WORKERS": "2", "LAB_BLOCK": seite})
    for z in kind.stdout:
        jetzt = time.monotonic() - start
        print(f"{jetzt:6.1f} {z}", end="", flush=True)
        if z.startswith("LAB ") and z.rstrip().endswith(f"{seite} starts"):
            beginn = jetzt
            # Endet der Bau nicht von selbst, beendet ihn dieser Wecker. Der Code ist dann negativ und der Job rot.
            wecker = threading.Timer(HOECHSTENS, lambda: os.killpg(kind.pid, signal.SIGKILL))
            wecker.start()
        if f"it waited for something that never came) while it rendered {seite}" in z:
            gemeldet = gemeldet or jetzt
    ende = kind.wait()
    if wecker:
        wecker.cancel()
    gruen = ende > 0 and None not in (beginn, gemeldet) and 60 < gemeldet - beginn < HOECHSTENS
    print("HAENGT", json.dumps({"code": ende, "beginn": beginn, "gemeldet": gemeldet, "dauer": time.monotonic() - start, "gruen": gruen}), flush=True)
    sys.exit(not gruen)
else:
    nummer = int(sys.argv[2])
    quelle = {"klein": "checkout", "teil": f"releases {nummer % 4 + 1}/4", "voll": "releases"}[aufgabe]
    orte = {"A": einrichten("alt", STAND, False), "B": einrichten("neu", STAND, True)}
    namen = list(orte)
    folge = namen[nummer % len(namen):] + namen[:nummer % len(namen)]
    for platz, name in enumerate(folge + folge[::-1]):
        zeigen(aufgabe=aufgabe, runner=nummer, platz=platz, variante=name, quelle=quelle, **bau(orte[name], quelle, "alt" if name == "A" else "neu", None if name == "A" else 2))
