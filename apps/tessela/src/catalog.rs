//! The catalog of sidecars (docs/adr/0035, layer 3): sidecars someone
//! reviewed, for apps installed some other way, suggested by what is
//! installed here.
//!
//! A catalog is a folder, served over HTTPS or on this disk:
//!
//! ```text
//! index.json           what it has: one entry per sidecar
//! index.json.minisig   the index, signed with minisign by who reviews it
//! <id>/<file>          a sidecar's files, each named in its entry with its SHA-256
//! ```
//!
//! Each catalog is a file, `tessela/catalogs/<name>.toml` in the data dirs
//! (the user's first), with its `url` and its `key`, a minisign public key.
//! The system's come with the system; `tessela catalog add` writes the user's.
//!
//! An entry matches by the id of a desktop entry, the id of a Flatpak, or the
//! name of a program in `PATH`. Nothing is run to learn what a program is,
//! and the whole index comes here to be compared: what is installed never
//! leaves this computer.
//!
//! Nothing is installed unless the person asks, and they see first what the
//! sidecar reaches: the programs it runs, the folders, the network. An
//! installed sidecar keeps the SHA-256 of each file it came with
//! (`.catalog.json`); an update that reaches more asks again, and one that
//! is trusted is asked again whether it may run without a sandbox.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::project::{Launch, Project, Trust, data_home, valid_name};
use crate::sidecar::Kind;

/// The format of the index this reads; a newer one is refused, not guessed at.
const FORMAT: u32 = 1;
/// The most an index, and a file of a sidecar, may weigh.
const INDEX_LIMIT: usize = 4 << 20;
const FILE_LIMIT: usize = 1 << 20;
/// How long an index fetched is good for, before the registry fetches it again.
const FRESH: Duration = Duration::from_secs(24 * 3600);
/// The file an installed sidecar keeps where it came from in.
const RECORD: &str = ".catalog.json";

/// A catalog, as its file says.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub name: String,
    pub url: String,
    pub key: String,
    /// The file that says it, and whether it is the user's to remove.
    pub file: PathBuf,
    pub users: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceFile {
    url: String,
    key: String,
}

/// `<data dir>/tessela/catalogs`, the user's first, then the system's and the
/// one beside this program (`/usr/bin` → `/usr/share`).
fn source_dirs() -> Vec<(PathBuf, bool)> {
    let user = data_home().map(|d| d.join("tessela/catalogs"));
    let bundled = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.parent()?.join("share/tessela/catalogs")));
    let system = tessela::desktop::data_dirs().into_iter().map(|d| d.join("tessela/catalogs")).chain(bundled);
    let mut dirs: Vec<(PathBuf, bool)> = user.iter().map(|u| (u.clone(), true)).collect();
    dirs.extend(system.filter(|d| Some(d) != user.as_ref()).map(|d| (d, false)));
    dirs
}

/// Every catalog, by name: a file in an earlier folder hides one with its
/// name in a later one. In the order of their folders, then of their names.
pub fn sources() -> Vec<Source> {
    sources_in(&source_dirs())
}

fn sources_in(dirs: &[(PathBuf, bool)]) -> Vec<Source> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (dir, users) in dirs {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        files.sort();
        for file in files {
            let Some(name) = file.file_stem().and_then(|s| s.to_str()).map(String::from) else { continue };
            if !valid_name(&name) || !seen.insert(name.clone()) {
                continue;
            }
            let read = std::fs::read_to_string(&file).map_err(anyhow::Error::from).and_then(|t| Ok(toml::from_str::<SourceFile>(&t)?));
            match read {
                Ok(s) => out.push(Source { name, url: s.url, key: s.key, file, users: *users }),
                Err(e) => log::warn!("catalog {}: {e}", file.display()),
            }
        }
    }
    out
}

/// What a catalog has.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Index {
    pub sidecars: Vec<Entry>,
}

/// A sidecar in an index.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Entry {
    /// The sidecar's id, as its manifest says. For an entry or a Flatpak, theirs.
    pub id: String,
    pub title: String,
    pub version: String,
    /// What has to be installed here for it to be suggested.
    #[serde(rename = "match")]
    pub matches: Match,
    /// `confined` or `trusted`, as its manifest says.
    pub trust: String,
    /// What it adds, in a few words each: "widget: Meus PRs".
    #[serde(default)]
    pub offers: Vec<String>,
    /// Each of its files, by name, with its SHA-256 in hex.
    pub files: BTreeMap<String, String>,
}

/// One key, and the value it must have here. The same as the sidecar's
/// `[native]`: what it starts is what it is suggested for.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Match {
    /// A desktop entry's id, without `.desktop`.
    Desktop(String),
    Flatpak(String),
    /// A program's name in `PATH`.
    Path(String),
}

impl Match {
    fn of(project: &Project) -> Option<Match> {
        Some(match project.native.as_ref()?.launch() {
            Launch::Desktop(id) => Match::Desktop(id.to_string()),
            Launch::Flatpak(id) => Match::Flatpak(id.to_string()),
            Launch::Command(program, _) => Match::Path(program.to_string()),
            Launch::Binary(_) => return None,
        })
    }

    fn value(&self) -> &str {
        let (Match::Desktop(v) | Match::Flatpak(v) | Match::Path(v)) = self;
        v
    }
}

/// A file a catalog may carry: the manifest, and pictures. Nothing that runs.
fn carried(name: &str) -> bool {
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    plain && (name == "tessela.toml" || name.ends_with(".svg") || name.ends_with(".png"))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

impl Entry {
    fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(valid_id(&self.id), "'{}' is not an id", self.id);
        anyhow::ensure!(
            matches!(self.trust.as_str(), "confined" | "trusted"),
            "{}: trust is confined or trusted, not '{}'",
            self.id,
            self.trust
        );
        let value = self.matches.value();
        anyhow::ensure!(valid_id(value), "{}: '{value}' is not something to match", self.id);
        if !matches!(self.matches, Match::Path(_)) {
            anyhow::ensure!(self.id == value, "{}: the sidecar of {value} goes by its id", self.id);
        }
        anyhow::ensure!(self.files.contains_key("tessela.toml"), "{}: it has no tessela.toml", self.id);
        for (name, hash) in &self.files {
            anyhow::ensure!(carried(name), "{}: a catalog carries a manifest and pictures, not '{name}'", self.id);
            anyhow::ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "{}: {name} has no SHA-256",
                self.id
            );
        }
        Ok(())
    }
}

/// An index, once its signature holds. An entry that does not make sense is
/// left out, so that one mistake, or a kind of match newer than this, does
/// not hide the rest.
pub fn verify(index: &[u8], signature: &str, key: &str) -> anyhow::Result<Index> {
    let key = key.trim();
    let key = if key.contains('\n') { minisign_verify::PublicKey::decode(key) } else { minisign_verify::PublicKey::from_base64(key) }
        .map_err(|e| anyhow::anyhow!("the catalog's key: {e}"))?;
    let signature = minisign_verify::Signature::decode(signature).map_err(|e| anyhow::anyhow!("the index's signature: {e}"))?;
    key.verify(index, &signature, false).map_err(|e| anyhow::anyhow!("the index is not signed by the catalog's key: {e}"))?;
    #[derive(Deserialize)]
    struct Raw {
        catalog: u32,
        sidecars: Vec<serde_json::Value>,
    }
    let raw: Raw = serde_json::from_slice(index).context("the index")?;
    anyhow::ensure!(raw.catalog <= FORMAT, "the index is of a newer format ({}) than this Tessela reads", raw.catalog);
    let mut seen = HashSet::new();
    let sidecars = raw
        .sidecars
        .into_iter()
        .filter_map(|v| {
            let entry = serde_json::from_value::<Entry>(v).map_err(anyhow::Error::from).and_then(|e| e.check().map(|()| e));
            match entry {
                Ok(e) if seen.insert(e.id.clone()) => Some(e),
                Ok(e) => {
                    log::warn!("catalog: {} is in the index twice", e.id);
                    None
                }
                Err(e) => {
                    log::warn!("catalog: {e}");
                    None
                }
            }
        })
        .collect();
    Ok(Index { sidecars })
}

/// Where a catalog keeps what it fetched.
fn cache_dir(source: &Source) -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?;
    Some(cache.join("tessela/catalogs").join(&source.name))
}

/// A file of a catalog: on disk when its `url` is a path or `file://`,
/// else over HTTPS.
fn read(source: &Source, path: &str, limit: usize) -> anyhow::Result<Vec<u8>> {
    let base = source.url.trim_end_matches('/');
    if let Some(dir) = base.strip_prefix("file://").or_else(|| base.starts_with('/').then_some(base)) {
        let file = Path::new(dir).join(path);
        let bytes = std::fs::read(&file).with_context(|| format!("{}", file.display()))?;
        anyhow::ensure!(bytes.len() <= limit, "{} is bigger than a catalog's files are", file.display());
        return Ok(bytes);
    }
    anyhow::ensure!(base.starts_with("https://"), "catalog {}: '{}' is not an https:// URL or a folder", source.name, source.url);
    let url = format!("{base}/{path}");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(30)).user_agent("tessela-catalog").build()?;
        let mut reply = client.get(&url).send().await?.error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = reply.chunk().await? {
            bytes.extend_from_slice(&chunk);
            anyhow::ensure!(bytes.len() <= limit, "{url} is bigger than a catalog's files are");
        }
        Ok(bytes)
    })
}

/// The index as last fetched, if it still holds.
pub fn cached(source: &Source) -> anyhow::Result<Index> {
    let dir = cache_dir(source).context("no home")?;
    let index = std::fs::read(dir.join("index.json")).with_context(|| format!("catalog {} was never fetched", source.name))?;
    let signature = std::fs::read_to_string(dir.join("index.json.minisig"))?;
    verify(&index, &signature, &source.key)
}

/// Fetch the index again. Kept only if it holds: else the last one stays.
pub fn refresh(source: &Source) -> anyhow::Result<Index> {
    let index = read(source, "index.json", INDEX_LIMIT)?;
    let signature = String::from_utf8(read(source, "index.json.minisig", 64 << 10)?)?;
    let verified = verify(&index, &signature, &source.key)?;
    let dir = cache_dir(source).context("no home")?;
    std::fs::create_dir_all(&dir)?;
    // The signature last: a reader between the two sees one that fails, never a wrong one that holds.
    write_new(&dir.join("index.json"), &index)?;
    write_new(&dir.join("index.json.minisig"), signature.as_bytes())?;
    Ok(verified)
}

fn write_new(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = file.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, file)
}

/// When the indexes changed on disk, for a reader to load them again.
pub fn cache_stamp(sources: &[Source]) -> Vec<Option<SystemTime>> {
    sources
        .iter()
        .map(|s| cache_dir(s).and_then(|d| std::fs::metadata(d.join("index.json.minisig")).and_then(|m| m.modified()).ok()))
        .collect()
}

/// Whether an index is older than [`FRESH`], or missing.
pub fn stale(source: &Source) -> bool {
    let fetched = cache_dir(source).and_then(|d| std::fs::metadata(d.join("index.json.minisig")).and_then(|m| m.modified()).ok());
    fetched.is_none_or(|t| t.elapsed().unwrap_or_default() > FRESH)
}

/// A catalog's sidecar that fits something installed here.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    pub catalog: String,
    pub id: String,
    pub title: String,
    pub version: String,
    #[serde(rename = "match")]
    pub matches: Match,
    pub trust: String,
    pub offers: Vec<String>,
}

/// What is here, as the catalog compares it.
pub struct Here<'a> {
    /// The ids of the desktop entries shown (a Flatpak's are its id).
    pub entries: HashSet<&'a str>,
    pub program: &'a dyn Fn(&str) -> bool,
    pub apps: &'a [Project],
    /// Ids the person said no to.
    pub dismissed: &'a HashSet<String>,
}

/// Each sidecar that fits something here and that nothing installed speaks
/// for already, from the first catalog that has its id.
pub fn suggest(indexes: &[(String, Index)], here: &Here) -> Vec<Suggestion> {
    let ids: HashSet<&str> = here.apps.iter().filter_map(|p| p.id.as_deref()).collect();
    let entries: HashSet<&str> = here.apps.iter().filter_map(|p| p.wrapped_entry()).collect();
    let programs: HashSet<&str> = here
        .apps
        .iter()
        .filter_map(|p| match p.native.as_ref()?.launch() {
            Launch::Command(program, _) => Some(program),
            _ => None,
        })
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (catalog, index) in indexes {
        for e in &index.sidecars {
            if !seen.insert(e.id.as_str()) || ids.contains(e.id.as_str()) || here.dismissed.contains(&e.id) {
                continue;
            }
            let fits = match &e.matches {
                Match::Desktop(id) | Match::Flatpak(id) => here.entries.contains(id.as_str()) && !entries.contains(id.as_str()),
                Match::Path(program) => !programs.contains(program.as_str()) && (here.program)(program),
            };
            if fits {
                out.push(Suggestion {
                    catalog: catalog.clone(),
                    id: e.id.clone(),
                    title: e.title.clone(),
                    version: e.version.clone(),
                    matches: e.matches.clone(),
                    trust: e.trust.clone(),
                    offers: e.offers.clone(),
                });
            }
        }
    }
    out
}

fn state_file() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(state.join("tessela/catalog-dismissed"))
}

/// The ids not to suggest again.
pub fn dismissed() -> HashSet<String> {
    let text = state_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// What a sidecar reaches past its own folder, one line each: compared
/// between two versions, a new line is what an update has to ask for.
pub fn reach(project: &Project) -> BTreeSet<String> {
    let home = std::env::var("HOME").ok().filter(|h| h.len() > 1);
    let short = |p: &str| match &home {
        Some(h) if p.starts_with(h.as_str()) && p[h.len()..].starts_with('/') => format!("~{}", &p[h.len()..]),
        Some(h) if p == h => "~".to_string(),
        _ => p.to_string(),
    };
    let mut out = BTreeSet::new();
    if project.trust == Trust::Trusted {
        out.insert("runs without a sandbox, as you".to_string());
    }
    for w in &project.widgets {
        for command in w.commands() {
            out.insert(format!("runs: {command}"));
        }
        let Some(source) = &w.source else { continue };
        match source.kind() {
            Kind::Dbus(d) => _ = out.insert(format!("reads the session bus: {}", d.name)),
            Kind::File(f) => _ = out.insert(format!("reads: {}", short(&f.display().to_string()))),
            Kind::Badge | Kind::Command => {}
        }
        out.extend(source.reads.iter().map(|r| format!("reads: {}", short(r))));
        out.extend(source.writes.iter().map(|w| format!("writes: {}", short(w))));
        if source.net {
            out.insert("uses the network".to_string());
        }
    }
    for i in &project.intents {
        if let Some(run) = &i.run {
            out.insert(format!("runs: {}", run.join(" ")));
        }
    }
    out
}

/// Where an installed sidecar came from, kept beside it.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Record {
    pub catalog: String,
    pub id: String,
    pub version: String,
    /// The SHA-256 of each file, as reviewed.
    pub files: BTreeMap<String, String>,
}

impl Record {
    pub fn of(dir: &Path) -> Option<Record> {
        serde_json::from_slice(&std::fs::read(dir.join(RECORD)).ok()?).ok()
    }

    /// Whether its files are still those reviewed.
    pub fn intact(&self, dir: &Path) -> bool {
        self.files.iter().all(|(name, hash)| std::fs::read(dir.join(name)).is_ok_and(|b| sha256(&b) == *hash))
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// What the person sees before a sidecar is installed or updated.
#[derive(Debug)]
pub struct Review {
    pub entry: Entry,
    pub catalog: String,
    pub name: String,
    /// The version installed, when this is an update.
    pub installed: Option<String>,
    pub reach: BTreeSet<String>,
    /// What it reaches that the installed one does not: all, when new.
    pub added: BTreeSet<String>,
}

impl Review {
    /// An update that reaches nothing more needs no one to agree again.
    pub fn grew(&self) -> bool {
        !self.added.is_empty()
    }

    pub fn text(&self) -> String {
        let e = &self.entry;
        let mut t = format!("{} ({}), version {}, from the catalog {}\n", e.title, e.id, e.version, self.catalog);
        if let Some(v) = &self.installed {
            t += &format!("  installed: version {v}\n");
        }
        for o in &e.offers {
            t += &format!("  offers {o}\n");
        }
        t += &format!("  installs as {}, {}\n", self.name, if e.trust == "trusted" { "trusted: it runs programs of yours" } else { "confined" });
        if self.reach.is_empty() {
            t += "  it reaches nothing past its own folder\n";
        }
        for line in &self.reach {
            let new = self.installed.is_some() && self.added.contains(line);
            t += &format!("  {}{line}\n", if new { "new: " } else { "" });
        }
        t
    }
}

/// Take a sidecar from a catalog into `apps` (the user's apps), as `decide`
/// says once it has seen the [`Review`]. Its files are checked against the
/// index, its manifest against its entry; nothing is written into `apps`
/// unless all of it holds and `decide` says yes. `forget` is told the folder
/// of a trusted sidecar whose saved answer to run it must not stand.
pub fn install(
    source: &Source,
    entry: &Entry,
    apps: &Path,
    others: &[Project],
    decide: impl FnOnce(&Review) -> bool,
    forget: impl FnOnce(&str, &Path) -> anyhow::Result<()>,
) -> anyhow::Result<PathBuf> {
    entry.check()?;
    std::fs::create_dir_all(apps)?;
    let apps = apps.canonicalize()?;
    let staging = apps.join(format!(".catalog-{}-{}", entry.id, std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir(&staging)?;
    let cleanup = Cleanup(staging.clone());
    for (name, hash) in &entry.files {
        let bytes = read(source, &format!("{}/{name}", entry.id), FILE_LIMIT)?;
        anyhow::ensure!(sha256(&bytes) == *hash, "{}/{name} is not what the index says: it changed after the review", entry.id);
        std::fs::write(staging.join(name), bytes)?;
    }
    let project = Project::load(&staging).with_context(|| format!("the manifest of {}", entry.id))?;
    agrees(&project, entry)?;
    let name = project.name.clone();
    let target = apps.join(&name);
    let old = target.exists().then(|| Record::of(&target).filter(|r| r.id == entry.id)).map(|r| {
        r.with_context(|| format!("there is already an app named {name} in {}, not from a catalog", apps.display()))
    });
    let old = old.transpose()?;
    if let Some(other) = others.iter().find(|p| p.name == name && p.root != target) {
        anyhow::bail!("{name} is the name of an app already installed, in {}", other.root.display());
    }
    let before = old.as_ref().and_then(|_| Project::load(&target).ok());
    let reach_now = reach(&project);
    let added = match &before {
        Some(b) => reach_now.difference(&reach(b)).cloned().collect(),
        None => reach_now.clone(),
    };
    let review = Review {
        entry: entry.clone(),
        catalog: source.name.clone(),
        name: name.clone(),
        installed: old.as_ref().map(|r| r.version.clone()),
        reach: reach_now,
        added,
    };
    anyhow::ensure!(decide(&review), "{} was not installed", entry.id);
    // A saved yes is for the folder: a new sidecar there, or one that reaches more, asks anew.
    if project.trust == Trust::Trusted && (old.is_none() || review.grew()) {
        forget(&name, &target)?;
    }
    let record = Record { catalog: source.name.clone(), id: entry.id.clone(), version: entry.version.clone(), files: entry.files.clone() };
    std::fs::write(staging.join(RECORD), serde_json::to_vec_pretty(&record)?)?;
    if old.is_some() {
        let aside = apps.join(format!(".catalog-old-{}-{}", entry.id, std::process::id()));
        std::fs::rename(&target, &aside)?;
        if let Err(e) = std::fs::rename(&staging, &target) {
            let _ = std::fs::rename(&aside, &target);
            return Err(e.into());
        }
        let _ = std::fs::remove_dir_all(&aside);
    } else {
        std::fs::rename(&staging, &target)?;
    }
    drop(cleanup);
    Ok(target)
}

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A manifest that says what its entry in the index says, and is a sidecar
/// with nothing that runs code of its own.
fn agrees(project: &Project, entry: &Entry) -> anyhow::Result<()> {
    let id = &entry.id;
    anyhow::ensure!(project.id.as_deref() == Some(id.as_str()), "{id}: its manifest goes by another id");
    let matches = Match::of(project).with_context(|| format!("{id}: a sidecar says in [native] which app it is for"))?;
    anyhow::ensure!(matches == entry.matches, "{id}: its manifest is for {matches:?}, the index says {:?}", entry.matches);
    let trust = match project.trust {
        Trust::Confined => "confined",
        Trust::Trusted => "trusted",
        Trust::System => anyhow::bail!("{id}: only what comes with Tessela is system"),
    };
    anyhow::ensure!(trust == entry.trust, "{id}: its manifest says {trust}, the index {}", entry.trust);
    // As written: loading adds what every app has, as the kit's `@tessela`.
    let text = std::fs::read_to_string(project.root.join("tessela.toml"))?;
    let table: toml::Table = toml::from_str(&text)?;
    let code: Vec<_> = ["surfaces", "plugins", "provider", "imports", "themes"].into_iter().filter(|k| table.contains_key(*k)).collect();
    anyhow::ensure!(code.is_empty(), "{id}: a sidecar from a catalog has no code of its own, and this one has {}", code.join(", "));
    anyhow::ensure!(
        project.widgets.iter().all(|w| w.template.is_some()),
        "{id}: a sidecar from a catalog draws its widgets with the kit's templates"
    );
    Ok(())
}

/// The indexes as fetched, each that holds, in the order of the catalogs.
pub fn indexes(sources: &[Source]) -> Vec<(String, Index)> {
    sources
        .iter()
        .filter_map(|s| match cached(s) {
            Ok(index) => Some((s.name.clone(), index)),
            Err(e) => {
                log::debug!("catalog {}: {e:#}", s.name);
                None
            }
        })
        .collect()
}

/// What is installed here, compared now.
pub fn suggestions_here(indexes: &[(String, Index)], apps: &[Project], entries: &[tessela::desktop::DesktopEntry]) -> Vec<Suggestion> {
    let dismissed = dismissed();
    let here = Here {
        entries: entries.iter().filter(|e| !e.hidden && !e.deleted).map(|e| e.id.as_str()).collect(),
        program: &|p: &str| tessela::desktop::find_program(p).is_some(),
        apps,
        dismissed: &dismissed,
    };
    suggest(indexes, &here)
}

const USAGE: &str = "\
tessela catalog                      the catalogs, and what they suggest here
tessela catalog refresh              fetch their indexes again
tessela catalog install <id> [--yes] [--wait]
                                     install a sidecar, once you saw what it reaches
                                     (--wait: wait for Enter at the end, in a terminal of its own)
tessela catalog update               take the updates that reach nothing more
tessela catalog dismiss <id>         do not suggest it again
tessela catalog add <name> <url> <key>
                                     a catalog more: a folder or an https:// URL, and its minisign key
tessela catalog remove <name>        one you added";

pub fn client(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    match args.next().as_deref() {
        None => list(),
        Some("refresh") => {
            let mut failed = 0;
            for s in sources() {
                match refresh(&s) {
                    Ok(index) => println!("{}: {} sidecars", s.name, index.sidecars.len()),
                    Err(e) => {
                        failed += 1;
                        eprintln!("{}: {e:#}", s.name);
                    }
                }
            }
            anyhow::ensure!(failed == 0, "{failed} catalogs were not fetched");
            Ok(())
        }
        Some("install") => {
            let (mut id, mut yes, mut wait) = (None, false, false);
            for a in args {
                match a.as_str() {
                    "--yes" => yes = true,
                    "--wait" => wait = true,
                    _ => id = Some(a),
                }
            }
            let id = id.context("tessela catalog install <id>")?;
            let done = install_here(&id, yes);
            if let Err(e) = &done {
                eprintln!("{e:#}");
            }
            if wait {
                eprint!("\nEnter to close ");
                let _ = std::io::stdin().lock().read_line(&mut String::new());
            }
            done.map_err(|_| anyhow::anyhow!("nothing was installed"))
        }
        Some("update") => update(),
        Some("dismiss") => {
            let id = args.next().context("tessela catalog dismiss <id>")?;
            let file = state_file().context("no home")?;
            let mut all = dismissed();
            all.insert(id);
            let mut lines: Vec<_> = all.into_iter().collect();
            lines.sort();
            std::fs::create_dir_all(file.parent().unwrap())?;
            std::fs::write(&file, lines.join("\n") + "\n")?;
            Ok(())
        }
        Some("add") => {
            let (name, url, key) = (args.next(), args.next(), args.next());
            let (Some(name), Some(url), Some(key)) = (name, url, key) else { anyhow::bail!("tessela catalog add <name> <url> <key>") };
            anyhow::ensure!(valid_name(&name), "a catalog's name is [a-zA-Z0-9_-]");
            minisign_verify::PublicKey::from_base64(key.trim()).map_err(|e| anyhow::anyhow!("'{key}' is not a minisign public key: {e}"))?;
            let dir = data_home().context("no home")?.join("tessela/catalogs");
            std::fs::create_dir_all(&dir)?;
            let file = dir.join(format!("{name}.toml"));
            anyhow::ensure!(!file.exists(), "there is a catalog named {name} already");
            let text = format!("url = {}\nkey = {}\n", toml::Value::from(url), toml::Value::from(key.trim()));
            std::fs::write(&file, text)?;
            let source = sources().into_iter().find(|s| s.name == name).context("the catalog written")?;
            let index = refresh(&source)?;
            println!("{name}: {} sidecars", index.sidecars.len());
            Ok(())
        }
        Some("remove") => {
            let name = args.next().context("tessela catalog remove <name>")?;
            let source = sources().into_iter().find(|s| s.name == name).with_context(|| format!("no catalog named {name}"))?;
            anyhow::ensure!(source.users, "{name} comes with the system: {}", source.file.display());
            std::fs::remove_file(&source.file)?;
            if let Some(dir) = cache_dir(&source) {
                let _ = std::fs::remove_dir_all(dir);
            }
            Ok(())
        }
        Some(other) => anyhow::bail!("unknown command {other}\n{USAGE}"),
    }
}

fn list() -> anyhow::Result<()> {
    let sources = sources();
    if sources.is_empty() {
        println!("No catalogs. To add one: tessela catalog add <name> <url> <key>");
        return Ok(());
    }
    for s in &sources {
        let state = match cached(s) {
            Ok(i) => format!("{} sidecars", i.sidecars.len()),
            Err(e) => format!("{e:#}"),
        };
        println!("{}  {}  ({state})", s.name, s.url);
    }
    let apps = Project::installed();
    let found = suggestions_here(&indexes(&sources), &apps, &tessela::desktop::scan());
    if !found.is_empty() {
        println!("\nFor what is installed here:");
    }
    for s in found {
        let offers = if s.offers.is_empty() { String::new() } else { format!(": {}", s.offers.join(", ")) };
        println!("  {}  {} ({}){offers}", s.id, s.title, s.trust);
    }
    Ok(())
}

/// The entry with an id, from the first catalog that has it: `<catalog>/<id>`
/// for another one's. Fetched first if it never was.
fn find(id: &str) -> anyhow::Result<(Source, Entry)> {
    let (only, id) = id.split_once('/').map_or((None, id), |(c, i)| (Some(c), i));
    for s in sources().into_iter().filter(|s| only.is_none_or(|c| c == s.name)) {
        let index = cached(&s).or_else(|_| refresh(&s));
        if let Some(e) = index.ok().and_then(|i| i.sidecars.into_iter().find(|e| e.id == id)) {
            return Ok((s, e));
        }
    }
    anyhow::bail!("no catalog has {id}")
}

fn install_here(id: &str, yes: bool) -> anyhow::Result<()> {
    let (source, entry) = find(id)?;
    let apps = Project::user_dir().context("no home")?;
    let others = Project::installed();
    let decide = |r: &Review| {
        print!("{}", r.text());
        if yes {
            return true;
        }
        if !std::io::stdin().is_terminal() {
            eprintln!("Nobody here to say yes: to install it anyway, --yes");
            return false;
        }
        print!("{} it? [y/N] ", if r.installed.is_some() { "Update" } else { "Install" });
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().lock().read_line(&mut answer);
        matches!(answer.trim(), "y" | "Y" | "s" | "S" | "yes" | "sim")
    };
    let at = install(&source, &entry, &apps, &others, decide, forget_run)?;
    println!("Installed in {}", at.display());
    if entry.trust == "trusted" {
        println!("The first time it runs, you are asked whether it may run without a sandbox.");
    }
    Ok(())
}

/// The saved answer to whether the app in this folder may run without a
/// sandbox: gone, so that it is asked again. Only the broker keeps it.
fn forget_run(name: &str, root: &Path) -> anyhow::Result<()> {
    use crate::broker::{RUN_UNCONFINED, TESSELA, request, run_scope};
    let ask = serde_json::json!({ "op": "revoke", "app": name, "provider": TESSELA, "permission": RUN_UNCONFINED, "scope": run_scope(root) });
    request(&ask).map(drop).map_err(|e| {
        anyhow::anyhow!("{e}: without the broker, an earlier yes to run {name} without a sandbox could stand for what is new. Nothing was installed")
    })
}

fn update() -> anyhow::Result<()> {
    let apps = Project::user_dir().context("no home")?;
    let others = Project::installed();
    let sources = sources();
    let indexes = indexes(&sources);
    let mut pending = 0;
    for p in &others {
        let Some(record) = Record::of(&p.root) else { continue };
        let Some(entry) = indexes.iter().filter(|(c, _)| *c == record.catalog).flat_map(|(_, i)| &i.sidecars).find(|e| e.id == record.id) else {
            continue;
        };
        if entry.files == record.files {
            continue;
        }
        if !record.intact(&p.root) {
            println!("{}: changed here since it was installed; left as it is", p.name);
            continue;
        }
        let source = sources.iter().find(|s| s.name == record.catalog).expect("an index has its source");
        let mut grew = false;
        let decide = |r: &Review| {
            grew = r.grew() || r.entry.trust != record_trust(&p.trust);
            !grew
        };
        match install(source, entry, &apps, &others, decide, forget_run) {
            Ok(_) => println!("{}: version {} → {}", p.name, record.version, entry.version),
            Err(_) if grew => {
                pending += 1;
                println!("{}: version {} reaches more; to see it and agree: tessela catalog install {}", p.name, entry.version, entry.id);
            }
            Err(e) => println!("{}: {e:#}", p.name),
        }
    }
    if pending > 0 {
        println!("{pending} updates wait for you");
    }
    Ok(())
}

fn record_trust(t: &Trust) -> &'static str {
    match t {
        Trust::Trusted => "trusted",
        _ => "confined",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reviewer's key, and what it signs.
    pub(crate) struct Reviewer(minisign::KeyPair);

    impl Reviewer {
        pub fn new() -> Self {
            Self(minisign::KeyPair::generate_unencrypted_keypair().unwrap())
        }
        pub fn key(&self) -> String {
            self.0.pk.to_base64()
        }
        pub fn sign(&self, bytes: &[u8]) -> String {
            minisign::sign(None, &self.0.sk, bytes, Some("tessela test catalog"), None).unwrap().into_string()
        }
    }

    /// A catalog on disk, its sidecars given as (entry, manifest).
    pub(crate) fn catalog(dir: &Path, reviewer: &Reviewer, sidecars: &[(serde_json::Value, &str)]) -> Source {
        let mut entries = Vec::new();
        for (entry, manifest) in sidecars {
            let mut entry = entry.clone();
            let id = entry["id"].as_str().unwrap().to_string();
            std::fs::create_dir_all(dir.join(&id)).unwrap();
            std::fs::write(dir.join(&id).join("tessela.toml"), manifest).unwrap();
            if entry.get("files").is_none() {
                entry["files"] = serde_json::json!({ "tessela.toml": sha256(manifest.as_bytes()) });
            }
            entries.push(entry);
        }
        let index = serde_json::to_vec(&serde_json::json!({ "catalog": 1, "sidecars": entries })).unwrap();
        std::fs::write(dir.join("index.json"), &index).unwrap();
        std::fs::write(dir.join("index.json.minisig"), reviewer.sign(&index)).unwrap();
        Source { name: "test".into(), url: dir.display().to_string(), key: reviewer.key(), file: dir.join("test.toml"), users: true }
    }

    fn entry(id: &str, matches: serde_json::Value, trust: &str) -> serde_json::Value {
        serde_json::json!({ "id": id, "title": id, "version": "1", "match": matches, "trust": trust, "offers": ["widget: W"] })
    }

    const GH: &str = r#"name = "gh"
id = "cli.github.gh"
trust = "trusted"
[native]
command = "gh"
[[widgets]]
name = "prs"
title = "Meus PRs"
template = "list"
source = { command = ["gh", "pr", "status", "--json", "title"], net = true, every = "5m" }
"#;

    const CALC: &str = r#"name = "calculator"
id = "org.gnome.Calculator"
[native]
desktop = "org.gnome.Calculator"
"#;

    fn read_index(source: &Source) -> anyhow::Result<Index> {
        let index = read(source, "index.json", INDEX_LIMIT)?;
        let signature = String::from_utf8(read(source, "index.json.minisig", 1 << 16)?)?;
        verify(&index, &signature, &source.key)
    }

    #[test]
    fn an_index_holds_only_under_its_catalogs_key() {
        let dir = tempfile::tempdir().unwrap();
        let reviewer = Reviewer::new();
        let source = catalog(dir.path(), &reviewer, &[(entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "trusted"), GH)]);
        let index = read_index(&source).unwrap();
        assert_eq!(index.sidecars[0].matches, Match::Path("gh".into()));

        let other = Source { key: Reviewer::new().key(), ..source.clone() };
        assert!(read_index(&other).unwrap_err().to_string().contains("not signed by the catalog's key"));

        // A byte changed after the signature.
        let mut bytes = std::fs::read(dir.path().join("index.json")).unwrap();
        let at = bytes.iter().position(|b| *b == b'g').unwrap();
        bytes[at] = b'G';
        std::fs::write(dir.path().join("index.json"), bytes).unwrap();
        assert!(read_index(&source).is_err());
    }

    #[test]
    fn an_entry_that_makes_no_sense_is_left_out_and_the_rest_stays() {
        let dir = tempfile::tempdir().unwrap();
        let reviewer = Reviewer::new();
        let mut code = entry("org.example.Code", serde_json::json!({ "desktop": "org.example.Code" }), "trusted");
        code["files"] = serde_json::json!({ "tessela.toml": "00".repeat(32), "main.js": "00".repeat(32) });
        let sidecars = [
            (entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "trusted"), GH),
            // Its id is not the entry's it is for.
            (entry("com.example.Calc", serde_json::json!({ "desktop": "org.gnome.Calculator" }), "confined"), CALC),
            // A kind of match this does not know.
            (entry("org.example.New", serde_json::json!({ "appstream": "org.example.New" }), "confined"), CALC),
            (entry("org.example.Sys", serde_json::json!({ "path": "sys" }), "system"), CALC),
            (code, CALC),
        ];
        let index = read_index(&catalog(dir.path(), &reviewer, &sidecars)).unwrap();
        let ids: Vec<_> = index.sidecars.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["cli.github.gh"]);
    }

    fn project(dir: &Path, manifest: &str) -> Project {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("tessela.toml"), manifest).unwrap();
        Project::load(dir).unwrap()
    }

    #[test]
    fn it_suggests_what_fits_what_is_here_and_nothing_speaks_for() {
        let tmp = tempfile::tempdir().unwrap();
        let reviewer = Reviewer::new();
        let sidecars = [
            (entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "trusted"), GH),
            (entry("org.gnome.Calculator", serde_json::json!({ "desktop": "org.gnome.Calculator" }), "confined"), CALC),
            (entry("com.visualstudio.code", serde_json::json!({ "flatpak": "com.visualstudio.code" }), "confined"), CALC),
            (entry("org.example.btop", serde_json::json!({ "path": "btop" }), "trusted"), GH),
        ];
        let index = read_index(&catalog(&tmp.path().join("c"), &reviewer, &sidecars)).unwrap();
        // A second catalog with an id the first has: the first wins.
        let mut second = index.clone();
        second.sidecars[0].title = "Another".into();
        let indexes = [("one".to_string(), index), ("two".to_string(), second)];
        let none = HashSet::new();
        let ids = |s: Vec<Suggestion>| s.into_iter().map(|s| (s.catalog, s.id)).collect::<Vec<_>>();

        let program = |p: &str| p == "gh" || p == "btop";
        let here = Here { entries: ["org.gnome.Calculator", "firefox"].into(), program: &program, apps: &[], dismissed: &none };
        assert_eq!(
            ids(suggest(&indexes, &here)),
            [("one".into(), "cli.github.gh".into()), ("one".into(), "org.gnome.Calculator".into()), ("one".into(), "org.example.btop".into())]
        );

        // Installed from the catalog, wrapped by hand, or said no to: not again.
        let gh = project(&tmp.path().join("gh"), GH);
        let wrapped = project(&tmp.path().join("calc"), "name = \"mycalc\"\n[native]\ndesktop = \"org.gnome.Calculator\"\n");
        let tui = project(&tmp.path().join("top"), "name = \"top\"\n[native]\ncommand = \"btop\"\nterminal = true\n");
        let apps = [gh, wrapped, tui];
        let here = Here { apps: &apps, ..here };
        assert!(suggest(&indexes, &here).is_empty());
        let no: HashSet<String> = ["cli.github.gh".to_string()].into();
        let here = Here { apps: &[], dismissed: &no, ..here };
        assert_eq!(ids(suggest(&indexes, &here)).len(), 2);
    }

    #[test]
    fn what_it_reaches_is_what_it_runs_reads_writes_and_whether_it_goes_online() {
        let tmp = tempfile::tempdir().unwrap();
        let p = project(
            tmp.path(),
            r#"name = "notes"
id = "org.example.Notes"
trust = "trusted"
[native]
command = "notes"
[[widgets]]
name = "w"
title = "W"
template = "list"
source = { command = ["notes", "list"], reads = ["~/notas"], writes = ["~/notas/.cache"], net = true }
on_item = { run = ["notes", "open", "{id}"] }
[[intents]]
name = "new"
title = "New"
run = ["notes", "new"]
"#,
        );
        let got: Vec<_> = reach(&p).into_iter().collect();
        assert_eq!(
            got,
            [
                "reads: ~/notas",
                "runs without a sandbox, as you",
                "runs: notes list",
                "runs: notes new",
                "runs: notes open {id}",
                "uses the network",
                "writes: ~/notas/.cache",
            ]
        );
    }

    #[test]
    fn installing_checks_the_files_and_keeps_what_was_reviewed() {
        let tmp = tempfile::tempdir().unwrap();
        let reviewer = Reviewer::new();
        let source = catalog(&tmp.path().join("c"), &reviewer, &[(entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "trusted"), GH)]);
        let index = read_index(&source).unwrap();
        let gh = &index.sidecars[0];
        let apps = tmp.path().join("apps");
        let forgot = std::cell::RefCell::new(Vec::new());
        let forget = |name: &str, root: &Path| {
            forgot.borrow_mut().push((name.to_string(), root.to_path_buf()));
            Ok(())
        };

        // Said no: nothing written, nothing forgotten.
        let no = install(&source, gh, &apps, &[], |_| false, forget).unwrap_err();
        assert!(no.to_string().contains("not installed"));
        assert_eq!(std::fs::read_dir(&apps).unwrap().count(), 0);
        assert!(forgot.borrow().is_empty());

        let mut seen = None;
        let at = install(&source, gh, &apps, &[], |r| {
            seen = Some((r.installed.clone(), r.added.clone()));
            true
        }, forget)
        .unwrap();
        let (installed, added) = seen.unwrap();
        assert_eq!(installed, None);
        assert!(added.contains("runs: gh pr status --json title") && added.contains("uses the network"));
        assert_eq!(at, apps.canonicalize().unwrap().join("gh"));
        let record = Record::of(&at).unwrap();
        assert_eq!((record.catalog.as_str(), record.id.as_str()), ("test", "cli.github.gh"));
        assert!(record.intact(&at));
        // A new trusted one: whatever was said of that folder before does not stand.
        assert_eq!(forgot.borrow().as_slice(), [("gh".to_string(), at.clone())]);
        assert_eq!(std::fs::read_dir(&apps).unwrap().count(), 1, "no staging left behind");

        std::fs::write(at.join("tessela.toml"), GH.replace("5m", "1m")).unwrap();
        assert!(!record.intact(&at));
    }

    #[test]
    fn a_file_changed_after_the_review_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let reviewer = Reviewer::new();
        let dir = tmp.path().join("c");
        let source = catalog(&dir, &reviewer, &[(entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "trusted"), GH)]);
        let index = read_index(&source).unwrap();
        std::fs::write(dir.join("cli.github.gh/tessela.toml"), GH.replace("\"status\"", "\"delete\"")).unwrap();
        let apps = tmp.path().join("apps");
        let err = install(&source, &index.sidecars[0], &apps, &[], |_| true, |_, _| Ok(())).unwrap_err();
        assert!(err.to_string().contains("changed after the review"), "{err}");
        assert!(!apps.join("gh").exists());
    }

    #[test]
    fn a_manifest_must_say_what_its_entry_says() {
        let tmp = tempfile::tempdir().unwrap();
        let reviewer = Reviewer::new();
        let apps = tmp.path().join("apps");
        let cases = [
            // The index says it is for gh; it starts another program.
            (entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "trusted"), GH.replace("command = \"gh\"", "command = \"rm\""), "the index says"),
            // The index says confined; it is trusted.
            (entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "confined"), GH.to_string(), "the index confined"),
            // Code of its own.
            (
                entry("org.gnome.Calculator", serde_json::json!({ "desktop": "org.gnome.Calculator" }), "confined"),
                format!("{CALC}[[widgets]]\nname = \"w\"\ntitle = \"W\"\nentry = \"w.tsx\"\n"),
                "templates",
            ),
        ];
        for (i, (e, manifest, why)) in cases.into_iter().enumerate() {
            let source = catalog(&tmp.path().join(format!("c{i}")), &reviewer, &[(e, &manifest)]);
            let index = read_index(&source).unwrap();
            let err = install(&source, &index.sidecars[0], &apps, &[], |_| true, |_, _| Ok(())).unwrap_err();
            assert!(format!("{err:#}").contains(why), "{why}: {err:#}");
        }
        assert_eq!(std::fs::read_dir(&apps).unwrap().count(), 0);
    }

    #[test]
    fn an_update_that_reaches_more_is_asked_and_forgets_the_yes_to_run() {
        let tmp = tempfile::tempdir().unwrap();
        let reviewer = Reviewer::new();
        let apps = tmp.path().join("apps");
        let gh = entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "trusted");
        let source = catalog(&tmp.path().join("c1"), &reviewer, &[(gh.clone(), GH)]);
        let at = install(&source, &read_index(&source).unwrap().sidecars[0], &apps, &[], |_| true, |_, _| Ok(())).unwrap();

        // Only how often: nothing new to agree to, and the yes stands.
        let mut v2 = gh.clone();
        v2["version"] = "2".into();
        let source = catalog(&tmp.path().join("c2"), &reviewer, &[(v2, &GH.replace("5m", "10m"))]);
        let forgot = std::cell::Cell::new(false);
        let mut grew = None;
        install(&source, &read_index(&source).unwrap().sidecars[0], &apps, &[], |r| {
            grew = Some((r.installed.clone(), r.grew()));
            true
        }, |_, _| {
            forgot.set(true);
            Ok(())
        })
        .unwrap();
        assert_eq!(grew, Some((Some("1".into()), false)));
        assert!(!forgot.get());
        assert_eq!(Record::of(&at).unwrap().version, "2");

        // A folder more: asked, and the yes is gone.
        let mut v3 = gh;
        v3["version"] = "3".into();
        let source = catalog(&tmp.path().join("c3"), &reviewer, &[(v3, &GH.replace("net = true", "net = true, reads = [\"~/.config/gh\"]"))]);
        let mut added = None;
        install(&source, &read_index(&source).unwrap().sidecars[0], &apps, &[], |r| {
            added = Some(r.added.clone());
            true
        }, |_, _| {
            forgot.set(true);
            Ok(())
        })
        .unwrap();
        assert_eq!(added.unwrap().into_iter().collect::<Vec<_>>(), ["reads: ~/.config/gh"]);
        assert!(forgot.get());
        assert_eq!(Record::of(&at).unwrap().version, "3");
    }

    #[test]
    fn it_does_not_take_the_place_of_an_app_it_did_not_install() {
        let tmp = tempfile::tempdir().unwrap();
        let reviewer = Reviewer::new();
        let apps = tmp.path().join("apps");
        project(&apps.join("gh"), "name = \"gh\"\n[native]\ncommand = \"gh\"\n");
        let source = catalog(&tmp.path().join("c"), &reviewer, &[(entry("cli.github.gh", serde_json::json!({ "path": "gh" }), "trusted"), GH)]);
        let err = install(&source, &read_index(&source).unwrap().sidecars[0], &apps, &[], |_| true, |_, _| Ok(())).unwrap_err();
        assert!(err.to_string().contains("not from a catalog"), "{err}");

        let elsewhere = project(&tmp.path().join("system/gh"), "name = \"gh\"\n[native]\ncommand = \"gh\"\n");
        std::fs::remove_dir_all(apps.join("gh")).unwrap();
        let err = install(&source, &read_index(&source).unwrap().sidecars[0], &apps, &[elsewhere], |_| true, |_, _| Ok(())).unwrap_err();
        assert!(err.to_string().contains("already installed"), "{err}");
    }

    #[test]
    fn catalogs_come_from_the_first_folder_that_names_them() {
        let tmp = tempfile::tempdir().unwrap();
        let (user, system) = (tmp.path().join("user"), tmp.path().join("system"));
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&system).unwrap();
        std::fs::write(system.join("tessela.toml"), "url = \"https://example.org/c\"\nkey = \"k1\"\n").unwrap();
        std::fs::write(system.join("extra.toml"), "url = \"/srv/c\"\nkey = \"k2\"\n").unwrap();
        std::fs::write(user.join("extra.toml"), "url = \"/home/me/c\"\nkey = \"k3\"\n").unwrap();
        std::fs::write(user.join("bad.toml"), "url = 3\n").unwrap();
        let got = sources_in(&[(user, true), (system, false)]);
        let names: Vec<_> = got.iter().map(|s| (s.name.as_str(), s.url.as_str(), s.users)).collect();
        assert_eq!(names, [("extra", "/home/me/c", true), ("tessela", "https://example.org/c", false)]);
    }
}
