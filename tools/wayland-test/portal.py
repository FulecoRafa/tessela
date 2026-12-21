#!/usr/bin/env python3
# A fake desktop portal with only Settings' color-scheme: starts at argv[1]
# (1 dark, 2 light); SIGUSR1 toggles it and sends SettingChanged.
import signal, sys
from gi.repository import Gio, GLib

XML = """<node><interface name="org.freedesktop.portal.Settings">
<method name="ReadOne"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
<method name="Read"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
<signal name="SettingChanged"><arg type="s"/><arg type="s"/><arg type="v"/></signal>
<property name="version" type="u" access="read"/>
</interface></node>"""
state = {"v": int(sys.argv[1]) if len(sys.argv) > 1 else 1, "conn": None}

def call(conn, sender, path, iface, method, params, inv):
    v = GLib.Variant("u", state["v"])
    if method == "ReadOne":
        inv.return_value(GLib.Variant("(v)", (v,)))
    elif method == "Read":
        inv.return_value(GLib.Variant("(v)", (GLib.Variant("v", v),)))

def prop(conn, sender, path, iface, name):
    return GLib.Variant("u", 2)

def acquired(conn, name):
    state["conn"] = conn
    node = Gio.DBusNodeInfo.new_for_xml(XML)
    conn.register_object("/org/freedesktop/portal/desktop", node.interfaces[0], call, prop, None)

def toggle():
    state["v"] = 2 if state["v"] == 1 else 1
    state["conn"].emit_signal(None, "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings",
        "SettingChanged", GLib.Variant("(ssv)", ("org.freedesktop.appearance", "color-scheme", GLib.Variant("u", state["v"]))))
    print("scheme", state["v"], flush=True)
    return True

Gio.bus_own_name(Gio.BusType.SESSION, "org.freedesktop.portal.Desktop", 0, acquired, None, None)
GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGUSR1, toggle)
GLib.MainLoop().run()
