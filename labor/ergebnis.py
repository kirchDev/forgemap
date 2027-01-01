"""ergebnis.py ORDNER|DATEI.csv   sammelt die Messwerte aller Bauten, prueft sie auf Vollstaendigkeit und rechnet sie aus.

ORDNER enthaelt je Job ein Protokoll mit ERGEBNIS-Zeilen. Die Ausgabe enthaelt alle Werte als CSV. Aus dieser CSV laesst sich dieselbe Auswertung wiederholen.
A = heute mit duxt 0.31.0, B = neues duxt und zwei Threads. Jede Variante baut je Runner zweimal, in gespiegelter Folge. Ein Paar ist das Mittel je Runner.
p90 = Wert auf Rang ceil(0,9 n). Rot bei fehlenden oder doppelten Bauten, bei einer roten Seitenpruefung und bei falscher Kartenzahl.
Aus einem ORDNER kommt dazu die Negativkontrolle `haengt`. Sie zaehlt nicht als Bau und muss genau einmal gruen sein."""
import csv, io, json, math, re, statistics, sys
from collections import Counter
from pathlib import Path

FELDER = "aufgabe runner platz variante quelle sekunden rendern cpu rss_mb routen karten_vorher karten_neu pruefung prozessor".split()
SOLL = {**{("klein", r, p): 1 for r in range(8) for p in range(4)}, **{("teil", r, p): 1 for r in range(8) for p in range(4)}, **{("voll", r, p): 1 for r in range(4) for p in range(4)}, ("satz", -1, -1): 1, ("gleich", -1, -1): 3}
GRUPPEN = {"klein": "checkout", "teil": "releases in vier Teilen", "voll": "releases ungeteilt"}


def lesen(ort):
    if ort.is_file():
        for z in csv.DictReader(io.StringIO("\n".join(re.findall(r"CSV (.*)", ort.read_text(encoding="utf-8"))) or ort.read_text(encoding="utf-8"))):
            yield {**z, **{f: int(z[f]) for f in ("runner", "platz", "rss_mb", "routen", "karten_vorher", "karten_neu", "pruefung")}, **{f: float(z[f]) for f in ("sekunden", "rendern", "cpu")}}
        return
    for datei in sorted(p for p in ort.rglob("*") if p.is_file()):
        text = datei.read_text(encoding="utf-8", errors="replace")
        cpu = re.search(r"Model name:\s*(.+)", text)
        for z in re.findall(r"ERGEBNIS (\{.*\})", text):
            yield {"runner": -1, "platz": -1, "prozessor": cpu[1].strip().replace(",", " ") if cpu else "", **json.loads(z)}


p90 = lambda w: sorted(w)[math.ceil(0.9 * len(w)) - 1]
dreier = lambda w: f"{statistics.median(w):5.1f} / {p90(w):5.1f} / {max(w):5.1f}"
zeilen = sorted(lesen(Path(sys.argv[1])), key=lambda z: (z["aufgabe"], z["runner"], z["platz"], z["variante"]))
aus = io.StringIO()
w = csv.DictWriter(aus, FELDER, extrasaction="ignore", lineterminator="\n")
w.writeheader()
w.writerows(zeilen)
for z in aus.getvalue().splitlines():
    print("CSV", z)

ist = Counter((z["aufgabe"], z["runner"], z["platz"]) for z in zeilen)
fehler = [f"{k}: {ist[k]} statt {SOLL.get(k, 0)} Bauten" for k in sorted({*ist, *SOLL}) if ist[k] != SOLL.get(k, 0)]
fehler += [f"{z['aufgabe']} {z['runner']}.{z['platz']} {z['variante']}: Seitenpruefung rot" for z in zeilen if z["pruefung"]]
# Ausser beim ersten Zeichnen liegt der Kartensatz bereit, und die Website selbst zeichnet dann keine Karte neu.
fehler += [f"{z['aufgabe']} {z['runner']}.{z['platz']} {z['variante']}: {z['karten_vorher']} Karten vorher, {z['karten_neu']} neu" for z in zeilen
           if z["aufgabe"] != "satz" and (not z["karten_vorher"] or z["quelle"] != "checkout" and z["karten_neu"])]
print(f"\n{'':24}Var   n  generate Median / p90 / max   CPU s  RSS MiB  neue Karten")
for aufgabe, titel in GRUPPEN.items():
    for v in "AB":
        if g := [z for z in zeilen if z["aufgabe"] == aufgabe and z["variante"] == v]:
            print(f"{titel:24}{v:>3} {len(g):>3}  {dreier([z['sekunden'] for z in g]):>27}  {statistics.median(z['cpu'] for z in g):6.1f}  {statistics.median(z['rss_mb'] for z in g):7.0f}  {sorted({z['karten_neu'] for z in g})}")
print("\nPaare je Runner, negativ = rechts schneller")
for aufgabe, links, rechts in (("klein", "A", "B"), ("teil", "A", "B"), ("voll", "A", "B")):
    d = []
    for r in sorted({z["runner"] for z in zeilen if z["aufgabe"] == aufgabe}):
        m = {v: [z["sekunden"] for z in zeilen if (z["aufgabe"], z["runner"], z["variante"]) == (aufgabe, r, v)] for v in (links, rechts)}
        if all(len(x) == 2 for x in m.values()):
            d.append(statistics.mean(m[rechts]) - statistics.mean(m[links]))
    if d:
        print(f"{GRUPPEN[aufgabe]:24}{links} -> {rechts}  schneller {sum(x < 0 for x in d)}/{len(d)}  Median {statistics.median(d):+.2f} s, von {min(d):+.2f} bis {max(d):+.2f}  {[round(x, 1) for x in d]}")
for z in zeilen:
    if z["aufgabe"] in ("satz", "gleich"):
        print(f"{z['aufgabe']} {z['variante']}, {z['quelle']}: {z['sekunden']} s, {z['karten_vorher']} Karten vorher, {z['karten_neu']} neu, {z['routen']} Seiten")
if Path(sys.argv[1]).is_dir():
    texte = [p.read_text(encoding="utf-8", errors="replace") for p in sorted(Path(sys.argv[1]).rglob("*")) if p.is_file()]
    haengt = [json.loads(z) for text in texte for z in re.findall(r"HAENGT (\{.*\})", text)]
    if [h["gruen"] for h in haengt] != [True]:
        fehler.append(f"haengt: genau ein gruenes Ergebnis erwartet, gefunden {haengt}")
    for text in texte:
        for z in re.findall(r"(?:PAKET|INTEGRITAET|DUXT im Baum|HAENGT) .*", text):
            print(z)
        if "SEITEN alt gegen neu" in text:
            print("\n" + text[text.index("SEITEN alt gegen neu"):].strip())
print(f"\n{len(zeilen)} Bauten,", "ALLES VOLLSTAENDIG UND GRUEN" if not fehler else "FEHLER:\n" + "\n".join(fehler))
sys.exit(bool(fehler))
