#!/usr/bin/env python3
"""One renderer, some sections of the parity app: start it under the headless
sway, measure every node, take a screenshot, play the section's inputs and
record what the event logs say after each step. Runs inside the container
(parity.sh starts it), with /run/env written by session.sh.

    runner.py --renderer gpui|gtk --sections A,B,... --out DIR [--ref DIR]

Writes DIR/<renderer>/<section>/{dump.json, screen.png, app.log}.

Node boxes, in screen pixels:
- GPUI: devtools `highlight` on each node, then `node` until the renderer has
  reported where it drew it (RenderProbe::measured).
- GTK: the spike has no RenderProbe yet (front F), so boxes come from AT-SPI:
  the accessibles whose role and name a node implies (a Label's text, a
  Button's label, an Input's `text` role), matched in tree order.
Input targets are a node's own box in this run; when this renderer could not
measure it, the reference run's box (--ref, the GPUI run) at the same key.
"""
import argparse
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
APP = os.path.join(HERE, "app")
BIN = os.environ.get("PARITY_BIN", "/target/debug/tessela")
PROC = os.path.basename(BIN)[:15]  # pkill -x matches comm, cut at 15
SYSAPPS = "/run/sysapps"
OUTPUT = (1280, 720)


def env():
    """The session's environment, from /run/env (session.sh)."""
    e = dict(os.environ)
    for line in open("/run/env"):
        for part in line.replace("export ", "").split():
            if "=" in part:
                k, v = part.split("=", 1)
                e[k] = v
    return e


ENV = env()


def sh(*cmd, check=False, timeout=20):
    return subprocess.run(cmd, env=ENV, capture_output=True, text=True, timeout=timeout, check=check)


# --- devtools -----------------------------------------------------------------

def sock_path():
    return os.path.join(ENV["XDG_RUNTIME_DIR"], "tessela", "parity", "devtools.sock")


def ask(req, timeout=5.0):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(timeout)
    try:
        s.connect(sock_path())
        s.sendall((json.dumps(req) + "\n").encode())
        buf = b""
        while not buf.endswith(b"\n"):
            chunk = s.recv(65536)
            if not chunk:
                break
            buf += chunk
    finally:
        s.close()
    return json.loads(buf or b"{}")


def tree(surface):
    return ask({"op": "tree", "surface": surface, "depth": 200})


def walk(node, path="", parents=()):
    """Every node, depth first, with its structural path ("0.3.1")."""
    yield node, path, parents
    for i, c in enumerate(node.get("children") or []):
        yield from walk(c, f"{path}.{i}" if path else str(i), parents + (node,))


def log_texts(surfaces):
    """What each surface's log label shows now."""
    out = {}
    for s in surfaces:
        try:
            t = tree(s)
        except Exception as e:
            out[s] = f"! {e}"
            continue
        for n, _, _ in walk(t):
            if n.get("key") in ("log", "bar-log", "panel-log"):
                out[s] = n["props"].get("text", "")
    return out


# --- devices ------------------------------------------------------------------

def ptr(line):
    with open("/run/vptr", "w") as f:
        f.write(line + "\n")
    time.sleep(0.12)


def restart_keyboard():
    # A new client gets the keymap of the seat's current keyboard; a transient
    # wtype that has gone leaves none and GPUI panics on focus (see app.sh).
    subprocess.run(["pkill", "-f", "wtype -M shift -m shift -s"], env=ENV)
    subprocess.Popen(["wtype", "-M", "shift", "-m", "shift", "-s", "360000000"], env=ENV,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(0.5)


def keys(spec):
    """`ctrl+Return`, `BackSpace`, `shift+Tab`: one key with modifiers."""
    *mods, key = spec.split("+")
    cmd = ["wtype"]
    for m in mods:
        cmd += ["-M", m]
    cmd += ["-k", key]
    for m in reversed(mods):
        cmd += ["-m", m]
    sh(*cmd)


# --- the app ------------------------------------------------------------------

def prepare(section):
    """A copy of the app showing `section`, as a system app (colima's kernel
    has Landlock ABI 4; a confined app needs 9). Only E keeps the bar and panel."""
    dst = os.path.join(SYSAPPS, "parity")
    shutil.rmtree(SYSAPPS, ignore_errors=True)
    shutil.copytree(APP, dst)
    with open(os.path.join(dst, "src", "only.ts"), "w") as f:
        f.write(f'export const ONLY: string = "{section}";\n')
    toml = open(os.path.join(dst, "tessela.toml")).read()
    toml = re.sub(r'^trust = .*$', 'trust = "system"', toml, flags=re.M)
    if section not in ("E", "all"):
        toml = re.sub(r'(?ms)^# Front E:.*', '', toml)
    open(os.path.join(dst, "tessela.toml"), "w").write(toml)
    return dst, (["window", "bar", "panel"] if section in ("E", "all") else ["window"])


def stop_app():
    subprocess.run(["pkill", "-x", PROC], env=ENV)
    for _ in range(30):
        if subprocess.run(["pgrep", "-x", PROC], capture_output=True).returncode:
            break
        time.sleep(0.1)
    try:
        os.unlink(sock_path())
    except FileNotFoundError:
        pass


def start_app(app, renderer, logfile):
    stop_app()
    restart_keyboard()
    e = dict(ENV, TESSELA_RENDERER=renderer, TESSELA_SYSTEM_APPS=SYSAPPS)
    log = open(logfile, "w")
    p = subprocess.Popen([BIN, "run", app, "--devtools"], env=e, stdout=log, stderr=subprocess.STDOUT,
                         cwd="/", start_new_session=True)
    for _ in range(80):
        try:
            tree("window")
            break
        except Exception:
            time.sleep(0.25)
    else:
        raise RuntimeError(f"no devtools after 20 s; see {logfile}")
    time.sleep(2.5)  # devtools answers before the window is mapped
    return p


# --- where surfaces are on screen ---------------------------------------------

def sway_window(title_prefix):
    t = json.loads(sh("swaymsg", "-t", "get_tree").stdout or "{}")
    found = []

    def rec(n):
        if (n.get("name") or "").startswith(title_prefix) and n.get("pid"):
            found.append(n)
        for c in (n.get("nodes") or []) + (n.get("floating_nodes") or []):
            rec(c)
    rec(t)
    if not found:
        return None
    n = found[0]
    r, w = n["rect"], n.get("window_rect") or {"x": 0, "y": 0}
    return [r["x"] + w["x"], r["y"] + w["y"], n["window_rect"]["width"], n["window_rect"]["height"]]


def sides(v):
    if v is None:
        return [0, 0, 0, 0]
    if isinstance(v, (int, float)):
        return [v] * 4
    if len(v) == 2:
        return [v[0], v[1], v[0], v[1]]
    return list(v)


def layer_origin(props, exclusive_above=0):
    """Where the compositor puts a layer surface, from its Surface props:
    the same answer for both renderers, as long as they ask for the same."""
    a = set((props.get("anchor") or "").split())
    m = sides(props.get("margin"))
    W, H = OUTPUT
    w = props.get("width") or (W - m[1] - m[3] if {"left", "right"} <= a else 0)
    h = props.get("height") or (H - m[0] - m[2] if {"top", "bottom"} <= a else 0)
    if "left" in a and "right" not in a:
        x = m[3]
    elif "right" in a and "left" not in a:
        x = W - m[1] - w
    elif {"left", "right"} <= a:
        x = m[3]
    else:
        x = (W - w) // 2
    if "top" in a and "bottom" not in a:
        y = m[0] + exclusive_above
    elif "bottom" in a and "top" not in a:
        y = H - m[2] - h
    elif {"top", "bottom"} <= a:
        y = m[0]
    else:
        y = (H - h) // 2
    return [x, y, w, h]


def origins(trees):
    """Screen rect of each surface's window."""
    out = {}
    for s, t in trees.items():
        if t.get("kind") == "Window":
            out[s] = sway_window(str(t["props"].get("title", "")))
        elif t.get("kind") == "Surface":
            out[s] = layer_origin(t["props"])
    return out


# --- measuring: GPUI through the render probe ---------------------------------

def measure_gpui(surface, node_id, tries=12):
    r = ask({"op": "highlight", "surface": surface, "id": node_id})
    if "error" in r:
        return None, r["error"]
    for _ in range(tries):
        time.sleep(0.04)
        n = ask({"op": "node", "surface": surface, "id": node_id})
        if n.get("bounds"):
            return n["bounds"], None
    return None, "not drawn"


def clear_highlight():
    try:
        ask({"op": "highlight"})
    except Exception:
        pass


def in_popup(parents):
    return any(p.get("kind") == "Popup" for p in parents)


# --- measuring: GTK through AT-SPI --------------------------------------------

ATSPI = r'''
import gi, json, sys
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
out = []
def walk(n, frame, depth):
    try:
        role = n.get_role_name(); name = n.get_name() or ""
        text = None
        try:
            t = n.get_text_iface()
            if t is not None: text = t.get_text(0, -1)
        except Exception: pass
        try:
            e = n.get_extents(Atspi.CoordType.WINDOW); box = [e.x, e.y, e.width, e.height]
        except Exception: box = None
        if role == "frame": frame = len(out)
        out.append({"role": role, "name": name, "text": text, "box": box, "frame": frame, "depth": depth})
        for i in range(n.get_child_count()):
            walk(n.get_child_at_index(i), frame, depth + 1)
    except Exception as e:
        out.append({"role": "!", "name": str(e), "frame": frame, "depth": depth})
d = Atspi.get_desktop(0)
for i in range(d.get_child_count()):
    app = d.get_child_at_index(i)
    walk(app, None, 0)
json.dump(out, sys.stdout)
'''


def atspi_dump():
    r = sh("python3", "-c", ATSPI, timeout=60)
    try:
        return json.loads(r.stdout)
    except Exception:
        return [{"role": "!", "name": (r.stderr or r.stdout)[-400:]}]


def expect(node):
    """(roles, name) a node should have in GTK's accessibility tree, or None."""
    k, p = node["kind"], node["props"]
    if k in ("Label", "Text"):
        return ({"label"}, str(p.get("text", "")))
    if k in ("Button", "Pill"):
        return ({"button", "toggle button"}, str(p.get("label", "")))
    if k in ("Input", "TextArea"):
        return ({"text", "password text", "entry"}, None)
    if k == "Progress":
        return ({"progress bar"}, None)
    if k == "Slider":
        return ({"slider"}, None)
    if k == "Ring":
        return ({"level bar", "progress bar"}, None)
    if k == "Image":
        return ({"image"}, None)
    if k == "Markdown":
        return ({"document text", "document frame"}, None)
    if k == "Tree":
        return ({"list", "tree"}, None)
    if k == "Icon":
        return ({"image"}, str(p.get("name", "")).replace("-", " ").replace("_", " "))
    return None


def frames_by_surface(acc):
    """Which AT-SPI frame is which surface: the one holding its log label."""
    out = {}
    for a in acc:
        name = a.get("name") or a.get("text") or ""
        for s in ("window", "bar", "panel"):
            if a.get("frame") is not None and name.startswith(s + "#"):
                out.setdefault(s, a["frame"])
    return out


def pad_left_top(props):
    """A Box's padding as (left, top): N, [v, h] or [top, right, bottom, left]."""
    p = props.get("padding")
    if isinstance(p, (int, float)):
        return p, p
    if isinstance(p, list) and len(p) == 2:
        return p[1], p[0]
    if isinstance(p, list) and len(p) == 4:
        return p[3], p[0]
    return 0, 0


def inset(parents):
    """GTK's AT-SPI extents leave out every ancestor's padding (a label in a
    Box with padding 8 reports x 0, drawn at x 8): add them back."""
    x = y = 0
    for p in parents:
        if p.get("kind") == "Box":
            l, t = pad_left_top(p.get("props", {}))
            x, y = x + l, y + t
    return x, y


def match_atspi(acc, surface, nodes, frame):
    """Greedy, in order: each node takes the next accessible of its frame
    with a role it implies and its name, or its role alone when it has none."""
    pool = [a for a in acc if a.get("frame") == frame and a.get("box")]
    cursor, found = 0, {}
    for n in nodes:
        e = expect(n)
        if not e:
            continue
        roles, name = e
        for j in range(cursor, len(pool)):
            a = pool[j]
            if a["role"] not in roles:
                continue
            got = a.get("name") or ""
            if name is not None and got != name and not got.endswith(" " + name) and (a.get("text") or "") != name:
                continue
            found[n["id"]] = a["box"]
            cursor = j + 1
            break
    return found


# --- one section --------------------------------------------------------------

def measure(renderer, surfaces):
    """The node table of every surface, each with its screen box: from the
    render probe (GPUI) or AT-SPI (GTK). Called again when a step aims at a
    node the first pass did not see (a Popup's content appears once open)."""
    trees = {s: tree(s) for s in surfaces}
    orig = origins(trees)
    # Both renderers draw popups and overlay-layer surfaces on a full-screen
    # surface (to catch the click outside): their boxes are screen coordinates.
    screen = {s for s, t in trees.items()
              if t.get("kind") == "Surface" and t["props"].get("layer") == "overlay"}
    nodes, below = [], {}
    for s in surfaces:
        for n, path, parents in walk(trees[s]):
            for a in parents:
                below.setdefault((s, a["id"]), []).append(n["id"])
            nodes.append({"surface": s, "id": n["id"], "key": n.get("key"), "path": path,
                          "kind": n["kind"], "props": n.get("props", {}), "popup": in_popup(parents),
                          "inset": inset(parents)})

    # Boxes in the surface's window, then on screen.
    probe_error = None
    acc = atspi_dump()
    frames = frames_by_surface(acc)
    atspi_boxes = {}
    others = sorted({a["frame"] for a in acc if a.get("role") == "frame"} - set(frames.values()))
    for s in surfaces:
        if s in frames:
            ns = [n for n in nodes if n["surface"] == s and not n["popup"]]
            atspi_boxes.update({(s, k): v for k, v in match_atspi(acc, s, ns, frames[s]).items()})
        # A Popup is a window of its own in GTK, with no log label: try the
        # frames no surface took.
        ns = [n for n in nodes if n["surface"] == s and n["popup"]]
        for f in others:
            got = match_atspi(acc, s, ns, f)
            if got:
                atspi_boxes.update({(s, k): v for k, v in got.items()})
                break
    for n in nodes:
        n["box"], n["via"] = None, None
        if renderer == "gpui":
            b, err = measure_gpui(n["surface"], n["id"])
            if err and err != "not drawn":
                probe_error = err
            if b:
                n["window_box"], n["via"] = b, "probe"
        if not n["via"] and (n["surface"], n["id"]) in atspi_boxes:
            raw = atspi_boxes[(n["surface"], n["id"])]
            n["atspi_box"], n["via"] = raw, "atspi"
            # Since ccdb4a6 (the taffy layout) GTK's extents include the
            # ancestors' padding; the spike's GtkBox layout left it out.
            n["window_box"] = raw
        if n["via"]:
            o = [0, 0] if (n["popup"] or n["surface"] in screen) \
                else (orig.get(n["surface"]) or [0, 0])
            wb = n["window_box"]
            n["box"] = [round(o[0] + wb[0], 1), round(o[1] + wb[1], 1), round(wb[2], 1), round(wb[3], 1)]
    # GTK shows a Box as an unnamed panel, which cannot be told apart: give it
    # the union of what was measured inside it, grown by its padding. Deepest
    # first, so a Box holding only Boxes gets one too.
    by_id = {(n["surface"], n["id"]): n for n in nodes}
    for n in reversed(nodes):
        if n["via"] or n["kind"] not in ("Box", "Row", "Column"):
            continue
        inner = [by_id[(n["surface"], i)] for i in below.get((n["surface"], n["id"]), [])]
        inner = [m["box"] for m in inner if m["box"]]
        if not inner:
            continue
        x0, y0 = min(b[0] for b in inner), min(b[1] for b in inner)
        x1, y1 = max(b[0] + b[2] for b in inner), max(b[1] + b[3] for b in inner)
        l, t = pad_left_top(n["props"]) if n["kind"] == "Box" else (0, 0)
        n["box"], n["via"] = [x0 - l, y0 - t, x1 - x0 + 2 * l, y1 - y0 + 2 * t], "union"
    return nodes, orig, probe_error, acc, frames


def run_section(renderer, section, out, ref):
    d = os.path.join(out, renderer, section)
    os.makedirs(d, exist_ok=True)
    app, surfaces = prepare(section)
    t0 = time.time()
    start_app(app, renderer, os.path.join(d, "app.log"))
    try:
        windows = ask({"op": "windows"})
    except Exception as e:
        windows = {"error": str(e)}
    nodes, orig, probe_error, acc, frames = measure(renderer, surfaces)
    clear_highlight()
    time.sleep(0.3)
    sh("grim", os.path.join(d, "screen.png"))

    # Inputs.
    refnodes = {}
    if ref:
        try:
            rd = json.load(open(os.path.join(ref, section, "dump.json")))
            refnodes = {(n["surface"], n["key"] or n["path"]): n for n in rd["nodes"]}
        except FileNotFoundError:
            pass
    steps = play(section, renderer, surfaces, nodes, refnodes)
    picks = None
    try:
        picks = ask({"op": "picks", "limit": 20})
    except Exception as e:
        picks = str(e)

    dump = {
        "renderer": renderer, "section": section, "surfaces": surfaces, "origins": orig,
        "windows": windows, "nodes": nodes, "probe_error": probe_error, "steps": steps,
        "atspi": acc, "atspi_frames": frames, "picks": picks, "seconds": round(time.time() - t0, 1),
    }
    stop_app()
    json.dump(dump, open(os.path.join(d, "dump.json"), "w"), indent=1, ensure_ascii=False)
    print(f"{renderer} {section}: {sum(1 for n in nodes if n['box'])}/{len(nodes)} nodes measured, "
          f"{len(steps)} steps, {dump['seconds']} s", flush=True)


# --- inputs -------------------------------------------------------------------

def play(section, renderer, surfaces, nodes, refnodes):
    path = os.path.join(HERE, "inputs", f"{section}.txt")
    if not os.path.exists(path):
        return []
    by_key = {}
    for n in nodes:
        by_key.setdefault(n["key"] or n["path"], n)

    # A pick record names the node by id; the key comes from the tree.
    key_of = {(n["surface"], n["id"]): n["key"] or n["path"] for n in nodes}

    def target(key):
        """Screen box of `key`; measured again if it is new or had none (a
        Popup's content exists only while open), else the reference's."""
        n = by_key.get(key)
        if n is None or not n["box"]:
            fresh, *_ = measure(renderer, surfaces)
            clear_highlight()
            for m in fresh:
                by_key[m["key"] or m["path"]] = m
            n = by_key.get(key)
        if n is None:
            return None, "no such node"
        if n["box"]:
            return n["box"], n["via"]
        r = refnodes.get((n["surface"], key))
        if r and r.get("box"):
            return r["box"], "reference"
        return None, "unmeasured"

    def at(box, fx=0.5, fy=0.5):
        return int(box[0] + box[2] * fx), int(box[1] + box[3] * fy)

    steps, prev = [], log_texts(surfaces)
    for raw in open(path):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        f = line.split()
        cmd, via, note = f[0], None, None
        try:
            if cmd in ("click", "rclick", "mclick", "press", "scroll", "clickrel", "drag", "dragby", "hover"):
                box, via = target(f[1])
                if not box:
                    raise RuntimeError(f"{f[1]}: {via}")
                if cmd == "clickrel":
                    x, y = at(box, float(f[2]), float(f[3]))
                elif cmd == "drag":
                    x, y = at(box, 0.02, 0.5)
                else:
                    x, y = at(box)
                ptr(f"move {x} {y}")
                if cmd in ("click", "clickrel"):
                    ptr("click")
                elif cmd == "rclick":
                    ptr("click right")
                elif cmd == "mclick":
                    ptr("click middle")
                elif cmd == "press":
                    ptr("down")
                elif cmd == "scroll":
                    ptr(f"scroll {int(f[2])}")
                elif cmd == "drag":  # to a fraction of the node's width
                    x1 = int(box[0] + box[2] * float(f[2]))
                    ptr("down")
                    for i in range(1, 9):
                        ptr(f"move {x + (x1 - x) * i // 8} {y}")
                    ptr("up")
                elif cmd == "dragby":  # by dx dy pixels (out of the box)
                    dx, dy = int(f[2]), int(f[3])
                    ptr("down")
                    for i in range(1, 13):
                        ptr(f"move {x + dx * i // 12} {y + dy * i // 12}")
                    time.sleep(0.3)
                    ptr("up")
            elif cmd == "release":
                ptr("up")
            elif cmd == "move":
                ptr(f"move {f[1]} {f[2]}")
            elif cmd == "type":
                sh("wtype", "--", line.split(None, 1)[1])
            elif cmd == "key":
                keys(f[1])
            elif cmd == "wait":
                time.sleep(int(f[1]) / 1000)
            elif cmd == "pick":  # devtools Pick, then click the node: what it picked
                r = ask({"op": "pick", "on": True})
                note = r.get("error") or "picking"
                box, via = target(f[1])
                if box:
                    x, y = at(box)
                    ptr(f"move {x} {y}")
                    ptr("click")
                    time.sleep(0.4)
                    last = ask({"op": "picks", "limit": 1})
                    note = (note if isinstance(last, dict) and last.get("error") else
                            json.dumps([{"surface": p.get("surface"), "kind": p.get("kind"),
                                         "key": p.get("key") or key_of.get((p.get("surface"), p.get("id")))}
                                        for p in last if isinstance(p, dict)])
                            if isinstance(last, list) else str(last))
                ask({"op": "pick", "on": False})
            else:
                note = f"unknown command {cmd}"
        except Exception as e:
            note = f"! {e}"
        time.sleep(0.5)
        now = log_texts(surfaces)
        steps.append({"step": line, "via": via, "note": note, "logs": now,
                      "new": {s: new_entries(prev.get(s, ""), now.get(s, "")) for s in surfaces}})
        prev = now
    return steps


def parse_log(text):
    m = re.match(r"^(\w+)#(\d+) ?(.*)$", text or "")
    if not m:
        return 0, []
    return int(m.group(2)), [e for e in m.group(3).split(" | ") if e]


def new_entries(before, after):
    """The entries a step added (the log keeps the last 12)."""
    n0, _ = parse_log(before)
    n1, e1 = parse_log(after)
    k = n1 - n0
    if k <= 0:
        return []
    return (["…"] if k > len(e1) else []) + e1[-k:]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--renderer", required=True, choices=["gpui", "gtk"])
    ap.add_argument("--sections", default="A,B,C,D,E,F")
    ap.add_argument("--out", required=True)
    ap.add_argument("--ref", help="the reference run's DIR/<renderer> (input targets GTK cannot measure)")
    a = ap.parse_args()
    signal.signal(signal.SIGTERM, lambda *_: (stop_app(), sys.exit(1)))
    for s in [x for x in re.split(r"[ ,]+", a.sections) if x]:
        try:
            run_section(a.renderer, s, a.out, a.ref)
        except Exception as e:
            print(f"{a.renderer} {s}: failed: {e}", flush=True)
            stop_app()


if __name__ == "__main__":
    main()
