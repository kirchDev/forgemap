#!/usr/bin/env python3
"""lockfile_klein.py ORDNER VERSION   hebt @kirchdev/duxt in ORDNER/package.json und ORDNER/pnpm-lock.yaml, ohne ein anderes Paket anzufassen.

Bricht ab, wenn die neue Version andere Abhaengigkeiten hat: dann muss pnpm die Lockfile selbst berechnen. Danach mit `pnpm install --frozen-lockfile` pruefen."""
import json, re, sys, urllib.request
from pathlib import Path
ordner, neu = Path(sys.argv[1]), sys.argv[2]; P, L = ordner / "package.json", ordner / "pnpm-lock.yaml"; paket, lock = P.read_text(), L.read_text()
alt = re.search(r"  '@kirchdev/duxt@(\d+\.\d+\.\d+)':\n", lock)[1]
def npm(v): return json.load(urllib.request.urlopen(f"https://registry.npmjs.org/@kirchdev/duxt/{v}", timeout=20))
a, b = npm(alt), npm(neu)
for feld in ("dependencies", "peerDependencies", "peerDependenciesMeta", "optionalDependencies", "bundleDependencies", "engines", "bin", "os", "cpu", "libc", "deprecated"):
    if a.get(feld) != b.get(feld): sys.exit(f"{feld} von {alt} und {neu} sind verschieden, bitte pnpm rechnen lassen: {a.get(feld)} | {b.get(feld)}")
for text, von, zu, zahl in (("p", f'"@kirchdev/duxt": "^{alt}"', f'"@kirchdev/duxt": "^{neu}"', 1), ("l", f"        specifier: ^{alt}\n        version: {alt}(", f"        specifier: ^{neu}\n        version: {neu}(", 1),
                            ("l", f"  '@kirchdev/duxt@{alt}':\n    resolution: {{integrity: {a['dist']['integrity']}}}", f"  '@kirchdev/duxt@{neu}':\n    resolution: {{integrity: {b['dist']['integrity']}}}", 1), ("l", f"  '@kirchdev/duxt@{alt}(", f"  '@kirchdev/duxt@{neu}(", 1)):
    ziel = paket if text == "p" else lock
    if ziel.count(von) != zahl: sys.exit(f"{ziel.count(von)}-mal statt {zahl}-mal gefunden: {von[:90]}")
    ziel = ziel.replace(von, zu); paket, lock = (ziel, lock) if text == "p" else (paket, ziel)
if f"duxt@{alt}" in lock.replace(f"duxt@{neu}", ""): sys.exit("alte Version steht noch in der Lockfile")
P.write_text(paket); L.write_text(lock); print(f"{alt} -> {neu}, Herkunftsnachweis auf npm: {'ja' if b['dist'].get('attestations') else 'NEIN'}, veroeffentlicht mit {b.get('_npmVersion')}")
