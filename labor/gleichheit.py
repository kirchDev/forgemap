"""Vergleicht zwei fertige Websites Byte fuer Byte. Build-ID und Zeitstempel zaehlen nicht, und Module heissen nach ihrem Inhalt statt nach dem Hash im Dateinamen."""
import base64, collections, gzip, hashlib, json, re
from pathlib import Path

ZEIT = re.compile(rb"\b1[78]\d{11}\b|\b20\d\d-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z")
MODUL = re.compile(rb"(?<=[/\"'`])[\w-]+(?:\.[\w-]+)?\.(?:js|css)\b")
# Was die Aenderung am Bau `checkout` ausmacht: der Name der Version und die Zeile, aus der er stammt.
NAME = ((b"refs:[{tag:`latest`}]", b"refs:[{tag:`v0.28.1`,label:`0.28.x`}]"), (b"v0.28.1", b"0.28.x"), (b"v0_28_1", b"0_28_x"))
# Content bildet je Dokument und je Sammlung eine Pruefsumme, in die auch der Pfad mit dem Namen der Version eingeht.
SUMME = re.compile(rb"((?:[\"'`]|-- )(?:v[\d.]+--)?)[\w-]{43}(?=[\"'`])")
KARTE = re.compile(rb"o_[0-9a-f]{16}\.png")


# duxt 0.31.0 schreibt die Weiterleitungen in wechselnder Reihenfolge ins Einstiegsmodul (kirchDev/duxt#744). Verglichen wird, wohin jede Adresse fuehrt.
REGELN = re.compile(rb'let ((?:[\w$]+=\{[^{}]*\},)+)[\w$]+=\{__proto__:null,((?:"[^"]*":\{__proto__:null,"":\[[\w$]+\]\},?)+)\}')


def regeln(m):
    werte = dict(re.findall(rb"([\w$]+)=(\{[^{}]*\})", m[1]))
    return b"let REGELN={" + b",".join(sorted(b'"%s":%s' % (weg, werte[v]) for weg, v in re.findall(rb'"([^"]*)":\{__proto__:null,"":\[([\w$]+)\]\}', m[2]))) + b"}"


def lesen(ordner, ersetzen=(), karten=False):
    """Pfad -> Inhalt, ohne Kennung und Zeit. `ersetzen` gleicht gewollte Unterschiede an, `karten` blendet die Namen der Bilder und die Pruefsummen der Dokumente aus."""
    kennung = json.loads((ordner / "_nuxt/builds/latest.json").read_text())["id"].encode()
    dateien = {}
    for d in ordner.rglob("*"):
        if not d.is_file():
            continue
        name, roh = str(d.relative_to(ordner)).replace(kennung.decode(), "ID"), d.read_bytes()
        if d.suffix == ".png":
            if karten and name.startswith("_og/"):
                continue
        else:
            if d.name == "sql_dump.txt":
                roh = gzip.decompress(base64.b64decode(roh))
            roh = ZEIT.sub(b"ZEIT", roh.replace(kennung, b"ID"))
            for alt, neu in ersetzen:
                roh = roh.replace(alt, neu)
            if d.suffix == ".js" and b"={redirect:" in roh:
                roh, zahl = REGELN.subn(regeln, roh)
                assert zahl == 1, (name, zahl)
            roh = SUMME.sub(rb"\1SUMME", KARTE.sub(b"KARTE", roh)) if karten else roh
        for alt, neu in ersetzen:
            name = name.replace(alt.decode(), neu.decode())
        if karten and name == "_nuxt/builds/meta/ID.json":  # Die Liste der Seiten ist nach den Adressen sortiert.
            roh = b"\n".join(sorted(re.findall(rb'"[^"]*"', roh)))
        dateien[name] = roh
    return dateien


def benennen(dateien):
    """Gibt jedem Modul einen Namen aus seinem Inhalt und denen seiner Verweise. Liefert Seiten und Module getrennt."""
    module = {Path(n).name.encode(): n for n in dateien if re.fullmatch(r"_nuxt/[^/]+\.(?:js|css)", n)}
    namen, klassen = {m: b"MODUL" for m in module}, 0
    while True:
        setzen = lambda roh: MODUL.sub(lambda t: namen.get(t[0], t[0]), roh)
        neu = {m: hashlib.sha256(setzen(dateien[n])).hexdigest()[:16].encode() for m, n in module.items()}
        zahl = len(set(neu.values()))
        namen = neu
        if zahl == klassen:
            break
        klassen = zahl
    setzen = lambda roh: MODUL.sub(lambda t: namen.get(t[0], t[0]), roh)
    rest = {n: (setzen(b) if not n.endswith(".png") else b) for n, b in dateien.items() if n not in module.values()}
    return rest, collections.Counter(namen.values()), {namen[m]: setzen(dateien[n]) for m, n in module.items()}


def stelle(a, b):
    i = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
    return f"bei {i} von {len(a)}/{len(b)}: {a[max(0, i - 70):i + 90]!r} | {b[max(0, i - 70):i + 90]!r}"


def vergleichen(titel, links, rechts, beispiele=4, **wie):
    """Druckt eine Zeile je Ergebnis und liefert, ob alles gleich ist."""
    (a, ma, ia), (b, mb, ib) = benennen(lesen(links, **wie)), benennen(lesen(rechts, **wie))
    nur_a, nur_b, anders = sorted(a.keys() - b.keys()), sorted(b.keys() - a.keys()), sorted(n for n in a.keys() & b.keys() if a[n] != b[n])
    la, lb = ma - mb, mb - ma
    gleich = not (nur_a or nur_b or anders or la or lb)
    print("VERGLEICH", titel, json.dumps({"gleich": gleich, "dateien": [len(a), len(b)], "module": [sum(ma.values()), sum(mb.values())], "nur links": nur_a[:6], "nur rechts": nur_b[:6], "anders": len(anders),
          "arten": dict(collections.Counter(Path(n).suffix for n in anders)), "module nur links": sum(la.values()), "module nur rechts": sum(lb.values())}), flush=True)
    for n in anders[:beispiele]:
        print("  STELLE", n, stelle(a[n], b[n]), flush=True)
    for x, y in list(zip(sorted(la, key=lambda k: len(ia[k])), sorted(lb, key=lambda k: len(ib[k]))))[:beispiele]:
        print("  MODUL", stelle(ia[x], ib[y]), flush=True)
    return gleich


if __name__ == "__main__":
    import sys
    wie = {"ersetzen": NAME, "karten": True} if "--name" in sys.argv else {}
    sys.exit(not vergleichen("links gegen rechts", Path(sys.argv[1]), Path(sys.argv[2]), **wie))
