"""Genera las capturas del README ejecutando la TUI real en un pseudo-terminal.

ConPTY (pywinpty) -> emulador (pyte) -> PNG (Pillow). No se captura ninguna ventana.
Uso: python tools/screenshots/capture.py [--scene 01 --scene 03 ...]
"""
from __future__ import annotations

import argparse
import os
import shutil
import sys
import tempfile
import threading
import time
import urllib.request
from pathlib import Path

import pyte
from PIL import Image, ImageDraw, ImageFont
from winpty import PtyProcess

ROOT = Path(__file__).resolve().parents[2]
EXE = ROOT / "target" / "release" / "dragon-tui.exe"
OUT = ROOT / "docs" / "screenshots"
ICON = ROOT / "assets" / "dragon.png"
FONTS = Path(os.environ.get("WINDIR", r"C:\Windows")) / "Fonts"

COLS, ROWS = 140, 40
FONT_PX = 15

KEYS = {
    "enter": "\r", "tab": "\t", "esc": "\x1b", "up": "\x1b[A", "down": "\x1b[B",
    "right": "\x1b[C", "left": "\x1b[D", "f2": "\x1bOQ", "ctrl-n": "\x0e",
    "ctrl-e": "\x05", "backtab": "\x1b[Z",
}

ANSI = {
    "black": (0, 0, 0), "red": (205, 49, 49), "green": (13, 188, 121),
    "brown": (229, 229, 16), "yellow": (229, 229, 16), "blue": (36, 114, 200),
    "magenta": (188, 63, 188), "cyan": (17, 168, 205), "white": (229, 229, 229),
    "brightblack": (102, 102, 102), "brightred": (241, 76, 76),
    "brightgreen": (35, 209, 139), "brightbrown": (245, 245, 67),
    "brightyellow": (245, 245, 67), "brightblue": (59, 142, 234),
    "brightmagenta": (214, 112, 214), "brightcyan": (41, 184, 219),
    "brightwhite": (255, 255, 255),
}
DEF_BG = (12, 12, 12)
DEF_FG = (204, 204, 204)


def color(value: str, default):
    if value == "default":
        return default
    if value in ANSI:
        return ANSI[value]
    if len(value) == 6:
        try:
            return tuple(int(value[i:i + 2], 16) for i in (0, 2, 4))
        except ValueError:
            pass
    return default


# ------------------------------------------------------------------ render
class Renderer:
    def __init__(self, px: int = FONT_PX):
        self.px = px
        self.reg = ImageFont.truetype(str(FONTS / "CascadiaMono.ttf"), px)
        self.bold = ImageFont.truetype(str(FONTS / "CascadiaMono.ttf"), px)
        try:  # variable font: pedir peso Bold si esta disponible
            self.bold.set_variation_by_name("Bold")
        except Exception:
            self.bold = self.reg
        self.fallbacks = [
            ImageFont.truetype(str(FONTS / n), px)
            for n in ("seguisym.ttf", "consola.ttf", "segoeui.ttf")
            if (FONTS / n).exists()
        ]
        self.cw = round(self.reg.getlength("M"))
        asc, desc = self.reg.getmetrics()
        self.ch = asc + desc + 2
        self.asc = asc + 1
        self._notdef = {}
        self._has = {}

    def _mask(self, font, ch):
        m = font.getmask(ch)
        return bytes(m), m.size

    def has_glyph(self, font, ch) -> bool:
        key = (id(font), ch)
        if key in self._has:
            return self._has[key]
        if id(font) not in self._notdef:
            self._notdef[id(font)] = self._mask(font, "\uffff")
        ok = self._mask(font, ch) != self._notdef[id(font)]
        self._has[key] = ok
        return ok

    def pick(self, ch, bold):
        base = self.bold if bold else self.reg
        if self.has_glyph(base, ch):
            return base
        for f in self.fallbacks:
            if self.has_glyph(f, ch):
                return f
        return base

    def draw_block(self, d, ch, x, y):
        w, h = self.cw, self.ch
        spec = {
            "▀": (0, 0, w, h // 2), "▄": (0, h - h // 2, w, h), "█": (0, 0, w, h),
            "▌": (0, 0, w // 2, h), "▐": (w - w // 2, 0, w, h),
        }
        return spec.get(ch)

    BOX = {  # (izq, der, arriba, abajo) 0 nada, 1 fino, 2 grueso/doble
        "─": (1, 1, 0, 0), "│": (0, 0, 1, 1), "┌": (0, 1, 0, 1), "┐": (1, 0, 0, 1),
        "└": (0, 1, 1, 0), "┘": (1, 0, 1, 0), "├": (0, 1, 1, 1), "┤": (1, 0, 1, 1),
        "┬": (1, 1, 0, 1), "┴": (1, 1, 1, 0), "┼": (1, 1, 1, 1),
        "━": (2, 2, 0, 0), "┃": (0, 0, 2, 2), "┏": (0, 2, 0, 2), "┓": (2, 0, 0, 2),
        "┗": (0, 2, 2, 0), "┛": (2, 0, 2, 0),
        "╭": (0, 1, 0, 1), "╮": (1, 0, 0, 1), "╰": (0, 1, 1, 0), "╯": (1, 0, 1, 0),
        "═": (2, 2, 0, 0), "║": (0, 0, 2, 2), "╔": (0, 2, 0, 2), "╗": (2, 0, 0, 2),
        "╚": (0, 2, 2, 0), "╝": (2, 0, 2, 0),
    }

    def draw_box(self, d, ch, x, y, fg):
        spec = self.BOX.get(ch)
        if not spec:
            return False
        w, h = self.cw, self.ch
        cx, cy = x + w // 2, y + h // 2
        l, r, u, dn = spec
        def t(n):
            return 2 if n == 2 else 1
        if l:
            d.rectangle([x, cy, cx, cy + t(l) - 1], fill=fg)
        if r:
            d.rectangle([cx, cy, x + w - 1, cy + t(r) - 1], fill=fg)
        if u:
            d.rectangle([cx, y, cx + t(u) - 1, cy], fill=fg)
        if dn:
            d.rectangle([cx, cy, cx + t(dn) - 1, y + h - 1], fill=fg)
        return True

    def render(self, screen, title="dragon-tui") -> Image.Image:
        bar = 34
        W, H = screen.columns * self.cw, screen.lines * self.ch
        img = Image.new("RGB", (W + 2, H + bar + 2), (40, 40, 44))
        d = ImageDraw.Draw(img)
        # barra de titulo
        d.rectangle([1, 1, W, bar], fill=(30, 30, 34))
        try:
            ic = Image.open(ICON).convert("RGBA").resize((20, 20), Image.LANCZOS)
            img.paste(ic, (12, 7), ic)
        except Exception:
            pass
        tf = ImageFont.truetype(str(FONTS / "segoeui.ttf"), 13)
        d.text((40, 9), title, font=tf, fill=(200, 200, 205))
        for i, c in enumerate(((255, 95, 86), (255, 189, 46), (39, 201, 63))):
            cx = W - 20 - i * 22
            d.ellipse([cx - 6, 11, cx + 6, 23], fill=c)
        ox, oy = 1, bar + 1
        # fondo
        for y in range(screen.lines):
            row = screen.buffer[y]
            for x in range(screen.columns):
                c = row[x]
                fg, bg = color(c.fg, DEF_FG), color(c.bg, DEF_BG)
                if c.reverse:
                    fg, bg = bg, fg
                px, py = ox + x * self.cw, oy + y * self.ch
                d.rectangle([px, py, px + self.cw - 1, py + self.ch - 1], fill=bg)
        # glifos
        for y in range(screen.lines):
            row = screen.buffer[y]
            for x in range(screen.columns):
                c = row[x]
                ch = c.data
                if not ch or ch == " ":
                    continue
                fg, bg = color(c.fg, DEF_FG), color(c.bg, DEF_BG)
                if c.reverse:
                    fg, bg = bg, fg
                px, py = ox + x * self.cw, oy + y * self.ch
                if self.draw_box(d, ch, px, py, fg):
                    continue
                r = self.draw_block(d, ch, px, py)
                if r:
                    d.rectangle([px + r[0], py + r[1], px + r[2] - 1, py + r[3] - 1], fill=fg)
                    continue
                font = self.pick(ch, c.bold)
                d.text((px, py + self.asc), ch, font=font, fill=fg, anchor="ls")
                if c.underscore:
                    d.line([px, py + self.ch - 2, px + self.cw, py + self.ch - 2], fill=fg)
        return img


# ----------------------------------------------------------------- session
class Session:
    def __init__(self, cwd: Path, appdata: Path, cols=COLS, rows=ROWS, extra_env=None):
        env = dict(os.environ)
        env.update({
            "APPDATA": str(appdata), "DRAGON_REDUCED_MOTION": "1",
            "TERM": "xterm-256color", "COLORTERM": "truecolor",
        })
        env.update(extra_env or {})
        self.screen = pyte.Screen(cols, rows)
        self.stream = pyte.Stream(self.screen)
        self.lock = threading.Lock()
        self.last_change = time.time()
        self.alive = True
        self.proc = PtyProcess.spawn([str(EXE)], cwd=str(cwd), env=env, dimensions=(rows, cols))
        self.pid = self.proc.pid
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        while self.alive:
            try:
                data = self.proc.read(65536)
            except EOFError:
                break
            except Exception:
                break
            if data:
                with self.lock:
                    self.stream.feed(data)
                    self.last_change = time.time()

    def send(self, *keys: str, pause=0.15):
        for k in keys:
            self.proc.write(KEYS.get(k, k))
            time.sleep(pause)

    def type(self, text: str):
        # ConPTY pierde los caracteres no ASCII escritos como texto: se envian como
        # eventos de teclado (win32-input-mode) pulsacion y suelta.
        for ch in text:
            if ord(ch) < 128:
                self.proc.write(ch)
            else:
                u = ord(ch)
                self.proc.write(f"\x1b[0;0;{u};1;0;1_\x1b[0;0;{u};0;0;1_")
            time.sleep(0.02)
        time.sleep(0.3)

    def settle(self, quiet=0.4, timeout=15.0):
        end = time.time() + timeout
        while time.time() < end:
            if time.time() - self.last_change >= quiet:
                return True
            time.sleep(0.05)
        return False

    def wait_text(self, text: str, timeout=15.0):
        end = time.time() + timeout
        while time.time() < end:
            if text in self.dump():
                return True
            time.sleep(0.1)
        return False

    def dump(self) -> str:
        with self.lock:
            return "\n".join(self.screen.display)

    def close(self):
        self.alive = False
        try:
            self.proc.terminate(force=True)
        except Exception:
            pass
        try:
            import subprocess
            subprocess.run(["taskkill", "/F", "/T", "/PID", str(self.pid)],
                           capture_output=True)
        except Exception:
            pass


def save(rend: Renderer, sess: Session, name: str):
    OUT.mkdir(parents=True, exist_ok=True)
    with sess.lock:
        img = rend.render(sess.screen)
    img = img.quantize(colors=256, method=Image.Quantize.MEDIANCUT, dither=Image.Dither.NONE)
    path = OUT / name
    img.save(path, optimize=True)
    print(f"  {name}  {path.stat().st_size // 1024} KiB")


# ------------------------------------------------------------------ scenes
def strata_up() -> bool:
    try:
        with urllib.request.urlopen("http://127.0.0.1:8080/health", timeout=3) as r:
            return r.status == 200
    except Exception:
        return False


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scene", action="append", default=[])
    args = ap.parse_args()
    want = set(args.scene)
    if not EXE.exists():
        sys.exit(f"Falta {EXE}: ejecuta cargo build --release")

    import scenes  # noqa: E402  (modulo hermano)
    scenes.run(want, Renderer(), Session, save, strata_up)


if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).parent))
    main()
