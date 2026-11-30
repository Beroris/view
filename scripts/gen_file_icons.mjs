// Draws the icons File Explorer shows for files View opens: a page with a folded corner, and on
// it a coloured chip with a white sign for the kind of file, the way the app's own tile carries
// its mark. Each comes in two styles, a light page and a dark one, picked in View's menu.
// Writes platforms/windows/res/files/<style>-<kind>.ico, and assets/file-icons/<style>.png with
// every kind side by side, to look at. Run with: node scripts/gen_file_icons.mjs
//
// The order of KINDS is the order of the icon resources in app.rc and of FileIcon in
// platforms/windows/src/filetypes.rs: keep the three the same.
import { mkdirSync, writeFileSync } from "node:fs";
import { crc32, deflateSync } from "node:zlib";

const at = (p) => new URL(`../${p}`, import.meta.url);

const STYLES = {
  light: { page: [[0xfd, 0xfd, 0xfd], [0xf1, 0xf1, 0xf4]], rim: [0xb9, 0xb9, 0xc3], fold: [[0xe6, 0xe6, 0xeb], [0xcf, 0xcf, 0xd7]] },
  dark: { page: [[0x34, 0x34, 0x3c], [0x1d, 0x1d, 0x22]], rim: [0x6a, 0x6a, 0x76], fold: [[0x5a, 0x5a, 0x66], [0x44, 0x44, 0x4e]] },
};
const WHITE = [0xf8, 0xf8, 0xfa];

// Shapes in a 1024 box, each a test of whether a point is inside.
const roundRect = (l, t, r, b, rad) => (x, y) => {
  const qx = Math.max(l + rad - x, 0, x - (r - rad));
  const qy = Math.max(t + rad - y, 0, y - (b - rad));
  return x >= l && x <= r && y >= t && y <= b && Math.hypot(qx, qy) <= rad;
};
const circle = (cx, cy, r) => (x, y) => Math.hypot(x - cx, y - cy) <= r;
// A convex polygon, its points going clockwise on screen.
const poly = (pts) => (x, y) =>
  pts.every(([ax, ay], i) => {
    const [bx, by] = pts[(i + 1) % pts.length];
    return (bx - ax) * (y - ay) - (by - ay) * (x - ax) >= 0;
  });
// A stroke along a line of points, with round ends and joins.
const stroke = (w, ...pts) => (x, y) =>
  pts.slice(1).some(([bx, by], i) => {
    const [ax, ay] = pts[i];
    const [dx, dy] = [bx - ax, by - ay];
    const t = Math.max(0, Math.min(1, ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy || 1)));
    return Math.hypot(x - ax - t * dx, y - ay - t * dy) <= w / 2;
  });
const any = (...fs) => (x, y) => fs.some((f) => f(x, y));
const minus = (a, b) => (x, y) => a(x, y) && !b(x, y);

// Lines of text, the last one shorter.
const lines = (n, w) => any(...Array.from({ length: n }, (_, i) => roundRect(418, 562 + i * 52, i === n - 1 ? 540 : 606, 562 + i * 52 + w, w / 2)));

// Each kind: its colour, light at the top and deep at the bottom, and the white sign on its chip,
// drawn about (512, 640).
const KINDS = {
  picture: [[0x93, 0xc5, 0xfd], [0x3b, 0x82, 0xf6]], // a sun over two hills
  video: [[0xc4, 0xb5, 0xfd], [0x7c, 0x3a, 0xed]], // a play button
  audio: [[0xf9, 0xa8, 0xd4], [0xdb, 0x27, 0x77]], // a note
  model: [[0x5e, 0xea, 0xd4], [0x0d, 0x94, 0x88]], // a cube
  pdf: [[0xfc, 0xa5, 0xa5], [0xdc, 0x26, 0x26]], // a page of text
  text: [[0xcb, 0xd5, 0xe1], [0x64, 0x74, 0x8b]], // lines of text
  code: [[0xfc, 0xd3, 0x4d], [0xd9, 0x77, 0x06]], // < >
  word: [[0x93, 0xc5, 0xfd], [0x25, 0x63, 0xeb]], // W
  sheet: [[0x6e, 0xe7, 0xb7], [0x05, 0x96, 0x69]], // a grid
  slides: [[0xfd, 0xba, 0x74], [0xea, 0x58, 0x0c]], // a screen on a stand
  archive: [[0xd6, 0xc2, 0x9c], [0x92, 0x6a, 0x2c]], // a zip
  font: [[0xd4, 0xd4, 0xd8], [0x52, 0x52, 0x5b]], // A
};
const SIGNS = {
  picture: any(circle(590, 560, 40), poly([[388, 744], [480, 610], [572, 744]]), poly([[500, 744], [580, 650], [660, 744]])),
  video: poly([[462, 548], [598, 640], [462, 732]]),
  audio: any(circle(476, 712, 46), roundRect(492, 540, 526, 712, 4), poly([[492, 540], [600, 576], [600, 626], [526, 600]])),
  model: any(stroke(30, [512, 754], [422, 702], [422, 598], [512, 546], [602, 598], [602, 702], [512, 754]), stroke(30, [422, 598], [512, 650], [602, 598]), stroke(30, [512, 650], [512, 754])),
  text: lines(4, 30),
  code: any(stroke(34, [474, 572], [412, 640], [474, 708]), stroke(34, [550, 572], [612, 640], [550, 708])),
  word: stroke(34, [414, 576], [452, 712], [512, 600], [572, 712], [610, 576]),
  sheet: minus(roundRect(410, 556, 614, 724, 18), any(roundRect(474, 548, 488, 732, 0), roundRect(536, 548, 550, 732, 0), roundRect(402, 612, 622, 626, 0), roundRect(402, 668, 622, 682, 0))),
  slides: any(minus(roundRect(402, 554, 622, 696, 16), roundRect(430, 582, 594, 668, 4)), roundRect(452, 604, 572, 622, 4), stroke(30, [512, 696], [512, 744]), stroke(30, [462, 748], [562, 748])),
  archive: any(
    ...[0, 1, 2, 3].map((i) => roundRect(i % 2 ? 512 : 476, 540 + i * 36, i % 2 ? 548 : 512, 540 + i * 36 + 28, 6)),
    minus(roundRect(466, 684, 558, 760, 16), roundRect(490, 712, 534, 738, 6)),
  ),
  font: any(stroke(34, [432, 748], [512, 552], [592, 748]), stroke(30, [462, 682], [562, 682])),
};
// PDF gets a folded corner on its page of lines, to tell it from plain text.
SIGNS.pdf = minus(any(minus(roundRect(424, 540, 600, 748, 14), poly([[552, 540], [600, 540], [600, 588]])), poly([[548, 540], [600, 592], [548, 592]])), any(roundRect(452, 600, 572, 614, 7), roundRect(452, 640, 572, 654, 7), roundRect(452, 680, 532, 694, 7)));

function shapes(size) {
  const small = size <= 24;
  const [l, r, t, b] = small ? [128, 896, 40, 984] : [176, 848, 72, 952];
  const fold = small ? 230 : 210;
  const rad = small ? 70 : 56;
  const rim = small ? 1024 / size : Math.max(14, 1024 / size);
  return {
    r,
    t,
    b,
    fold,
    page: roundRect(l, t, r, b, rad),
    cut: (x, y) => x - (r - fold) > y - t, // above the fold's diagonal
    chip: small ? roundRect(256, 400, 768, 912, 120) : roundRect(320, 448, 704, 832, 96),
    // When small, the sign grows more than the chip does, so it stays legible.
    scale: small ? 1.6 : 1,
    rim,
    inRim: roundRect(l + rim, t + rim, r - rim, b - rim, Math.max(rad - rim, 0)),
  };
}

function sample(style, kind, s, x, y) {
  const { r, t, b, fold, page, cut, chip, scale, rim, inRim } = s;
  const st = STYLES[style];
  if (!page(x, y) || cut(x, y)) return null;
  // The folded flap: the triangle under the cut corner.
  if (x >= r - fold && y <= t + fold) return mix(st.fold[0], st.fold[1], (x - (r - fold) - (y - t)) / fold);
  const onRim = !inRim(x, y) || x - (r - fold) > y - t - rim * 1.4;
  let c = onRim ? st.rim : mix(st.page[0], st.page[1], (y - t) / (b - t));
  if (chip(x, y)) {
    const [top, bottom] = KINDS[kind];
    c = mix(top, bottom, (y - 448) / 384);
    const sx = (x - 512) / scale + 512;
    const sy = (y - (scale > 1 ? 656 : 640)) / scale + 640;
    if (SIGNS[kind](sx, sy)) c = WHITE;
  }
  return c;
}

const clamp = (v) => Math.max(0, Math.min(1, v));
function mix(a, b, t) {
  return a.map((v, i) => v + (b[i] - v) * clamp(t));
}

// The icon at `size` pixels as RGBA, each pixel the average of a grid of samples.
function render(style, kind, size) {
  const s = shapes(size);
  const n = size <= 64 ? 8 : 4;
  const out = new Uint8Array(size * size * 4);
  for (let row = 0; row < size; row++) {
    for (let col = 0; col < size; col++) {
      let [pr, pg, pb, pa] = [0, 0, 0, 0];
      for (let j = 0; j < n; j++) {
        for (let i = 0; i < n; i++) {
          const c = sample(style, kind, s, ((col + (i + 0.5) / n) * 1024) / size, ((row + (j + 0.5) / n) * 1024) / size);
          if (c) {
            pr += c[0];
            pg += c[1];
            pb += c[2];
            pa += 1;
          }
        }
      }
      if (pa) out.set([Math.round(pr / pa), Math.round(pg / pa), Math.round(pb / pa), Math.round((pa / (n * n)) * 255)], (row * size + col) * 4);
    }
  }
  return out;
}

function png(rgba, w, h = w) {
  const stride = w * 4 + 1;
  const rows = Buffer.alloc(h * stride);
  for (let row = 0; row < h; row++) Buffer.from(rgba.buffer, rgba.byteOffset + row * w * 4, w * 4).copy(rows, row * stride + 1);
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type, "latin1"), data]);
    const whole = Buffer.alloc(body.length + 8);
    whole.writeUInt32BE(data.length, 0);
    body.copy(whole, 4);
    whole.writeUInt32BE(crc32(body), body.length + 4);
    return whole;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(w, 0);
  head.writeUInt32BE(h, 4);
  head[8] = 8;
  head[9] = 6;
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk("IHDR", head), chunk("IDAT", deflateSync(rows, { level: 9 })), chunk("IEND", Buffer.alloc(0))]);
}

// Every size stored as PNG, which Windows has read in icons since Vista: it keeps the exe small.
function ico(images) {
  const head = Buffer.alloc(6 + 16 * images.length);
  head.writeUInt16LE(1, 2);
  head.writeUInt16LE(images.length, 4);
  let offset = head.length;
  images.forEach(([size, data], i) => {
    const e = 6 + 16 * i;
    head[e] = size >= 256 ? 0 : size;
    head[e + 1] = size >= 256 ? 0 : size;
    head.writeUInt16LE(1, e + 4);
    head.writeUInt16LE(32, e + 6);
    head.writeUInt32LE(data.length, e + 8);
    head.writeUInt32LE(offset, e + 12);
    offset += data.length;
  });
  return Buffer.concat([head, ...images.map(([, d]) => d)]);
}

const SIZES = [16, 20, 24, 32, 40, 48, 64, 256];
mkdirSync(at("platforms/windows/res/files"), { recursive: true });
mkdirSync(at("assets/file-icons"), { recursive: true });
const kinds = Object.keys(KINDS);
for (const style of Object.keys(STYLES)) {
  // A sheet of every kind at 128px, for looking at.
  const cell = 128;
  const sheet = new Uint8Array(cell * kinds.length * cell * 4);
  kinds.forEach((kind, k) => {
    writeFileSync(at(`platforms/windows/res/files/${style}-${kind}.ico`), ico(SIZES.map((size) => [size, png(render(style, kind, size), size)])));
    const big = render(style, kind, cell);
    for (let row = 0; row < cell; row++) sheet.set(big.subarray(row * cell * 4, (row + 1) * cell * 4), (row * cell * kinds.length + k * cell) * 4);
  });
  writeFileSync(at(`assets/file-icons/${style}.png`), png(sheet, cell * kinds.length, cell));
}
console.log(`wrote ${kinds.length * 2} icons to platforms/windows/res/files and previews to assets/file-icons`);
