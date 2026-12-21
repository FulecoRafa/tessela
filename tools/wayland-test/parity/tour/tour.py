"""A video tour of the parity app on the GTK renderer: each section is started
as the harness does, then its tour/inputs/<S>.txt is played while grim
captures frames into OUT/<S>/<ns>.png."""
import os, subprocess, sys, time, json
sys.path.insert(0, "/src/tools/wayland-test/parity")
import runner

OUT = sys.argv[1]
SECTIONS = sys.argv[2].split(",")
runner.HERE = os.path.dirname(os.path.abspath(__file__))  # play() reads HERE/inputs

pos = [640, 360]
_ptr = runner.ptr
def ptr(line):
    f = line.split()
    if f[0] == "move":
        x, y = int(f[1]), int(f[2])
        n = 14
        for i in range(1, n):
            with open("/run/vptr", "w") as fh:
                fh.write(f"move {pos[0] + (x - pos[0]) * i // n} {pos[1] + (y - pos[1]) * i // n}\n")
            time.sleep(0.025)
        pos[:] = [x, y]
    _ptr(line)
runner.ptr = ptr

_sh = runner.sh
def sh(*cmd, **kw):
    if cmd[:2] == ("wtype", "--"):
        cmd = ("wtype", "-d", "90") + cmd[1:]
        kw["timeout"] = 60
    return _sh(*cmd, **kw)
runner.sh = sh

for s in SECTIONS:
    d = os.path.join(OUT, s)
    os.makedirs(d, exist_ok=True)
    app, surfaces = runner.prepare(s)
    runner.start_app(app, os.environ.get("R", "gtk"), os.path.join(d, "app.log"))
    nodes, *_ = runner.measure(os.environ.get("R", "gtk"), surfaces)
    runner.clear_highlight()
    ref = {}
    try:
        rd = json.load(open(f"/run/parity/gpui/{s}/dump.json"))
        ref = {(n["surface"], n["key"] or n["path"]): n for n in rd["nodes"]}
    except FileNotFoundError:
        pass
    ptr(f"move 1200 690")
    time.sleep(0.5)
    cap = subprocess.Popen(["sh", "-c", f'while :; do grim -c -l 1 {d}/$(date +%s%N).png; sleep 0.05; done'],
                           env=runner.ENV, start_new_session=True)
    steps = runner.play(s, os.environ.get("R", "gtk"), surfaces, nodes, ref)
    time.sleep(0.5)
    os.killpg(cap.pid, 15)
    runner.stop_app()
    bad = [st for st in steps if st["note"] and st["note"].startswith("!")]
    print(s, len(os.listdir(d)), "frames", len(steps), "steps", "problems:", bad, flush=True)
