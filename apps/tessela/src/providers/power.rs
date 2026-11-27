//! `power`: the battery (docs/adr/0029). UPower's display device on Linux,
//! `pmset -g batt` on macOS.

use std::time::Duration;

use serde_json::Value;
use tessela_dbus::upower::{self, Battery};
use tessela_service::{Service, Timer};

use super::system;

const READ: &str = "power.read";
const READ_TITLE: &str = "Ver o estado da bateria";
pub const TITLES: &[(&str, &str)] = &[(READ, READ_TITLE)];

/// How often a backend without change signals is read again; with signals,
/// the fallback in case one is missed.
const POLL: Duration = Duration::from_secs(10);

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("power");
    let battery = svc.topic("battery", Battery::default());
    let status = svc.topic("status", system::status("starting", Value::Null));
    system::guard(&mut svc, "power", "battery", READ, READ_TITLE);
    svc.run(async move {
        backend(&battery, &status).await;
        // Nothing to watch here: stay up to answer `status`.
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
async fn backend(battery: &tessela_service::Topic<Battery>, status: &tessela_service::Topic<Value>) {
    use tessela_service::futures_lite::StreamExt;
    use tessela_service::dbus;
    let conn = match dbus::system().await {
        Ok(c) => c,
        Err(e) => {
            status.publish(system::status("unavailable", format!("system bus: {e}")));
            return;
        }
    };
    let mut changes = match dbus::signals_from(&conn, upower::SERVICE).await {
        Ok(s) => s.boxed_local(),
        Err(_) => tessela_service::futures_lite::stream::pending().boxed_local(),
    };
    loop {
        match upower::battery(&conn).await {
            Ok(b) => {
                battery.publish(b);
                status.publish(system::ok());
            }
            Err(e) => {
                status.publish(system::status("unavailable", format!("UPower: {e}")));
            }
        }
        super::system::next_change(&mut changes, POLL).await;
    }
}

#[cfg(target_os = "macos")]
async fn backend(battery: &tessela_service::Topic<Battery>, status: &tessela_service::Topic<Value>) {
    use tessela_service::process;
    loop {
        match process::run_status(&["pmset", "-g", "batt"], Duration::from_secs(5)).await {
            Ok(out) => {
                battery.publish(pmset(&out));
                status.publish(system::ok());
            }
            Err(e) => {
                status.publish(system::status("unavailable", format!("pmset: {e}")));
            }
        }
        Timer::after(POLL).await;
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn backend(_: &tessela_service::Topic<Battery>, status: &tessela_service::Topic<Value>) {
    status.publish(system::unsupported("no battery backend on this system"));
}

/// `pmset -g batt`: a line per battery, the first internal one counts.
/// ` -InternalBattery-0 (id=…)\t67%; discharging; 2:34 remaining present: true`
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn pmset(out: &str) -> Battery {
    let Some(line) = out.lines().find(|l| l.contains("InternalBattery")) else {
        return Battery { present: false, state: "unknown".into(), icon: "ac-adapter-symbolic".into(), ..Battery::default() };
    };
    let fields: Vec<&str> = line.split_once('\t').map_or(line, |(_, f)| f).split(';').map(str::trim).collect();
    let percent = fields.first().and_then(|p| p.trim_end_matches('%').parse::<f64>().ok()).unwrap_or(0.0);
    let state = match fields.get(1).copied().unwrap_or("") {
        "charging" | "finishing charge" => "charging",
        "discharging" => "discharging",
        "charged" => "full",
        "AC attached" => "pending-charge",
        _ => "unknown",
    };
    let seconds_left = fields.get(2).and_then(|rest| {
        let (h, m) = rest.split_whitespace().next()?.split_once(':')?;
        let s = h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60;
        (s > 0 && matches!(state, "charging" | "discharging")).then_some(s)
    });
    Battery { present: true, percent, state: state.into(), seconds_left, icon: upower::icon(percent, state) }
}

#[cfg(test)]
mod tests {
    use super::pmset;

    #[test]
    fn pmset_reads_the_internal_battery() {
        let b = pmset("Now drawing from 'Battery Power'\n -InternalBattery-0 (id=36044899)\t67%; discharging; 2:34 remaining present: true\n");
        assert!(b.present);
        assert_eq!(b.percent, 67.0);
        assert_eq!(b.state, "discharging");
        assert_eq!(b.seconds_left, Some(2 * 3600 + 34 * 60));
        assert_eq!(b.icon, "battery-good-symbolic");
    }

    #[test]
    fn pmset_without_an_estimate_or_a_battery() {
        let b = pmset("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t100%; charged; 0:00 remaining present: true\n");
        assert_eq!((b.state.as_str(), b.seconds_left), ("full", None));
        let b = pmset("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t80%; charging; (no estimate) present: true\n");
        assert_eq!((b.state.as_str(), b.seconds_left), ("charging", None));
        assert!(!pmset("Now drawing from 'AC Power'\n").present);
    }
}
