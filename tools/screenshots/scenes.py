"""Escenas de capturas. Cada escena arranca la TUI real con un APPDATA temporal."""
from __future__ import annotations

import os
import shutil
import tempfile
from pathlib import Path

PROMPT = "Explica en dos frases qué es un dragón"

# Directorio de trabajo neutro (no revela rutas del usuario en la UI).
DEMO_ROOT = Path("C:/dt-demo")

FAKE_FEATURES = [
    ("001", "base-del-proyecto", "ENDED"),
    ("002", "modelo-de-datos", "ENDED"),
    ("003", "autenticacion", "ENDED"),
    ("004", "listado-y-filtros", "ENDED"),
    ("005", "exportar-informes", "TESTING"),
    ("006", "panel-de-ajustes", "IN_PROCESS"),
    ("007", "notificaciones", "PENDING"),
    ("008", "modo-oscuro", "PENDING"),
]


def fake_harness(root: Path) -> Path:
    proj = root / "proyecto-demo"
    (proj / ".claude").mkdir(parents=True, exist_ok=True)
    lines = [
        "# Task state",
        "id|slug|state|role|commit|commit_url",
    ]
    for fid, slug, state in FAKE_FEATURES:
        commit = ("%07x" % (int(fid) * 2654435)) if state == "ENDED" else ""
        lines.append(f"{fid}|{slug}|{state}|backend|{commit}|")
    (proj / ".claude" / "history.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return proj


def run(want, rend, Session, save, strata_up):
    def wanted(n):
        return not want or n in want

    if DEMO_ROOT.exists():
        shutil.rmtree(DEMO_ROOT, ignore_errors=True)
    plain = DEMO_ROOT / "proyecto"
    plain.mkdir(parents=True)
    harness = fake_harness(DEMO_ROOT)
    appdata_dirs = []

    def new_session(cwd, rows=40, extra_env=None):
        ad = Path(tempfile.mkdtemp(prefix="dt-appdata-"))
        appdata_dirs.append(ad)
        s = Session(cwd, ad, rows=rows, extra_env=extra_env)
        s.settle()
        return s

    sessions = []
    try:
        if wanted("01"):
            print("01 welcome")
            s = new_session(plain, rows=42); sessions.append(s)
            save(rend, s, "01-bienvenida.png")
            s.close()

        if wanted("02"):
            print("02 nueva conversacion")
            s = new_session(plain); sessions.append(s)
            s.send("ctrl-n"); s.settle()
            save(rend, s, "02-nueva-conversacion.png")
            s.close()

        if wanted("03") or wanted("04"):  # noqa
            if not strata_up():
                print("03/04 SKIPPED: Strata no responde en 127.0.0.1:8080")
            else:
                print("03 chat en vivo")
                s = new_session(plain); sessions.append(s)
                s.send("ctrl-n"); s.settle()
                s.send("enter", "enter", "enter")
                s.type("Dragones"); s.send("enter", "enter"); s.settle()
                s.type(PROMPT); s.settle(0.5)
                s.send("enter")
                # esperar a que la respuesta termine: el agente vuelve a IDLE con tokens de salida
                import re, time
                time.sleep(1.0)
                ok = False
                last, since = None, time.time()
                for _ in range(300):
                    m = re.search(r"out (\d+)", s.dump())
                    cur = int(m.group(1)) if m else 0
                    if cur != last:
                        last, since = cur, time.time()
                    elif cur > 0 and time.time() - since > 4:
                        ok = True
                        break
                    time.sleep(0.5)
                s.settle(1.5)
                if not ok:
                    print("   aviso: no se detecto el fin de la respuesta")
                if wanted("03"):
                    save(rend, s, "03-chat.png")
                if wanted("04"):
                    print("04 detalle de agente")
                    s.send("tab"); s.settle()
                    s.send("enter"); s.settle(1.0)
                    save(rend, s, "04-detalle-agente.png")
                s.close()

        if wanted("05"):
            print("05 ajustes")
            # Stub neutro delante en el PATH: reenvia al CLI real pero oculta su ruta.
            bindir = DEMO_ROOT / "bin"
            bindir.mkdir(exist_ok=True)
            real = shutil.which("claude")
            env = None
            if real:
                (bindir / "claude.cmd").write_text(f'@"{real}" %*\r\n', encoding="ascii")
                env = {"PATH": str(bindir) + os.pathsep + os.environ["PATH"]}
            s = new_session(plain, extra_env=env); sessions.append(s)
            s.send("f2"); s.settle(); s.wait_text("CONECTADO", 5); s.settle(1.0)
            s.send("down"); s.settle(); s.send("right"); s.settle()
            save(rend, s, "05-ajustes.png")
            s.close()

        if wanted("06"):
            print("06 enrage")
            s = new_session(harness); sessions.append(s)
            s.send("ctrl-e"); s.settle(1.0)
            save(rend, s, "06-enrage.png")
            s.close()
    finally:
        for s in sessions:
            s.close()
        shutil.rmtree(DEMO_ROOT, ignore_errors=True)
        for d in appdata_dirs:
            shutil.rmtree(d, ignore_errors=True)
