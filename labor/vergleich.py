#!/usr/bin/env python3
"""vergleich.py ALT NEU   vergleicht zwei fertige Websites desselben Baums: Dateiliste ohne Hashnamen, Weiterleitungen, sichtbarer Text, Titel, Kartenlinks, Codefarben, Karten. Liest nur."""
import collections, hashlib, html, re, sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path
A, B = Path(sys.argv[1]), Path(sys.argv[2])
def namen(w): return {str(p.relative_to(w)) for p in w.rglob("*") if p.is_file()}
def ohne(n): return {x for x in n if not x.startswith("_nuxt/")}
weg = re.compile(r"<(script|style|template)\b.*?</\1>", re.S); tag = re.compile(r"<[^>]+>")
def seite(p):
    t = p.read_text(encoding="utf-8", errors="replace"); k = re.sub(r"<!--.*?-->", "", t, flags=re.S)
    text = re.sub(r"(Powered by duxt v)[\d.]+", r"\1X", " ".join(html.unescape(tag.sub(" ", weg.sub(" ", k))).split()))
    titel = re.search(r"<title>(.*?)</title>", t, re.S); karte = re.findall(r'property="og:image" content="([^"]+)"', t); links = sorted(set(re.findall(r'<a [^>]*href="([^"]+)"', k)))
    farben = re.findall(r'class="[^"]*shiki[^"]*"', t); stil = sorted(set(re.findall(r'style="(--shiki[^"]*)"', t)))
    return text, titel and titel[1], karte, links, len(farben), stil, re.findall(r'<(h[1-6])[^>]*id="([^"]+)"', k)
def paar(n):
    a, b = seite(A / n), seite(B / n); return n, [i for i, (x, y) in enumerate(zip(a, b)) if x != y], a, b
def bild(n):
    a, b = (A / n).read_bytes(), (B / n).read_bytes()
    if a == b: return n, True, 0, 0
    return n, False, -1, 0
if __name__ == "__main__":
    a, b = ohne(namen(A)), ohne(namen(B)); print(f"Dateien ohne _nuxt: {len(a)} / {len(b)}, nur alt {len(a - b)}, nur neu {len(b - a)}"); print("  nur alt", sorted(a - b)[:6]); print("  nur neu", sorted(b - a)[:6])
    print("_redirects gleich:", (A / "_redirects").read_bytes() == (B / "_redirects").read_bytes(), "| _headers gleich:", (A / "_headers").read_bytes() == (B / "_headers").read_bytes() if (A / "_headers").exists() else "-")
    felder = ["Text", "Titel", "Kartenlink", "Links", "Codeblöcke", "Codefarben", "Überschriften"]; seiten = sorted(x for x in a & b if x.endswith(".html")); bilder = sorted(x for x in a & b if x.endswith(".png")); z = collections.Counter(); bsp = {}
    with ProcessPoolExecutor(4) as ex:
        for n, d, x, y in ex.map(paar, seiten, chunksize=16):
            for i in d: z[felder[i]] += 1; bsp.setdefault(felder[i], (n, x[i], y[i]))
        gleich = sum(k[1] for k in ex.map(bild, bilder, chunksize=16))
    print(f"{len(seiten)} HTML-Seiten, abweichend je Feld: {dict(z) or 'keine'}; {len(bilder)} Bilder, {gleich} bytegleich")
    for f, (n, x, y) in bsp.items():
        if isinstance(x, str) and isinstance(y, str): i = next((i for i, (p, q) in enumerate(zip(x, y)) if p != q), min(len(x), len(y))); print(f"  Beispiel {f} in {n}: …{x[max(0, i - 60):i + 80]}… | …{y[max(0, i - 60):i + 80]}…")
        else: print(f"  Beispiel {f} in {n}: {str([v for v in x if v not in y])[:200] if isinstance(x, list) else x} | {str([v for v in y if v not in x])[:200] if isinstance(y, list) else y}")
    andere = sorted(x for x in a & b if not x.endswith((".html", ".png"))); un = [x for x in andere if (A / x).read_bytes() != (B / x).read_bytes()]; print(f"{len(andere)} andere Dateien, {len(un)} verschieden:", collections.Counter(re.sub(r"[^/]+$", "", x)[:40] + Path(x).suffix for x in un).most_common(8))
    sys.exit(not seiten or bool(a ^ b) or bool(z) or (A / "_redirects").read_bytes() != (B / "_redirects").read_bytes())
