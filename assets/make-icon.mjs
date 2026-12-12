// Draws the app icon: one cycle of a sine wave and its six samples, the picture of digital sound.
// The same shape is painted in the app by `logo` in src/widgets.rs.
// Run from this folder: node make-icon.mjs [preview.png size]
import fs from 'node:fs';
import zlib from 'node:zlib';

// The colours of the wave, from left to right, and of the background.
const STOPS = [
  [0.0, [0xff, 0xb6, 0x48]],
  [0.5, [0xff, 0x4f, 0x7b]],
  [1.0, [0x8b, 0x5c, 0xf6]],
];
const BG_TOP = [0x22, 0x16, 0x3a];
const BG_BOTTOM = [0x08, 0x07, 0x0e];
const DOT = [0xff, 0xff, 0xff];

const mix = (a, b, t) => a.map((v, i) => v + (b[i] - v) * t);
function ramp(t) {
  t = Math.min(Math.max(t, 0), 1);
  for (let i = 1; i < STOPS.length; i++) {
    if (t <= STOPS[i][0]) {
      const [t0, c0] = STOPS[i - 1];
      const [t1, c1] = STOPS[i];
      return mix(c0, c1, (t - t0) / (t1 - t0));
    }
  }
  return STOPS[STOPS.length - 1][1];
}

// Signed distance to a rounded square; negative inside.
function square(x, y, r) {
  const dx = Math.abs(x - 0.5) - 0.5 + r;
  const dy = Math.abs(y - 0.5) - 0.5 + r;
  return Math.hypot(Math.max(dx, 0), Math.max(dy, 0)) + Math.min(Math.max(dx, dy), 0) - r;
}

function segment(px, py, ax, ay, bx, by) {
  const vx = bx - ax;
  const vy = by - ay;
  const t = Math.min(Math.max(((px - ax) * vx + (py - ay) * vy) / (vx * vx + vy * vy || 1), 0), 1);
  return Math.hypot(px - ax - vx * t, py - ay - vy * t);
}

// The shape, in a unit square. Small icons drop the stems and make the rest heavier.
function shape(size) {
  const small = size <= 32;
  const x0 = small ? 0.13 : 0.17;
  const width = 1 - 2 * x0;
  const amp = small ? 0.25 : 0.21;
  const wave = [];
  for (let i = 0; i <= 240; i++) {
    const t = i / 240;
    wave.push([x0 + t * width, 0.5 - amp * Math.sin(2 * Math.PI * t)]);
  }
  const samples = Array.from({ length: 6 }, (_, i) => {
    const t = (i + 0.5) / 6;
    return [x0 + t * width, 0.5 - amp * Math.sin(2 * Math.PI * t), t];
  });
  return {
    x0,
    width,
    wave,
    samples,
    line: small ? 0.05 : 0.03,
    stem: small ? 0 : 0.0115,
    dot: small ? 0.06 : 0.036,
  };
}

// Only the segments within `reach` across are measured: the glow fades out well before.
function waveDistance(s, x, y, reach = 0.1) {
  let best = Infinity;
  for (let i = 1; i < s.wave.length; i++) {
    const [ax, ay] = s.wave[i - 1];
    const [bx, by] = s.wave[i];
    if (Math.min(ax, bx) - reach > x || Math.max(ax, bx) + reach < x) continue;
    best = Math.min(best, segment(x, y, ax, ay, bx, by));
  }
  return best;
}

// The colour at one point, with alpha, before smoothing.
function colour(s, x, y) {
  if (square(x, y, 0.225) > 0) return null;
  const glowCentre = Math.hypot(x - 0.5, (y - 0.5) * 1.4);
  let c = mix(BG_TOP, BG_BOTTOM, Math.min(Math.max((x + y) / 2, 0), 1));
  // A soft light behind the wave.
  c = mix(c, [0x3a, 0x1d, 0x5c], Math.max(0, 0.55 - glowCentre) * 0.9);
  const along = (x - s.x0) / s.width;
  const d = waveDistance(s, x, y);
  c = mix(c, ramp(along), Math.min(0.5, Math.exp(-Math.max(d - s.line, 0) / 0.035) * 0.45));
  for (const [sx, sy, t] of s.samples) {
    if (s.stem && segment(x, y, sx, 0.5, sx, sy) <= s.stem) c = mix(c, ramp(t), 0.7);
  }
  if (d <= s.line) c = ramp(along);
  for (const [sx, sy, t] of s.samples) {
    const r = Math.hypot(x - sx, y - sy);
    if (r <= s.dot) c = r <= s.dot * 0.55 ? DOT : mix(ramp(t), DOT, 0.25);
  }
  return c;
}

// The adaptive icon of Android has two layers of 108 dp, and a launcher may cut away all but the
// middle 72 dp: the wave goes there, the background fills the rest.
const ZOOM = 108 / 72;
const inner = (x) => 0.5 + (x - 0.5) * ZOOM;

function back(s, x, y) {
  let c = mix(BG_TOP, BG_BOTTOM, Math.min(Math.max((x + y) / 2, 0), 1));
  c = mix(c, [0x3a, 0x1d, 0x5c], Math.max(0, 0.55 - Math.hypot(x - 0.5, (y - 0.5) * 1.4)) * 0.9);
  const [u, v] = [inner(x), inner(y)];
  // Nothing of the edge of the rounded square hides where the glow stops.
  const d = waveDistance(s, u, v, 0.4);
  return mix(c, ramp((u - s.x0) / s.width), Math.min(0.5, Math.exp(-Math.max(d - s.line, 0) / 0.035) * 0.45));
}

function front(s, x, y) {
  const [u, v] = [inner(x), inner(y)];
  let c = null;
  for (const [sx, sy, t] of s.samples) {
    if (s.stem && segment(u, v, sx, 0.5, sx, sy) <= s.stem) c = ramp(t);
  }
  if (waveDistance(s, u, v) <= s.line) c = ramp((u - s.x0) / s.width);
  for (const [sx, sy, t] of s.samples) {
    const r = Math.hypot(u - sx, v - sy);
    if (r <= s.dot) c = r <= s.dot * 0.55 ? DOT : mix(ramp(t), DOT, 0.25);
  }
  return c;
}

function draw(size, paint = colour) {
  const s = shape(size);
  const px = Buffer.alloc(size * size * 4);
  const N = size <= 64 ? 8 : 4;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let [r, g, b, a] = [0, 0, 0, 0];
      for (let k = 0; k < N * N; k++) {
        const u = (x + ((k % N) + 0.5) / N) / size;
        const v = (y + (Math.floor(k / N) + 0.5) / N) / size;
        const c = paint(s, u, v);
        if (!c) continue;
        r += c[0];
        g += c[1];
        b += c[2];
        a++;
      }
      if (a) px.set([r / a, g / a, b / a, (255 * a) / (N * N)].map(Math.round), (y * size + x) * 4);
    }
  }
  return px;
}

const crcTable = Array.from({ length: 256 }, (_, n) => {
  for (let k = 0; k < 8; k++) n = n & 1 ? 0xedb88320 ^ (n >>> 1) : n >>> 1;
  return n >>> 0;
});
function chunk(type, data) {
  const body = Buffer.concat([Buffer.from(type), data]);
  let c = 0xffffffff;
  for (const b of body) c = crcTable[(c ^ b) & 255] ^ (c >>> 8);
  const out = Buffer.alloc(body.length + 8);
  out.writeUInt32BE(data.length, 0);
  body.copy(out, 4);
  out.writeUInt32BE((c ^ 0xffffffff) >>> 0, body.length + 4);
  return out;
}
function png(size, paint) {
  const px = draw(size, paint);
  const rows = Buffer.alloc(size * (size * 4 + 1));
  for (let y = 0; y < size; y++) px.copy(rows, y * (size * 4 + 1) + 1, y * size * 4, (y + 1) * size * 4);
  const head = Buffer.alloc(13);
  head.writeUInt32BE(size, 0);
  head.writeUInt32BE(size, 4);
  head.set([8, 6, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', head),
    chunk('IDAT', zlib.deflateSync(rows, { level: 9 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

const [preview, previewSize] = process.argv.slice(2);
if (preview === '--android') {
  // The launcher icons of each screen density, in the resources of the Android app.
  const res = previewSize;
  const densities = { mdpi: 1, hdpi: 1.5, xhdpi: 2, xxhdpi: 3, xxxhdpi: 4 };
  for (const [name, scale] of Object.entries(densities)) {
    const dir = `${res}/mipmap-${name}`;
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(`${dir}/ic_launcher.png`, png(48 * scale));
    fs.writeFileSync(`${dir}/ic_launcher_back.png`, png(108 * scale, back));
    fs.writeFileSync(`${dir}/ic_launcher_front.png`, png(108 * scale, front));
  }
  console.log(`wrote the launcher icons in ${res}`);
} else if (preview) {
  fs.writeFileSync(preview, png(Number(previewSize) || 512));
  console.log(`wrote ${preview}`);
} else {
  const sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256];
  const images = sizes.map(png);
  const dir = Buffer.alloc(6 + 16 * sizes.length);
  dir.writeUInt16LE(1, 2);
  dir.writeUInt16LE(sizes.length, 4);
  let at = dir.length;
  sizes.forEach((s, i) => {
    const o = 6 + 16 * i;
    dir.set([s & 255, s & 255, 0, 0], o);
    dir.writeUInt16LE(1, o + 4);
    dir.writeUInt16LE(32, o + 6);
    dir.writeUInt32LE(images[i].length, o + 8);
    dir.writeUInt32LE(at, o + 12);
    at += images[i].length;
  });
  const here = new URL('.', import.meta.url);
  fs.writeFileSync(new URL('sixhz.ico', here), Buffer.concat([dir, ...images]));
  fs.writeFileSync(new URL('sixhz.png', here), png(256));
  console.log('wrote sixhz.ico and sixhz.png');
}
