// Renders assets/dragon.svg at 16/32/48/256 px with headless Edge/Chrome and
// packs the PNGs into assets/dragon.ico (PNG-compressed ICO entries).
// Usage: node assets/make-icon.cjs   (no npm dependencies; needs Edge or Chrome)
const fs = require("fs");
const os = require("os");
const path = require("path");
const { spawnSync } = require("child_process");

const SIZES = [16, 32, 48, 256];
const here = __dirname;
const svg = path.join(here, "dragon.svg");

function findBrowser() {
  const c = [
    process.env.BROWSER,
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
  ].filter(Boolean);
  const found = c.find((p) => fs.existsSync(p));
  if (!found) throw new Error("Edge/Chrome not found; set BROWSER=<path>");
  return found;
}

const browser = findBrowser();
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "dragon-icon-"));
const pngs = SIZES.map((size) => {
  const html = path.join(tmp, `i${size}.html`);
  const out = path.join(tmp, `i${size}.png`);
  const url = "file:///" + svg.replace(/\\/g, "/");
  fs.writeFileSync(
    html,
    `<html><body style="margin:0;background:transparent"><img src="${url}" width="${size}" height="${size}" style="display:block"></body></html>`,
  );
  spawnSync(
    browser,
    [
      "--headless", "--disable-gpu", "--hide-scrollbars",
      "--default-background-color=00000000",
      `--screenshot=${out}`, `--window-size=${size},${size}`,
      "file:///" + html.replace(/\\/g, "/"),
    ],
    { stdio: "ignore" },
  );
  if (!fs.existsSync(out)) throw new Error(`render failed for ${size}px`);
  return { size, data: fs.readFileSync(out) };
});

// ICONDIR (0,0,1,0,count) + ICONDIRENTRY per image, then the PNG payloads.
const header = Buffer.alloc(6);
header.writeUInt16LE(0, 0);
header.writeUInt16LE(1, 2);
header.writeUInt16LE(pngs.length, 4);
let offset = 6 + 16 * pngs.length;
const entries = pngs.map(({ size, data }) => {
  const e = Buffer.alloc(16);
  e[0] = size === 256 ? 0 : size;
  e[1] = size === 256 ? 0 : size;
  e.writeUInt16LE(1, 4); // planes
  e.writeUInt16LE(32, 6); // bpp
  e.writeUInt32LE(data.length, 8);
  e.writeUInt32LE(offset, 12);
  offset += data.length;
  return e;
});
fs.writeFileSync(path.join(here, "dragon.ico"), Buffer.concat([header, ...entries, ...pngs.map((p) => p.data)]));
fs.copyFileSync(path.join(tmp, "i256.png"), path.join(here, "dragon.png"));
fs.rmSync(tmp, { recursive: true, force: true });
console.log("wrote assets/dragon.ico and assets/dragon.png");
