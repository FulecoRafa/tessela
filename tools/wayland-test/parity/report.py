#!/usr/bin/env python3
"""The parity report: GPUI's run against GTK's, from runner.py's dumps.

    report.py OUT [--px N] [--repo ROOT] > OUT/report.md

- boxes: nodes (same key, or same structural path) whose screen boxes differ
  by more than N px on any edge or size;
- kinds: which GTK draws natively and which it lowers to core (from the
  `names` in crates/tessela-gtk/src/kinds), and which got no box in GTK;
- props: what the vocabulary declares that the app does not use;
- events: what each input step added to the logs, side by side.
"""
import argparse
import json
import os
import re
import sys

KINDS_CORE = ["Row", "Column", "Text", "Icon", "Pill", "Button", "Progress", "Spacer", "Error"]
CORE_PROPS = {
    "Row": ["gap"], "Column": ["gap"], "Text": ["text", "tone"], "Icon": ["name", "tone"],
    "Pill": ["icon", "label", "active", "on_click", "on_press", "on_release", "on_scroll"],
    "Button": ["label", "on_click", "on_press", "on_release", "on_scroll"],
    "Progress": ["value", "label"], "Spacer": [], "Error": ["widget", "message"],
}


def vocabulary(repo):
    """kind -> declared props, from tessela-view's sources."""
    kinds = dict(CORE_PROPS)
    for f in ("styled.rs", "rich.rs"):
        p = os.path.join(repo, "crates/tessela-view/src", f)
        if not os.path.exists(p):
            continue
        src = open(p).read()
        names = dict(re.findall(r'pub const (\w+): &str = "(\w+)";', src))
        lists = {}
        for m in re.finditer(r"const (\w+_PROPS): &\[PropSpec\] = &\[(.*?)\n\];", src, re.S):
            lists[m.group(1)] = re.findall(r'(?:opt|req)\(\s*"(\w+)"', m.group(2))
        for const, plist in re.findall(r"spec\(\s*(\w+),\s*[^,]+,\s*(\w+_PROPS)", src):
            if const in names and plist in lists:
                kinds[names[const]] = lists[plist]
    return kinds


def gtk_native(repo):
    """The kinds tessela-gtk registers: every `names: &[...]` in kinds/, with
    `styled::BOX`-style constants read from tessela-view."""
    root = os.path.join(repo, "crates/tessela-gtk/src/kinds")
    if not os.path.isdir(root):
        return None
    consts = {}
    for f in ("styled.rs", "rich.rs", "lib.rs"):
        p = os.path.join(repo, "crates/tessela-view/src", f)
        if os.path.exists(p):
            consts.update(re.findall(r'pub const (\w+): &str = "(\w+)";', open(p).read()))
    native = set()
    for d, _, files in os.walk(root):
        for f in files:
            if not f.endswith(".rs"):
                continue
            for body in re.findall(r"names: &\[(.*?)\]", open(os.path.join(d, f)).read(), re.S):
                native |= set(re.findall(r'"(\w+)"', body))
                native |= {consts.get(c, c) for c in re.findall(r"(?:\w+::)?([A-Z][A-Z_]+)\b", body)}
    return native


def load(out, renderer, section):
    p = os.path.join(out, renderer, section, "dump.json")
    return json.load(open(p)) if os.path.exists(p) else None


def ident(n):
    return (n["surface"], n["key"] or n["path"])


def delta(a, b):
    return max(abs(a[i] - b[i]) for i in range(4))


def fmt_box(b):
    return "—" if not b else f"{b[0]:g},{b[1]:g} {b[2]:g}×{b[3]:g}"


def cell(entries):
    s = " · ".join(entries) if entries else "(nada)"
    return s.replace("|", "\\|")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--px", type=float, default=4)
    ap.add_argument("--repo", default=os.path.normpath(os.path.join(os.path.dirname(__file__), "../../..")))
    ap.add_argument("--rows", type=int, default=25, help="box diffs listed per section")
    a = ap.parse_args()
    vocab, native = vocabulary(a.repo), gtk_native(a.repo)
    sections = sorted({s for r in ("gpui", "gtk") if os.path.isdir(os.path.join(a.out, r))
                       for s in os.listdir(os.path.join(a.out, r))})
    w = sys.stdout.write
    w(f"# Paridade GPUI × GTK\n\nLimite de caixa: {a.px:g} px. Seções: {' '.join(sections)}.\n\n"
      "Caixas na tela, em px. GPUI: sonda do renderer (devtools `highlight` + `node`). GTK: AT-SPI, "
      "mais o padding dos ancestrais que ele omite; um Box (painel sem nome no AT-SPI) é *estimado* "
      "pela união do que foi medido dentro dele, mais o próprio padding.\n\n")

    summary, details, used_props, kinds_seen = [], [], {}, {}
    for s in sections:
        g, k = load(a.out, "gpui", s), load(a.out, "gtk", s)
        if not g or not k:
            summary.append(f"| {s} | {'falta a execução ' + ('gpui' if not g else 'gtk')} |||||||")
            continue
        gn, kn = {ident(n): n for n in g["nodes"]}, {ident(n): n for n in k["nodes"]}
        for n in g["nodes"]:
            used_props.setdefault(n["kind"], set()).update(n["props"].keys())
            ks = kinds_seen.setdefault(n["kind"], {"nodes": 0, "gpui": 0, "gtk": 0})
            ks["nodes"] += 1
            ks["gpui"] += bool(n["box"])
            ks["gtk"] += bool(kn.get(ident(n), {}).get("box"))
            if ident(n) in kn and kn[ident(n)]["kind"] != n["kind"]:
                ks.setdefault("becomes", set()).add(kn[ident(n)]["kind"])
        both = [(i, gn[i], kn[i]) for i in gn if i in kn and gn[i]["box"] and kn[i]["box"]
                and kn[i].get("via") != "union"]
        diffs = sorted(((delta(x["box"], y["box"]), i, x, y) for i, x, y in both
                        if delta(x["box"], y["box"]) > a.px), key=lambda t: -t[0])
        only_tree = [i for i in gn if i not in kn] + [i for i in kn if i not in gn]
        steps_g, steps_k = g["steps"], k["steps"]
        match = sum(1 for x, y in zip(steps_g, steps_k) if x["new"] == y["new"])
        summary.append(
            f"| {s} | {len(g['nodes'])} | {sum(1 for n in g['nodes'] if n['box'])} | "
            f"{sum(1 for n in k['nodes'] if n.get('via') == 'atspi')} + {sum(1 for n in k['nodes'] if n.get('via') == 'union')} | {len(both)} | {len(diffs)} | "
            f"{match}/{max(len(steps_g), len(steps_k))} | {g['seconds']:g}+{k['seconds']:g} s |")

        d = [f"\n## Seção {s}\n"]
        if only_tree:
            d.append(f"Árvores diferentes: {len(only_tree)} nós só numa delas ({', '.join(map(str, only_tree[:8]))}).\n")
        if g.get("probe_error"):
            d.append(f"GPUI, sonda: `{g['probe_error']}`.\n")
        if k.get("probe_error"):
            d.append(f"GTK, sonda: `{k['probe_error']}`.\n")
        frames = {sf: k["atspi"][ix]["box"] for sf, ix in (k.get("atspi_frames") or {}).items()
                  if ix is not None and ix < len(k["atspi"])}
        if frames:
            d.append("Janelas do GTK pelo AT-SPI: " + ", ".join(f"{sf} {b[2]}×{b[3]}" for sf, b in frames.items() if b)
                     + " (a tela tem 1280×720).\n")
        d.append(f"Origens das superfícies — GPUI: `{json.dumps(g['origins'])}`, GTK: `{json.dumps(k['origins'])}`.\n")
        if diffs:
            d.append(f"\n### Caixas que diferem mais de {a.px:g} px ({len(diffs)} de {len(both)})\n\n"
                     "| nó | tipo | GPUI | GTK | Δ | Δ tamanho |\n|---|---|---|---|---|---|\n")
            for dv, i, x, y in diffs[:a.rows]:
                d.append(f"| `{i[1]}` ({i[0]}) | {x['kind']} | {fmt_box(x['box'])} | {fmt_box(y['box'])} | {dv:g} | {max(abs(x['box'][2] - y['box'][2]), abs(x['box'][3] - y['box'][3])):g} |\n")
            if len(diffs) > a.rows:
                d.append(f"| … mais {len(diffs) - a.rows} ||||||\n")
        unmeasured = {}
        for n in k["nodes"]:
            if not n["box"] and gn.get(ident(n), {}).get("box"):
                unmeasured.setdefault(n["kind"], []).append(n["key"] or n["path"])
        if unmeasured:
            d.append("\n### Sem caixa no GTK (o GPUI desenhou)\n\n")
            for kind, ids in sorted(unmeasured.items()):
                d.append(f"- **{kind}** ({len(ids)}): {', '.join('`'+str(i)+'`' for i in ids[:10])}{' …' if len(ids) > 10 else ''}\n")
        if steps_g or steps_k:
            d.append("\n### Eventos\n\n| passo | alvo GTK | GPUI | GTK | |\n|---|---|---|---|---|\n")
            for i in range(max(len(steps_g), len(steps_k))):
                x = steps_g[i] if i < len(steps_g) else {"step": "?", "new": {}}
                y = steps_k[i] if i < len(steps_k) else {"step": "?", "new": {}, "via": None}
                ex = [e for v in x["new"].values() for e in v]
                ey = [e for v in y["new"].values() for e in v]
                note = "; ".join(t for t in (x.get("note"), y.get("note")) if t and t != "picking")
                ok = "✓" if x["new"] == y["new"] else "✗"
                d.append(f"| `{x['step']}` | {y.get('via') or '—'} | {cell(ex)} | {cell(ey)} | {ok}{' ' + note.replace('|', '/') if note else ''} |\n")
        for r, dump in (("GPUI", g), ("GTK", k)):
            log = os.path.join(a.out, r.lower(), s, "app.log")
            if os.path.exists(log):
                warn = [l.strip() for l in open(log, errors="replace")
                        if re.search(r"WARN|ERROR|panicked|CRITICAL", l) and "EGL" not in l]
                if warn:
                    d.append(f"\n{r}, avisos do app ({len(warn)}): " + "; ".join(f"`{l[:140]}`" for l in dict.fromkeys(warn)) + "\n")
        details.append("".join(d))

    w("| seção | nós | caixas GPUI | caixas GTK (AT-SPI + estimadas) | comparadas (sem as estimadas) | diferem | eventos iguais | tempo |\n"
      "|---|---|---|---|---|---|---|---|\n" + "\n".join(summary) + "\n")

    w("\n## Tipos\n\nNativo no GTK = desenhado por ele; os outros são rebaixados ao núcleo "
      "pelo fallback do vocabulário antes de chegar ao renderer.\n\n"
      "A árvore do devtools no GTK já vem rebaixada: a coluna \"vira\" diz o que o nó de mesma chave é lá.\n\n"
      "| tipo | no GTK | vira | nós | caixas GPUI | caixas GTK |\n|---|---|---|---|---|---|\n")
    for kind in sorted(set(vocab) | set(kinds_seen)):
        ks = kinds_seen.get(kind)
        how = "?" if native is None else ("nativo" if kind in native else "**rebaixado**")
        if kind == "Error":
            how += " (só o host cria)"
        if ks:
            w(f"| {kind} | {how} | {', '.join(sorted(ks.get('becomes', []))) or ''} | {ks['nodes']} | {ks['gpui']} | {ks['gtk']} |\n")
        else:
            w(f"| {kind} | {how} | | 0 (o app não usa) | | |\n")

    unused = {kind: sorted(set(props) - used_props.get(kind, set())) for kind, props in vocab.items()}
    unused = {k: v for k, v in unused.items() if v}
    w("\n## Props do vocabulário que o app não usa\n\n")
    if not unused:
        w("Nenhuma.\n")
    for kind, props in sorted(unused.items()):
        w(f"- **{kind}**: {', '.join(props)}\n")

    w("".join(details))


if __name__ == "__main__":
    main()
