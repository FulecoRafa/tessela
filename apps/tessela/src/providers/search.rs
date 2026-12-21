//! `search`: other apps' search providers, for a launcher (docs/adr/0035,
//! layer 1): GNOME Shell's SearchProvider2 (Calculator, Files, Settings...)
//! and KRunner's runners, as [`tessela_dbus::search`] finds them.
//!
//! ```text
//! providers: [{ id, kind, name, icon, desktopId?, defaultDisabled }]
//! status: { state, detail }
//! query { text, limit? } -> [{ provider, name, icon, hits: [{ id, name, description?, icon? }] }]
//! activate { provider, id, text }      open a result in its app
//! launch { provider, text }            open the app on its own search (GNOME)
//! ```
//!
//! What is typed goes to every provider that is on, at once, each with
//! [`TIMEOUT`] to answer; one that is late or fails is left out. A GNOME
//! provider whose app is not installed is not offered, as in GNOME Shell.
//! Providers off by default (`DefaultDisabled`) stay off: there is no
//! setting to turn them on yet.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tessela_dbus::search::{Hit, Provider};
use tessela_service::{Error, Service, Timer};

use super::system;

const QUERY: &str = "search.query";
const QUERY_TITLE: &str = "Buscar nos outros apps o que você digita";
const ACTIVATE: &str = "search.activate";
const ACTIVATE_TITLE: &str = "Abrir resultados de busca de outros apps";
pub const TITLES: &[(&str, &str)] = &[(QUERY, QUERY_TITLE), (ACTIVATE, ACTIVATE_TITLE)];

/// How long one provider has to answer a query.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const TIMEOUT: Duration = Duration::from_millis(1500);
const LIMIT: usize = 5;
/// How often the declared providers are read again (apps come and go).
const RESCAN: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct Query {
    text: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct Activate {
    provider: String,
    id: String,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct Launch {
    provider: String,
    #[serde(default)]
    text: String,
}

#[derive(Serialize)]
struct Found {
    provider: String,
    name: String,
    icon: String,
    hits: Vec<Hit>,
}

type Known = Rc<RefCell<Vec<Provider>>>;

/// The providers that are on, named and with icons as URLs: a GNOME one by
/// its app.
fn scan() -> Vec<Provider> {
    let icons = tessela::desktop::IconTheme::system();
    let entries = tessela::desktop::scan();
    let mut out = Vec::new();
    for mut p in tessela_dbus::search::discover(&tessela::desktop::data_dirs()) {
        if p.default_disabled {
            continue;
        }
        if let Some(id) = &p.desktop_id {
            let Some(app) = tessela::desktop::lookup(&entries, id).filter(|e| !e.hidden) else {
                continue;
            };
            p.name = app.name.clone();
            p.icon = app.icon.clone();
        }
        p.icon = icon(&icons, &p.icon);
        out.push(p);
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// A theme icon name or an image file, as a URL a renderer loads.
fn icon(icons: &tessela::desktop::IconTheme, name: &str) -> String {
    let path = std::path::Path::new(name);
    if path.is_absolute() {
        return if tessela_dbus::search::icon_file(path) && path.exists() {
            tessela::desktop::icon_url(Some(path.to_path_buf()))
        } else {
            String::new()
        };
    }
    if name.is_empty() || name.contains('/') {
        return String::new();
    }
    tessela::desktop::icon_url(icons.lookup(name))
}

fn find(known: &Known, id: &str) -> Result<Provider, Error> {
    known.borrow().iter().find(|p| p.id == id).cloned().ok_or_else(|| Error::msg(format!("no search provider '{id}'")))
}

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("search");
    let providers = svc.topic("providers", Vec::<Provider>::new());
    let status = svc.topic("status", system::status("starting", Value::Null));
    system::guard(&mut svc, "search", "providers", QUERY, QUERY_TITLE);
    let known: Known = Rc::new(RefCell::new(Vec::new()));
    let icons = Rc::new(tessela::desktop::IconTheme::system());
    {
        let (known, icons) = (known.clone(), icons.clone());
        svc.method("query", move |q: Query| {
            let (known, icons) = (known.clone(), icons.clone());
            async move {
                system::check("search", "query".into(), QUERY, QUERY_TITLE).await?;
                let terms = tessela_dbus::search::terms(&q.text);
                if terms.is_empty() {
                    return Ok(Vec::new());
                }
                let all = known.borrow().clone();
                let limit = q.limit.unwrap_or(LIMIT).clamp(1, 20);
                let mut found = backend::query(all, terms, limit).await;
                for f in &mut found {
                    for h in &mut f.hits {
                        h.icon = icon(&icons, &h.icon);
                    }
                }
                Ok(found)
            }
        });
    }
    {
        let known = known.clone();
        svc.method("activate", move |a: Activate| {
            let known = known.clone();
            async move {
                system::check("search", "activate".into(), ACTIVATE, ACTIVATE_TITLE).await?;
                let p = find(&known, &a.provider)?;
                backend::activate(p, a.id, tessela_dbus::search::terms(&a.text)).await
            }
        });
    }
    {
        let known = known.clone();
        svc.method("launch", move |l: Launch| {
            let known = known.clone();
            async move {
                system::check("search", "launch".into(), ACTIVATE, ACTIVATE_TITLE).await?;
                let p = find(&known, &l.provider)?;
                if p.kind != tessela_dbus::search::Kind::Gnome {
                    return Err(Error::msg(format!("'{}' cannot open its own search: only GNOME's providers can", p.name)));
                }
                backend::launch(p, tessela_dbus::search::terms(&l.text)).await
            }
        });
    }
    svc.run(async move {
        if !cfg!(target_os = "linux") {
            status.publish(system::unsupported("search providers are a D-Bus thing; not on this system"));
        }
        loop {
            if cfg!(target_os = "linux") {
                let list = tessela_service::unblock(scan).await;
                if *known.borrow() != list {
                    *known.borrow_mut() = list.clone();
                    providers.publish(list);
                }
                status.publish(system::ok());
            }
            Timer::after(RESCAN).await;
        }
    })?;
    Ok(())
}

#[cfg(target_os = "linux")]
mod backend {
    use super::*;
    use tessela_service::futures_lite::future;

    async fn bus() -> Result<tessela_dbus::zbus::Connection, Error> {
        tessela_service::dbus::session().await.map_err(Error::msg)
    }

    /// `fut`, or an error after [`TIMEOUT`].
    async fn within<T>(fut: impl std::future::Future<Output = Result<T, Error>>) -> Result<T, Error> {
        future::or(fut, async {
            Timer::after(TIMEOUT).await;
            Err(Error::msg("the search provider did not answer in time"))
        })
        .await
    }

    pub(super) async fn query(all: Vec<Provider>, terms: Vec<String>, limit: usize) -> Vec<Found> {
        let Ok(conn) = bus().await else {
            return Vec::new();
        };
        let terms = Rc::new(terms);
        let asked: Vec<_> = all
            .into_iter()
            .map(|p| {
                let (conn, terms) = (conn.clone(), terms.clone());
                tessela_service::spawn(async move {
                    let hits = within(async {
                        tessela_dbus::search::query(&conn, &p, &terms, limit).await.map_err(Error::msg)
                    })
                    .await;
                    (p, hits)
                })
            })
            .collect();
        let mut found = Vec::new();
        for task in asked {
            match task.await {
                (p, Ok(hits)) if !hits.is_empty() => found.push(Found { provider: p.id, name: p.name, icon: p.icon, hits }),
                (_, Ok(_)) => {}
                (p, Err(e)) => log::debug!("search provider {}: {e}", p.id),
            }
        }
        found
    }

    pub(super) async fn activate(p: Provider, id: String, terms: Vec<String>) -> Result<(), Error> {
        let conn = bus().await?;
        within(async { tessela_dbus::search::activate(&conn, &p, &id, &terms).await.map_err(Error::msg) }).await
    }

    pub(super) async fn launch(p: Provider, terms: Vec<String>) -> Result<(), Error> {
        let conn = bus().await?;
        within(async { tessela_dbus::search::launch(&conn, &p, &terms).await.map_err(Error::msg) }).await
    }
}

#[cfg(not(target_os = "linux"))]
mod backend {
    use super::*;

    pub(super) async fn query(_: Vec<Provider>, _: Vec<String>, _: usize) -> Vec<Found> {
        Vec::new()
    }

    pub(super) async fn activate(_: Provider, _: String, _: Vec<String>) -> Result<(), Error> {
        Err(Error::msg("unsupported"))
    }

    pub(super) async fn launch(_: Provider, _: Vec<String>) -> Result<(), Error> {
        Err(Error::msg("unsupported"))
    }
}
