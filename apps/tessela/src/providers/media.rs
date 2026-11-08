//! `media`: what is playing, and the buttons to control it (docs/adr/0029).
//! MPRIS on Linux. macOS has no public API that reads another app's Now
//! Playing, so there `status` says `unsupported`.

use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tessela_dbus::mpris::{Action, Player};
use tessela_service::{Error, Service, Timer};

use super::system;

const READ: &str = "media.read";
const READ_TITLE: &str = "Ver o que está tocando";
const CONTROL: &str = "media.control";
const CONTROL_TITLE: &str = "Controlar a reprodução de mídia";
pub const TITLES: &[(&str, &str)] = &[(READ, READ_TITLE), (CONTROL, CONTROL_TITLE)];

/// Which player a control goes to: its `bus` from `players`, or, without one,
/// the one playing (else the first).
#[derive(Deserialize, Default)]
#[serde(default)]
struct Target {
    bus: Option<String>,
}

const METHODS: &[(&str, Action)] = &[
    ("play", Action::Play),
    ("pause", Action::Pause),
    ("playPause", Action::PlayPause),
    ("next", Action::Next),
    ("previous", Action::Previous),
];

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("media");
    let players = svc.topic("players", Vec::<Player>::new());
    let status = svc.topic("status", system::status("starting", Value::Null));
    system::guard(&mut svc, "media", "players", READ, READ_TITLE);
    for &(name, action) in METHODS {
        let players = players.clone();
        svc.method(name, move |t: Target| {
            let players = players.clone();
            async move {
                system::check("media", name.to_string(), CONTROL, CONTROL_TITLE).await?;
                let bus = pick(&players.get(), t.bus.as_deref()).ok_or_else(|| Error::msg("no such player"))?;
                control(bus, action).await
            }
        });
    }
    svc.run(async move {
        backend(&players, &status).await;
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

/// Only a player in the list: the guest never names a bus destination of its own.
fn pick(players: &[Player], bus: Option<&str>) -> Option<String> {
    match bus {
        Some(bus) => players.iter().find(|p| p.bus == bus),
        None => players.iter().find(|p| p.status == "playing").or(players.first()),
    }
    .map(|p| p.bus.clone())
}

#[cfg(target_os = "linux")]
async fn control(bus: String, action: Action) -> Result<(), Error> {
    let conn = tessela_service::dbus::session().await.map_err(Error::msg)?;
    tessela_dbus::mpris::control(&conn, &bus, action).await.map_err(Error::msg)
}

#[cfg(not(target_os = "linux"))]
async fn control(_: String, _: Action) -> Result<(), Error> {
    Err(Error::msg("unsupported"))
}

#[cfg(target_os = "linux")]
async fn backend(players: &tessela_service::Topic<Vec<Player>>, status: &tessela_service::Topic<Value>) {
    use tessela_dbus::mpris;
    use tessela_service::dbus;
    use tessela_service::futures_lite::StreamExt;
    let conn = match dbus::session().await {
        Ok(c) => c,
        Err(e) => {
            status.publish(system::status("unavailable", format!("session bus: {e}")));
            return;
        }
    };
    let mut changes = match mpris::changes(&conn).await {
        Ok(s) => s.boxed_local(),
        Err(_) => tessela_service::futures_lite::stream::pending().boxed_local(),
    };
    loop {
        match mpris::players(&conn).await {
            Ok(list) => {
                players.publish(list);
                status.publish(system::ok());
            }
            Err(e) => {
                status.publish(system::status("unavailable", format!("MPRIS: {e}")));
            }
        }
        // Players announce every change; the poll only catches a missed one.
        system::next_change(&mut changes, Duration::from_secs(30)).await;
    }
}

#[cfg(not(target_os = "linux"))]
async fn backend(_: &tessela_service::Topic<Vec<Player>>, status: &tessela_service::Topic<Value>) {
    status.publish(system::unsupported(if cfg!(target_os = "macos") {
        "macOS has no public API to read what other apps play"
    } else {
        "no media backend on this system"
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(bus: &str, status: &str) -> Player {
        Player { bus: bus.into(), status: status.into(), ..Player::default() }
    }

    #[test]
    fn a_control_goes_only_to_a_listed_player() {
        let list = [player("org.mpris.MediaPlayer2.a", "paused"), player("org.mpris.MediaPlayer2.b", "playing")];
        assert_eq!(pick(&list, None).as_deref(), Some("org.mpris.MediaPlayer2.b"));
        assert_eq!(pick(&list, Some("org.mpris.MediaPlayer2.a")).as_deref(), Some("org.mpris.MediaPlayer2.a"));
        assert_eq!(pick(&list, Some("org.freedesktop.systemd1")), None);
        assert_eq!(pick(&[], None), None);
    }
}
