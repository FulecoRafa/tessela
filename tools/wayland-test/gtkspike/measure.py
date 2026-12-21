#!/usr/bin/env python3
# Inside the container: start the spike app with one renderer, time its first
# buffer attach (WAYLAND_DEBUG), then idle RSS and CPU of its process tree.
# usage: python3 /src/tools/wayland-test/gtkspike/measure.py gtk|gpui [binary]  (after session.sh and devices.sh)
import os, subprocess, sys, time, threading, shutil

renderer = sys.argv[1]
binary = sys.argv[2] if len(sys.argv) > 2 else "/target/debug/tessela"
env = dict(os.environ)
for line in open("/run/env"):
    for kv in line.replace("export ", "").split():
        k, _, v = kv.partition("=")
        env[k] = v
env["WAYLAND_DEBUG"] = "1"
env["TESSELA_RENDERER"] = renderer
env["RUST_LOG"] = "info"
app = "/run/sysapps/gtkspike"
shutil.rmtree("/run/sysapps", ignore_errors=True)
shutil.copytree("/src/tools/wayland-test/gtkspike", app)
toml = open(app + "/tessela.toml").read().replace('trust = "confined"', 'trust = "system"')
open(app + "/tessela.toml", "w").write(toml)
env["TESSELA_SYSTEM_APPS"] = "/run/sysapps"
subprocess.run(["pkill", "-x", "tessela"])
time.sleep(1)

t0 = time.monotonic()
p = subprocess.Popen([binary, "run", app], env=env, stderr=subprocess.PIPE, stdout=subprocess.DEVNULL, text=True, errors="replace")
first = {}
log = open(f"/run/measure-{renderer}.log", "w")
import re
roles = set()  # wl_surface ids that became a window or a layer surface
def read():
    for line in p.stderr:
        t = time.monotonic() - t0
        m = re.search(r"(get_xdg_surface|get_layer_surface)\(new id \S+, (wl_surface[#@]\d+)", line)
        if m:
            roles.add(m.group(2))
        m = re.search(r"-> (wl_surface[#@]\d+)\.attach\(wl_buffer", line)
        if m and m.group(1) in roles and "attach" not in first:
            first["attach"] = t
            first["surface"] = m.group(1)
        m = re.search(r"-> (wl_surface[#@]\d+)\.commit\(\)", line)
        if m and m.group(1) == first.get("surface") and "commit" not in first:
            first["commit"] = t
        if "WAYLAND" in line or "wl_" in line or "zwlr" in line or "xdg_" in line:
            continue  # keep the log small
        log.write(f"{t:8.3f} {line}")
threading.Thread(target=read, daemon=True).start()

def tree(pid):
    out = {pid}
    for d in os.listdir("/proc"):
        if d.isdigit():
            try:
                ppid = int(open(f"/proc/{d}/stat").read().rsplit(")", 1)[1].split()[1])
            except Exception:
                continue
            if ppid in out:
                out.add(int(d))
    return out

def rss(pids):
    total = 0
    for q in pids:
        try:
            for l in open(f"/proc/{q}/status"):
                if l.startswith("VmRSS:"):
                    total += int(l.split()[1])
        except Exception:
            pass
    return total

def ticks(pids):
    total = 0
    for q in pids:
        try:
            f = open(f"/proc/{q}/stat").read().rsplit(")", 1)[1].split()
            total += int(f[11]) + int(f[12])
        except Exception:
            pass
    return total

for _ in range(200):
    if "commit" in first:
        break
    time.sleep(0.05)
time.sleep(10)
pids = tree(p.pid)
r1 = rss(pids)
c1 = ticks(pids); w1 = time.monotonic()
time.sleep(30)
c2 = ticks(tree(p.pid)); w2 = time.monotonic()
r2 = rss(tree(p.pid))
hz = os.sysconf("SC_CLK_TCK")
def comm(q):
    try:
        return open(f"/proc/{q}/comm").read().strip()
    except Exception:
        return "?"
split = ", ".join(f"{comm(q)} {rss({q})/1024:.0f}" for q in sorted(tree(p.pid)))
print(f"{renderer}: [{split} MiB] first attach {first.get('attach', -1):.3f}s commit {first.get('commit', -1):.3f}s; "
      f"processes {len(pids)}; RSS {r1/1024:.1f} MiB after 10 s, {r2/1024:.1f} MiB after 40 s; "
      f"idle CPU {100*(c2-c1)/hz/(w2-w1):.2f}% over {w2-w1:.0f} s")
if len(sys.argv) > 3 and sys.argv[3] == "keep":
    sys.exit(0)
p.terminate()
