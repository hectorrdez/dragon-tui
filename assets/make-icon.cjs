// Generates every dragon image from the hand-drawn pixel grids:
//   assets/dragon.pix    32x32 grid (single source, also read by src/art.rs)
//   assets/dragon16.pix  16x16 grid (hand-reduced, used for the small icon sizes)
// Outputs: assets/dragon.svg, assets/dragon.png, assets/dragon.ico.
// Grid legend: '#' filled pixel, 'o' eye (light tone), '.' empty.
// Usage: node assets/make-icon.cjs [--preview <dir>]   (Node only, no dependencies)
const fs = require("fs");
const path = require("path");
const zlib = require("zlib");

const here = __dirname;
const TOP = [0xff, 0x5a, 0x1f]; // #ff5a1f
const BOTTOM = [0xe0, 0x3a, 0x1e]; // #e03a1e
const EYE = [0xff, 0xe2, 0xb8];
const BG = "#0d0b0b";

function loadGrid(name) {
  const rows = fs.readFileSync(path.join(here, name), "utf8").split(/\r?\n/).filter((l) => l.length);
  const w = rows[0].length;
  for (const r of rows) {
    if (r.length !== w || /[^#o.]/.test(r)) throw new Error(`${name}: bad row ${r}`);
  }
  if (rows.length !== w) throw new Error(`${name}: grid must be square`);
  return rows;
}

const hex = (c) => "#" + c.map((v) => v.toString(16).padStart(2, "0")).join("");
const mix = (t) => TOP.map((a, i) => Math.round(a + (BOTTOM[i] - a) * t));

// RGBA pixel buffer of `size` x `size`, nearest-neighbour from the grid.
function rasterize(grid, size) {
  const n = grid.length;
  const buf = Buffer.alloc(size * size * 4);
  for (let y = 0; y < size; y++) {
    const gy = Math.floor((y * n) / size);
    for (let x = 0; x < size; x++) {
      const ch = grid[gy][Math.floor((x * n) / size)];
      if (ch === ".") continue;
      const c = ch === "o" ? EYE : mix((gy + 0.5) / n);
      buf.set([c[0], c[1], c[2], 255], (y * size + x) * 4);
    }
  }
  return buf;
}

const crcTable = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
function chunk(type, data) {
  const out = Buffer.alloc(12 + data.length);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, "ascii");
  data.copy(out, 8);
  out.writeUInt32BE(crc32(out.subarray(4, 8 + data.length)), 8 + data.length);
  return out;
}
function png(rgba, size) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr.set([8, 6, 0, 0, 0], 8); // 8 bit, RGBA
  const raw = Buffer.alloc((size * 4 + 1) * size);
  for (let y = 0; y < size; y++) rgba.copy(raw, y * (size * 4 + 1) + 1, y * size * 4, (y + 1) * size * 4);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", zlib.deflateSync(raw, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

function svg(grid) {
  const n = grid.length;
  const rects = [];
  for (let y = 0; y < n; y++) {
    let x = 0;
    while (x < n) {
      const ch = grid[y][x];
      if (ch === ".") { x++; continue; }
      let e = x;
      while (e < n && grid[y][e] === ch) e++;
      const fill = ch === "o" ? ` fill="${hex(EYE)}"` : "";
      rects.push(`<rect x="${x}" y="${y}" width="${e - x}" height="1"${fill}/>`);
      x = e;
    }
  }
  const pad = 2; // breathing room around the grid on the dark tile
  const box = n + pad * 2;
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${-pad} ${-pad} ${box} ${box}" width="256" height="256" shape-rendering="crispEdges">\n` +
    `<defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="0" y2="${n}">` +
    `<stop offset="0" stop-color="${hex(TOP)}"/><stop offset="1" stop-color="${hex(BOTTOM)}"/></linearGradient></defs>\n` +
    `<rect x="${-pad}" y="${-pad}" width="${box}" height="${box}" rx="${(box * 0.2).toFixed(1)}" fill="${BG}"/>\n` +
    `<g fill="url(#g)">\n${rects.join("\n")}\n</g>\n</svg>\n`
  );
}

function ico(images) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(images.length, 4);
  let offset = 6 + 16 * images.length;
  const entries = images.map(({ size, data }) => {
    const e = Buffer.alloc(16);
    e[0] = e[1] = size === 256 ? 0 : size;
    e.writeUInt16LE(1, 4);
    e.writeUInt16LE(32, 6);
    e.writeUInt32LE(data.length, 8);
    e.writeUInt32LE(offset, 12);
    offset += data.length;
    return e;
  });
  return Buffer.concat([header, ...entries, ...images.map((i) => i.data)]);
}

const big = loadGrid("dragon.pix");
const small = loadGrid("dragon16.pix");
// 16 and 48 come from the hand-reduced 16x16 grid (48 = exact 3x), 32 and 256 from the 32x32 grid.
const sources = { 16: small, 32: big, 48: small, 256: big };
const images = [16, 32, 48, 256].map((size) => ({
  size,
  data: png(rasterize(sources[size], size), size),
}));

fs.writeFileSync(path.join(here, "dragon.svg"), svg(big));
fs.writeFileSync(path.join(here, "dragon.png"), images[3].data);
fs.writeFileSync(path.join(here, "dragon.ico"), ico(images));

const pv = process.argv.indexOf("--preview");
if (pv > 0) {
  const dir = process.argv[pv + 1];
  fs.mkdirSync(dir, { recursive: true });
  // Previews on the dark tile colour, integer-upscaled.
  const show = (grid, scale, name) => {
    const n = grid.length * scale;
    const px = rasterize(grid, n);
    for (let i = 0; i < px.length; i += 4) {
      if (px[i + 3] === 0) px.set([0x0d, 0x0b, 0x0b, 255], i);
    }
    fs.writeFileSync(path.join(dir, name), png(px, n));
  };
  show(big, 12, "big12.png");
  show(small, 24, "small24.png");
  // True-size 16 and 32 shown at 8x of the actual icon pixels.
  for (const s of [16, 32]) {
    const src = rasterize(sources[s], s);
    const n = s * 8;
    const px = Buffer.alloc(n * n * 4);
    for (let y = 0; y < n; y++) {
      for (let x = 0; x < n; x++) {
        const o = (Math.floor(y / 8) * s + Math.floor(x / 8)) * 4;
        const a = src[o + 3];
        px.set(a ? [src[o], src[o + 1], src[o + 2], 255] : [0x0d, 0x0b, 0x0b, 255], (y * n + x) * 4);
      }
    }
    fs.writeFileSync(path.join(dir, `icon${s}x8.png`), png(px, n));
  }
}
console.log("wrote assets/dragon.svg, assets/dragon.png and assets/dragon.ico");
