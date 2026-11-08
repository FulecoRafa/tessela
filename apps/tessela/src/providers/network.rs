//! `network`: what the computer is connected to (docs/adr/0029).
//! NetworkManager on Linux, `scutil --nwi` on macOS.

use std::time::Duration;

use serde_json::Value;
use tessela_dbus::network::{self, Network};
use tessela_service::{Service, Timer};

use super::system;

const READ: &str = "network.read";
const READ_TITLE: &str = "Ver a rede a que você está conectado";
pub const TITLES: &[(&str, &str)] = &[(READ, READ_TITLE)];

const POLL: Duration = Duration::from_secs(10);

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("network");
    let current = svc.topic("network", Network::default());
    let status = svc.topic("status", system::status("starting", Value::Null));
    system::guard(&mut svc, "network", "network", READ, READ_TITLE);
    svc.run(async move {
        backend(&current, &status).await;
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
async fn backend(current: &tessela_service::Topic<Network>, status: &tessela_service::Topic<Value>) {
    use tessela_service::dbus;
    use tessela_service::futures_lite::StreamExt;
    let conn = match dbus::system().await {
        Ok(c) => c,
        Err(e) => {
            status.publish(system::status("unavailable", format!("system bus: {e}")));
            return;
        }
    };
    let mut changes = match dbus::signals_from(&conn, network::SERVICE).await {
        Ok(s) => s.boxed_local(),
        Err(_) => tessela_service::futures_lite::stream::pending().boxed_local(),
    };
    loop {
        match network::network(&conn).await {
            Ok(n) => {
                current.publish(n);
                status.publish(system::ok());
            }
            Err(e) => {
                status.publish(system::status("unavailable", format!("NetworkManager: {e}")));
            }
        }
        system::next_change(&mut changes, POLL).await;
    }
}

#[cfg(target_os = "macos")]
async fn backend(current: &tessela_service::Topic<Network>, status: &tessela_service::Topic<Value>) {
    use tessela_service::process;
    // Which device is which port does not change while the machine is up.
    let ports = hardware_ports(&process::run(&["networksetup", "-listallhardwareports"], Duration::from_secs(5)).await);
    loop {
        match process::run_status(&["scutil", "--nwi"], Duration::from_secs(5)).await {
            Ok(out) => {
                current.publish(nwi(&out, &ports));
                status.publish(system::ok());
            }
            Err(e) => {
                status.publish(system::status("unavailable", format!("scutil: {e}")));
            }
        }
        Timer::after(POLL).await;
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn backend(_: &tessela_service::Topic<Network>, status: &tessela_service::Topic<Value>) {
    status.publish(system::unsupported("no network backend on this system"));
}

/// `networksetup -listallhardwareports`: device → port (`en0` → `Wi-Fi`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn hardware_ports(out: &str) -> Vec<(String, String)> {
    let mut ports = Vec::new();
    let mut port = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("Hardware Port: ") {
            port = Some(p.trim().to_string());
        } else if let (Some(d), Some(p)) = (line.strip_prefix("Device: "), port.take()) {
            ports.push((d.trim().to_string(), p));
        }
    }
    ports
}

/// `scutil --nwi`: the first of `Network interfaces:` is the one in use. The
/// Wi-Fi network's name needs Location Services, so the port's name stands in.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn nwi(out: &str, ports: &[(String, String)]) -> Network {
    let device = out.lines().find_map(|l| l.strip_prefix("Network interfaces:")).and_then(|l| l.split_whitespace().next());
    let reachable = out.lines().any(|l| l.trim_start().starts_with("REACH") && l.contains("(Reachable"));
    let Some(device) = device else {
        return Network { state: "disconnected".into(), connectivity: "none".into(), icon: network::icon("", "disconnected", None), ..Network::default() };
    };
    let port = ports.iter().find(|(d, _)| d == device).map(|(_, p)| p.as_str());
    let kind = match port {
        Some("Wi-Fi" | "AirPort") => "wifi",
        Some(p) if p.contains("Ethernet") || p.contains("Thunderbolt") || p.contains("LAN") => "ethernet",
        _ if device.starts_with("utun") || device.starts_with("ipsec") || device.starts_with("ppp") => "vpn",
        _ => "ethernet",
    };
    let state = if reachable { "connected" } else { "connecting" };
    Network {
        state: state.into(),
        connectivity: if reachable { "full" } else { "none" }.into(),
        kind: kind.into(),
        name: port.unwrap_or(device).into(),
        strength: None,
        wifi_enabled: None,
        icon: network::icon(kind, state, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTS: &str = "\nHardware Port: Ethernet Adapter (en4)\nDevice: en4\nEthernet Address: 02:b9\n\nHardware Port: Wi-Fi\nDevice: en0\nEthernet Address: 50:f2\n";
    const NWI: &str = "Network information\n\nIPv4 network interface information\n     en0 : flags      : 0x7 (IPv4,IPv6,DNS)\n           address    : 172.20.10.2\n           reach      : 0x00000002 (Reachable)\n\n   REACH : flags 0x00000002 (Reachable)\n\nNetwork interfaces: en0\n";

    #[test]
    fn scutil_reads_the_interface_in_use() {
        let n = nwi(NWI, &hardware_ports(PORTS));
        assert_eq!((n.state.as_str(), n.kind.as_str(), n.name.as_str()), ("connected", "wifi", "Wi-Fi"));
        assert_eq!(n.icon, "network-wireless-signal-excellent-symbolic");
    }

    #[test]
    fn scutil_with_nothing_connected() {
        let n = nwi("Network information\n\nIPv4 network interface information\n   REACH : flags 0x00000000 (Not Reachable)\n\nNetwork interfaces:\n", &[]);
        assert_eq!((n.state.as_str(), n.icon.as_str()), ("disconnected", "network-offline-symbolic"));
    }
}
