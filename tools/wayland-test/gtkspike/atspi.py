#!/usr/bin/env python3
# Print the accessibility tree AT-SPI sees for every application on the bus.
# Needs python3-gi, gir1.2-atspi-2.0 and at-spi2-core; run with /run/env sourced.
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

def walk(node, depth=0, out=None):
    try:
        role = node.get_role_name()
        name = node.get_name() or ""
        try:
            text = node.get_text_iface()
            if text is not None:
                name += " text=" + repr(text.get_text(0, -1))
        except Exception:
            pass
        try:
            ext = node.get_extents(Atspi.CoordType.WINDOW)
            box = f" @{ext.x},{ext.y} {ext.width}x{ext.height}"
        except Exception:
            box = ""
        actions = ""
        try:
            a = node.get_action_iface()
            if a is not None:
                actions = " actions=" + ",".join(a.get_action_name(i) for i in range(a.get_n_actions()))
        except Exception:
            pass
        print("  " * depth + f"{role} {name!r}{box}{actions}")
        for i in range(node.get_child_count()):
            walk(node.get_child_at_index(i), depth + 1)
    except Exception as e:
        print("  " * depth + f"! {e}")

desktop = Atspi.get_desktop(0)
for i in range(desktop.get_child_count()):
    walk(desktop.get_child_at_index(i))
