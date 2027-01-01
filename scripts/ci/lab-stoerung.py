#!/usr/bin/env python3
"""stoerung.py FALL   Nur im Labor: stoert genau eine Sache, bevor Rust neben dem Cache installiert wird.

none       nichts
offline    der Server fuer Rust ist nicht erreichbar
cut        jeder Download des Compilers bricht nach 3 MB ab
cut-once   nur der erste bricht ab
cut-target jeder Download des zusaetzlichen Ziels bricht ab, der Compiler selbst kommt an
killed     rustup wird mitten in der Installation hart beendet
other-pin  im Job ist ein anderes Rust aktiv als das gepinnte (1.99.0; im ersten Lauf stable, das im Mac-Image aber selbst 1.100.1 ist)
same-rust  aktiv ist das stable des Images, das derselbe Compiler unter anderem Namen ist
inexact    rust-toolchain.toml nennt keine genaue Version"""
import os, re, subprocess, sys, time, urllib.error, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ECHT = "https://static.rust-lang.org"
PORT = 8123
gekuerzt = set()


class Spiegel(BaseHTTPRequestHandler):
    immer = True; anfang = "rustc-"

    def do_GET(self):
        kopf = {k: v for k, v in self.headers.items() if k.lower() == "range"}
        try:
            antwort = urllib.request.urlopen(urllib.request.Request(ECHT + self.path, headers=kopf))
        except urllib.error.HTTPError as fehler:
            self.send_error(fehler.code); return
        with antwort:
            self.send_response(antwort.status)
            for name in ("Content-Length", "Content-Range", "Content-Type", "ETag", "Accept-Ranges"):
                if antwort.headers[name]: self.send_header(name, antwort.headers[name])
            self.end_headers()
            datei = self.path.rsplit("/", 1)[-1]
            kaputt = datei.startswith(self.anfang) and (self.immer or datei not in gekuerzt)
            rest = 3_000_000 if kaputt else float("inf")
            while rest > 0 and (block := antwort.read(int(min(65536, rest)))):
                self.wfile.write(block); rest -= len(block)
            if kaputt: gekuerzt.add(datei); print("LAB cut", datei, kopf, flush=True)
        self.close_connection = True

    def log_message(self, *a): pass


def umgebung(name, wert):
    print("LAB", name, wert); Path(os.environ["GITHUB_ENV"]).open("a").write(f"{name}={wert}\n")


def neben(*argumente):
    protokoll = Path(os.environ["RUNNER_TEMP"], "stoerung.log").open("w")
    subprocess.Popen([sys.executable, __file__, *argumente], stdout=protokoll, stderr=protokoll, stdin=subprocess.DEVNULL, start_new_session=True)


def main(fall):
    print("LAB case", fall, flush=True)
    if fall == "offline": umgebung("RUSTUP_DIST_SERVER", "http://127.0.0.1:9")
    elif fall in ("cut", "cut-once", "cut-target"):
        neben("--mirror", fall); time.sleep(1); umgebung("RUSTUP_DIST_SERVER", f"http://127.0.0.1:{PORT}")
    elif fall == "killed": neben("--kill")
    elif fall == "other-pin": umgebung("RUSTUP_TOOLCHAIN", "1.99.0")
    elif fall == "same-rust": umgebung("RUSTUP_TOOLCHAIN", "stable")
    elif fall == "inexact":
        datei = Path("rust-toolchain.toml"); text = datei.read_text(); neu = re.sub(r'channel = "(\d+\.\d+)\.\d+"', r'channel = "\1"', text)
        assert neu != text; datei.write_text(neu); print("LAB", neu)
    elif fall != "none": sys.exit("unbekannter Fall")


def toeten():
    """Wartet auf die laufende Installation und beendet sie 3 s spaeter."""
    for _ in range(600):
        nummern = subprocess.run(["pgrep", "-f", "rustup toolchain install"], capture_output=True, text=True).stdout.split()
        nummern = [n for n in nummern if int(n) != os.getpid()]
        if nummern:
            time.sleep(3)
            for n in nummern: print("LAB kill", n, subprocess.run(["kill", "-9", n]).returncode, flush=True)
            return
        time.sleep(0.1)
    print("LAB nothing to kill", flush=True)


if __name__ == "__main__":
    if sys.argv[1] == "--mirror":
        Spiegel.immer = sys.argv[2] != "cut-once"; Spiegel.anfang = "rust-std-1.100.1-x86_64-apple-darwin" if sys.argv[2] == "cut-target" else "rustc-"; ThreadingHTTPServer(("127.0.0.1", PORT), Spiegel).serve_forever()
    elif sys.argv[1] == "--kill": toeten()
    else: main(sys.argv[1])
