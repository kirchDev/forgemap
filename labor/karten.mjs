// karten.mjs ALT NEU   vergleicht alle Karten (PNG, 8 Bit, RGBA oder RGB) Bildpunkt fuer Bildpunkt. Liest nur.
import { readFileSync, readdirSync, existsSync } from 'node:fs';
import { inflateSync } from 'node:zlib';
import { join } from 'node:path';
import {
  Worker,
  isMainThread,
  parentPort,
  workerData
} from 'node:worker_threads';
function png(f) {
  const b = readFileSync(f);
  let p = 8,
    idat = [],
    w,
    h,
    c,
    t;
  while (p < b.length) {
    const n = b.readUInt32BE(p),
      k = b.toString('latin1', p + 4, p + 8);
    if (k === 'IHDR') {
      w = b.readUInt32BE(p + 8);
      h = b.readUInt32BE(p + 12);
      t = b[p + 16];
      c = { 2: 3, 6: 4 }[b[p + 17]];
      if (t !== 8 || !c || b[p + 20]) throw new Error('Format ' + f);
    }
    if (k === 'IDAT') idat.push(b.subarray(p + 8, p + 8 + n));
    p += 12 + n;
  }
  const r = inflateSync(Buffer.concat(idat)),
    s = w * c,
    o = new Uint8Array(s * h);
  for (let y = 0; y < h; y++) {
    const z = y * (s + 1),
      art = r[z],
      a = y * s;
    for (let x = 0; x < s; x++) {
      const v = r[z + 1 + x],
        l = x >= c ? o[a + x - c] : 0,
        u = y ? o[a + x - s] : 0,
        d = x >= c && y ? o[a + x - s - c] : 0;
      let e = 0;
      if (art === 1) e = l;
      else if (art === 2) e = u;
      else if (art === 3) e = (l + u) >> 1;
      else if (art === 4) {
        const q = l + u - d,
          i = Math.abs(q - l),
          j = Math.abs(q - u),
          m = Math.abs(q - d);
        e = i <= j && i <= m ? l : j <= m ? u : d;
      }
      o[a + x] = v + e;
    }
  }
  return { w, h, c, o };
}
if (isMainThread) {
  const [A, B, n = 3] = process.argv.slice(2),
    liste = readdirSync(join(A, '_og'), { recursive: true })
      .map(String)
      .filter((f) => f.endsWith('.png'))
      .sort(),
    teile = Array.from({ length: +n }, (_, i) =>
      liste.filter((_, k) => k % n === i)
    ),
    alle = [];
  await Promise.all(
    teile.map(
      (t) =>
        new Promise((ok, nein) => {
          const w = new Worker(new URL(import.meta.url), {
            workerData: { A, B, t }
          });
          w.on('message', (m) => alle.push(...m));
          w.on('error', nein);
          w.on('exit', ok);
        })
    )
  );
  const fehlt = alle.filter((x) => x.fehlt),
    mass = alle.filter((x) => x.mass),
    max = Math.max(...alle.map((x) => x.max ?? 0)),
    alpha = Math.max(...alle.map((x) => x.alpha ?? 0)),
    anteil = Math.max(...alle.map((x) => x.anteil ?? 0)),
    gleich = alle.filter((x) => x.max === 0 && x.alpha === 0).length;
  console.log(
    `${alle.length} Karten, fehlend ${fehlt.length}, andere Masse ${mass.length}, alle Bildpunkte gleich ${gleich}, groesster Unterschied je Farbkanal ${max} von 255, Alpha ${alpha}, hoechstens ${(100 * anteil).toFixed(2)} % der Bildpunkte einer Karte`
  );
  const v = {};
  for (const x of alle) v[x.max ?? '-'] = (v[x.max ?? '-'] ?? 0) + 1;
  console.log('Karten je groesstem Unterschied', v);
  // Der Reviewer erlaubt bis zu 3 von 255 je Farbkanal, sonst keine Abweichung.
  if (!alle.length || fehlt.length || mass.length || alpha > 0 || max > 3)
    process.exitCode = 1;
} else {
  const { A, B, t } = workerData,
    aus = [];
  for (const f of t) {
    const g = join(B, '_og', f);
    if (!existsSync(g)) {
      aus.push({ f, fehlt: true });
      continue;
    }
    const a = png(join(A, '_og', f)),
      b = png(g);
    if (a.w !== b.w || a.h !== b.h || a.c !== b.c) {
      aus.push({ f, mass: true });
      continue;
    }
    let max = 0,
      alpha = 0,
      n = 0;
    for (let i = 0; i < a.o.length; i += a.c) {
      let m = 0;
      for (let k = 0; k < 3; k++) {
        const d = Math.abs(a.o[i + k] - b.o[i + k]);
        if (d > m) m = d;
      }
      if (m) n++;
      if (m > max) max = m;
      if (a.c === 4) {
        const d = Math.abs(a.o[i + 3] - b.o[i + 3]);
        if (d > alpha) alpha = d;
      }
    }
    aus.push({ f, max, alpha, anteil: n / (a.w * a.h) });
  }
  parentPort.postMessage(aus);
}
