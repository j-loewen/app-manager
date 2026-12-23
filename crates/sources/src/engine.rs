//! The update engine: scans, checks, updates and stores what the user
//! corrected. The UI talks to it through methods and listens to [`Event`]s.
//!
//! Scans and installs are serialized by one operation lock, so a scheduled
//! check never runs while the user updates an app. Reading state and saving
//! overrides do not wait for that lock.

use crate::cargo::Cargo;
use crate::chocolatey::Chocolatey;
use crate::github::{self, GithubClient};
use crate::install;
use crate::merge::{attach, merge};
use crate::npm::Npm;
use crate::ops::{self, OpKind, Operation, Ops, Retry};

mod github_install;
mod lists;
use crate::pip::Pip;
use crate::running::{self, RunningApp};
use crate::scoop::Scoop;
use crate::winget::WinGet;
use am_core::db::{CustomEntry, Db, Export, HistoryEntry};
use am_core::identity::{self, target_for};
use am_core::paths::AppPaths;
use am_core::settings::Settings;
use am_core::source::{InstallOptions, PackageSource, Progress, ProgressFn, SearchHit};
use am_core::{
    GithubBinding, Override, Package, ResolvedApp, SourceKind, UpdatePolicy, UpdateTarget, VersionDetection,
};
use anyhow::Context;
pub use github_install::{
    InstallAs, InstallChoice, InstallPreview, best_new_entry, default_portable_folder, list_choice, plan_install,
};
pub use lists::{folder_vars, github_list_app, list_app_for};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

/// What a notice links to, for the details a short message leaves out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoticeLink {
    #[default]
    None,
    /// The log of one operation.
    Log(u64),
    /// The Operations list (several failed).
    Operations,
}

/// The first line of an error, short enough for a notice; the full text
/// stays in the operation's log.
pub fn brief(message: &str) -> String {
    const MAX: usize = 160;
    let line = message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() <= MAX {
        return line.to_string();
    }
    let cut: String = line.chars().take(MAX).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{}…", cut.trim_end_matches([',', ';', ':']))
}

#[derive(Clone, Debug)]
pub enum Event {
    /// The full, resolved app list.
    Apps(Vec<ResolvedApp>),
    /// An operation started or progressed. `fingerprint` is `None` for scans.
    Progress {
        fingerprint: Option<String>,
        message: String,
        fraction: Option<f32>,
    },
    /// An operation finished.
    Done {
        fingerprint: Option<String>,
    },
    Notice {
        error: bool,
        message: String,
        /// Where the details are: the failed operation's log.
        link: NoticeLink,
    },
    History(Vec<HistoryEntry>),
    Sources(Vec<SourceStatus>),
    /// App icons as image files, by fingerprint (all of them each time).
    Icons(HashMap<String, std::path::PathBuf>),
    /// What starts each app, by fingerprint (all of them each time).
    Launchers(HashMap<String, crate::launch::Target>),
    /// The operations queue changed (the whole list each time).
    Operations(Vec<Operation>),
    /// The lists of apps changed (all of them each time).
    Lists(Vec<am_core::lists::AppList>),
}

#[derive(Clone, Debug)]
pub struct SourceStatus {
    pub kind: SourceKind,
    pub available: bool,
    pub enabled: bool,
}

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

/// Outcome of an update run, by app name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateReport {
    pub updated: Vec<String>,
    /// Installed, but the app still reports the old version until restarted.
    pub pending: Vec<String>,
    pub failed: Vec<String>,
}

/// What a scheduled check found and did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckReport {
    /// Updates still available afterwards: (fingerprint, name, version).
    pub available: Vec<(String, String, String)>,
    /// Automatic updates that ran.
    pub auto: UpdateReport,
}

/// What to do with running apps during an update.
#[derive(Clone, Debug, Default)]
pub struct UpdateOptions {
    /// Fingerprints of apps to close before they are updated.
    pub close: Vec<String>,
    /// Start the closed apps again afterwards.
    pub reopen: bool,
}

/// A downloaded (and verified) release asset, ready to install.
struct Fetched {
    file: std::path::PathBuf,
    version: String,
}

/// How long a closing app gets before it is ended.
const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(6);

#[derive(Default)]
struct State {
    packages: Vec<Package>,
    overrides: HashMap<String, Override>,
    /// Latest version per lookup key (see [`lookup_key`]), or the error.
    latest: HashMap<String, Result<Option<String>, String>>,
    /// Installed versions found by an override's version detection.
    detected: HashMap<String, String>,
    apps: Vec<ResolvedApp>,
    /// Whether each package manager is installed, once checked.
    available: HashMap<SourceKind, bool>,
    /// Updates that installed but are not active yet (the app was running),
    /// by fingerprint → version that was installed.
    pending: HashMap<String, String>,
}

/// True when an update reported success but the app still reports the old
/// version: typically an MSIX or self-updating app that finishes on restart.
pub fn update_is_pending(old: &str, new: &str, target: &str) -> bool {
    am_core::version::is_comparable(target)
        && !am_core::version::is_newer(new, old)
        && am_core::version::is_newer(target, new)
}

pub struct Engine {
    paths: AppPaths,
    db: Mutex<Db>,
    settings: RwLock<Settings>,
    winget: WinGet,
    scoop: Scoop,
    choco: Chocolatey,
    cargo: Cargo,
    npm: Npm,
    pip: Pip,
    github: GithubClient,
    state: Mutex<State>,
    op: tokio::sync::Mutex<()>,
    /// One icon job at a time; a later one finds the earlier one's work cached.
    icon_job: Arc<Mutex<()>>,
    ops: Ops,
    /// When the operations list was last sent, to limit progress updates.
    ops_sent: Mutex<std::time::Instant>,
    sink: EventSink,
    /// The running App Manager's version, for its own entry in the list.
    own_version: RwLock<String>,
}

/// Key under which the latest version of a target is cached; `None` when
/// the scanner already knows the available version.
fn lookup_key(target: &UpdateTarget) -> Option<String> {
    match target {
        UpdateTarget::GitHub(b) => Some(format!("github:{}:{}", b.repo.trim().to_lowercase(), b.include_prereleases)),
        UpdateTarget::WinGet { id, detected: false } => Some(format!("winget:{}", id.to_lowercase())),
        UpdateTarget::Other { kind, id } => Some(format!("{}:{}", kind.label().to_lowercase(), id.to_lowercase())),
        _ => None,
    }
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Expands `%VAR%` environment variables in a path.
/// The override as it applies now: with the GitHub source off, a GitHub
/// link is ignored (but stays stored, for when it is turned on again).
fn effective_override(ov: Option<&Override>, github_enabled: bool) -> Override {
    let mut ov = ov.cloned().unwrap_or_default();
    if !github_enabled && matches!(ov.binding, am_core::SourceBinding::GitHub(_)) {
        ov.binding = am_core::SourceBinding::Auto;
    }
    ov
}

fn expand_env(path: &str) -> String {
    let re = regex::Regex::new(r"%([A-Za-z0-9_()]+)%").expect("valid regex");
    re.replace_all(path, |c: &regex::Captures| std::env::var(&c[1]).unwrap_or_else(|_| c[0].to_string())).into_owned()
}

/// A WinGet update of an app installed for all users: its installer asks
/// for administrator rights.
fn machine_winget(app: &ResolvedApp) -> bool {
    matches!(app.target, UpdateTarget::WinGet { .. }) && app.package.fingerprint.starts_with("arp:machine")
}

/// Loads the GitHub token from Windows Credential Manager. A token still in
/// settings.toml (App Manager 0.2 kept it there) is moved to it.
fn load_token(paths: &AppPaths, mut settings: Settings) -> Settings {
    if !crate::credential::SUPPORTED {
        return settings;
    }
    let target = paths.credential_target("github");
    if settings.github_token.is_empty() {
        settings.github_token = crate::credential::read(&target).unwrap_or_default();
        return settings;
    }
    match crate::credential::write(&target, &settings.github_token) {
        Ok(()) => {
            let on_disk = Settings { github_token: String::new(), ..settings.clone() };
            match on_disk.save(&paths.settings_file()) {
                Ok(()) => tracing::info!("moved the GitHub token to Windows Credential Manager"),
                Err(e) => tracing::warn!("could not remove the GitHub token from the settings file: {e:#}"),
            }
        }
        Err(e) => tracing::warn!("GitHub token stays in the settings file: {e:#}"),
    }
    settings
}

pub fn custom_fingerprint(binding: &GithubBinding) -> Option<String> {
    let (owner, repo) = binding.owner_repo()?;
    Some(format!("github:{}/{}", owner.to_lowercase(), repo.to_lowercase()))
}

impl Engine {
    pub fn new(paths: AppPaths, settings: Settings, sink: EventSink) -> anyhow::Result<Arc<Engine>> {
        let db = Db::open(&paths.database_file()).context("could not open the database")?;
        let settings = load_token(&paths, settings);
        let github = GithubClient::new(&settings.github_token)?;
        let engine = Arc::new(Engine {
            paths,
            db: Mutex::new(db),
            settings: RwLock::new(settings),
            winget: WinGet::default(),
            scoop: Scoop::detect(),
            choco: Chocolatey::default(),
            cargo: Cargo::detect(),
            npm: Npm,
            pip: Pip::default(),
            github,
            state: Mutex::new(State::default()),
            op: tokio::sync::Mutex::new(()),
            icon_job: Arc::new(Mutex::new(())),
            ops: Ops::default(),
            ops_sent: Mutex::new(std::time::Instant::now()),
            sink,
            own_version: RwLock::new(env!("CARGO_PKG_VERSION").to_string()),
        });
        engine.apply_source_options(&engine.settings());
        Ok(engine)
    }

    fn emit(&self, event: Event) {
        (self.sink)(event);
    }

    /// Sends the operations list; progress-only changes at most every
    /// 150 ms, state changes (`force`) always.
    fn emit_ops(&self, force: bool) {
        {
            let mut sent = self.ops_sent.lock().expect("ops_sent lock");
            if !force && sent.elapsed() < std::time::Duration::from_millis(150) {
                return;
            }
            *sent = std::time::Instant::now();
        }
        self.emit(Event::Operations(self.ops.snapshot()));
    }

    /// Queues an operation for an installed app (or returns its active one).
    fn queue_op(&self, fingerprint: &str, kind: OpKind) -> u64 {
        let name = self.app(fingerprint).map(|a| a.name).unwrap_or_else(|| fingerprint.to_string());
        let retry = match kind {
            OpKind::Uninstall => Retry::Uninstall { fingerprint: fingerprint.to_string() },
            _ => Retry::Update { fingerprint: fingerprint.to_string() },
        };
        self.ops.queue(fingerprint, &name, kind, retry)
    }

    /// Cancels a queued operation or a running download.
    pub fn cancel_operation(&self, id: u64) {
        if !self.ops.cancel(id) {
            return;
        }
        self.emit_ops(true);
        // A waiting operation ends here (a running download ends when its
        // work stops), so the app's card stops showing it as queued.
        if let Some(op) = self.ops.snapshot().into_iter().find(|o| o.id == id && o.state == ops::OpState::Cancelled) {
            self.emit(Event::Done { fingerprint: Some(op.key) });
        }
    }

    /// Takes a failed or cancelled operation out of the list and returns
    /// what to run again; the caller starts it (updates go through the UI,
    /// which asks about running apps first).
    pub fn take_retry(&self, id: u64) -> Option<Retry> {
        let retry = self.ops.take_retry(id)?;
        self.emit_ops(true);
        Some(retry)
    }

    pub fn clear_finished_operations(&self) {
        self.ops.clear_finished();
        self.emit_ops(true);
    }

    fn notice(&self, error: bool, message: impl Into<String>) {
        self.emit(Event::Notice { error, message: message.into(), link: NoticeLink::None });
    }

    /// An error notice for a failed operation, with a link to its log.
    fn failure(&self, message: impl Into<String>, op: u64) {
        self.emit(Event::Notice { error: true, message: message.into(), link: NoticeLink::Log(op) });
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Db> {
        self.db.lock().expect("db lock")
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("state lock")
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().expect("settings lock").clone()
    }

    pub fn save_settings(&self, settings: Settings) {
        self.github.set_token(&settings.github_token);
        // On Windows the token goes to Credential Manager, not the file.
        let mut on_disk = settings.clone();
        if crate::credential::SUPPORTED {
            match crate::credential::write(&self.paths.credential_target("github"), &settings.github_token) {
                Ok(()) => on_disk.github_token.clear(),
                Err(e) => self.notice(true, format!("GitHub token: {e:#}. It is kept in the settings file.")),
            }
        }
        if let Err(e) = on_disk.save(&self.paths.settings_file()) {
            self.notice(true, format!("Could not save settings: {e:#}"));
        }
        self.apply_source_options(&settings);
        *self.settings.write().expect("settings lock") = settings;
        self.resolve_all();
        self.emit_sources();
    }

    /// Hands the per-source options to the package managers.
    fn apply_source_options(&self, settings: &Settings) {
        self.scoop.set_update_buckets(settings.scoop_update_buckets);
        self.choco.set_prereleases(settings.chocolatey_prereleases);
    }

    /// The running App Manager's version (a test build can pretend to be
    /// older); its own entry in the list shows it.
    pub fn set_own_version(&self, version: &str) {
        *self.own_version.write().expect("version lock") = version.to_string();
        self.resolve_all();
    }

    fn own_version(&self) -> String {
        self.own_version.read().expect("version lock").clone()
    }

    /// The GitHub client (App Manager's own updates use it too).
    pub fn github(&self) -> &GithubClient {
        &self.github
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn apps(&self) -> Vec<ResolvedApp> {
        self.state().apps.clone()
    }

    pub fn app(&self, fingerprint: &str) -> Option<ResolvedApp> {
        self.state().apps.iter().find(|a| a.package.fingerprint == fingerprint).cloned()
    }

    /// Shows the apps from the last scan right away.
    pub fn load_cached(&self) {
        let (overrides, snapshot) = {
            let db = self.db();
            (db.overrides().unwrap_or_default(), db.snapshot().unwrap_or_default())
        };
        {
            let mut st = self.state();
            st.overrides = overrides;
            st.packages = snapshot;
        }
        self.resolve_all();
        self.emit_history();
        self.emit_lists();
        self.load_icons();
    }

    /// Finds the icons of the scanned apps on a thread (extracting new ones
    /// takes a moment) and publishes them.
    fn load_icons(&self) {
        let packages = self.state().packages.clone();
        let dir = self.paths.cache_dir.join("icons");
        let (sink, job) = (self.sink.clone(), self.icon_job.clone());
        std::thread::spawn(move || {
            let _one_at_a_time = job.lock().unwrap_or_else(|e| e.into_inner());
            let started = std::time::Instant::now();
            let (msix, shortcuts) = (crate::icons::msix_packages(), crate::icons::Shortcuts::start_menu());
            let icons = crate::icons::resolve_with(&packages, &dir, &msix, &shortcuts);
            let launchers = crate::launch::targets(&packages, &msix, &shortcuts);
            for (fp, target) in &launchers {
                tracing::debug!("start {fp}: {target:?}");
            }
            tracing::info!(
                "{} app icons, {} startable apps in {} ms",
                icons.len(),
                launchers.len(),
                started.elapsed().as_millis()
            );
            sink(Event::Icons(icons));
            sink(Event::Launchers(launchers));
        });
    }

    /// Applies overrides to the current packages and publishes the result.
    fn resolve_all(&self) {
        let settings = self.settings();
        let apps = {
            let mut st = self.state();
            let apps: Vec<ResolvedApp> = st
                .packages
                .iter()
                .filter(|p| settings.show_msix || !p.fingerprint.starts_with("msix:"))
                // Apps added from GitHub only exist through the GitHub source.
                .filter(|p| settings.github_enabled || p.source != SourceKind::GitHub)
                .map(|p| {
                    let ov = effective_override(st.overrides.get(&p.fingerprint), settings.github_enabled);
                    let target = target_for(p, &ov);
                    let lookup = lookup_key(&target).and_then(|k| st.latest.get(&k).cloned());
                    let installed = match &ov.version_detection {
                        VersionDetection::Auto => None,
                        VersionDetection::LastInstalled => ov.last_installed_version.clone(),
                        _ => st.detected.get(&p.fingerprint).cloned(),
                    };
                    let available = lookup.clone().and_then(|r| r.ok().flatten());
                    let auto = settings.auto_install(target.kind());
                    let mut app = identity::resolve(p, &ov, installed, available.clone(), auto);
                    // App Manager's own entry: the running version, whatever
                    // installed it (the self-update records nothing there).
                    if Engine::is_self(&app) {
                        let own = Some(self.own_version());
                        app = identity::resolve(p, &ov, own, available, auto);
                    }
                    app.check_error = match lookup {
                        Some(Err(e)) => Some(e),
                        Some(Ok(None)) if matches!(target, UpdateTarget::GitHub(_)) => Some("no release found".into()),
                        Some(Ok(None)) if matches!(target, UpdateTarget::Other { .. }) => {
                            Some(format!("{} has no package {}", target.kind().label(), target.id()))
                        }
                        _ => None,
                    };
                    if let Some(version) = st.pending.get(&p.fingerprint)
                        && am_core::version::is_newer(version, &app.installed_version)
                    {
                        // Installed already; running it again would not help.
                        app.has_update = false;
                        app.note = Some(format!("Update to {version} installed — restart {} to finish", app.name));
                    }
                    app
                })
                .collect();
            // Drop pending entries that are active now.
            st.pending.retain(|fp, version| {
                apps.iter()
                    .any(|a| &a.package.fingerprint == fp && am_core::version::is_newer(version, &a.installed_version))
            });
            st.apps = apps.clone();
            apps
        };
        self.emit(Event::Apps(apps));
    }

    fn emit_history(&self) {
        match self.db().history(500) {
            Ok(h) => self.emit(Event::History(h)),
            Err(e) => tracing::warn!("could not read history: {e:#}"),
        }
    }

    fn emit_sources(&self) {
        let settings = self.settings();
        let available = self.state().available.clone();
        let status = |kind: SourceKind, enabled: bool| SourceStatus {
            kind,
            available: available.get(&kind).copied().unwrap_or(false),
            enabled,
        };
        self.emit(Event::Sources(vec![
            status(SourceKind::WinGet, settings.winget_enabled),
            status(SourceKind::Scoop, settings.scoop_enabled),
            status(SourceKind::Chocolatey, settings.chocolatey_enabled),
            status(SourceKind::Cargo, settings.cargo_enabled),
            status(SourceKind::Npm, settings.npm_enabled),
            status(SourceKind::Pip, settings.pip_enabled),
            SourceStatus { kind: SourceKind::GitHub, available: true, enabled: settings.github_enabled },
        ]));
    }

    /// The package manager behind a source kind.
    fn manager(&self, kind: SourceKind) -> Option<&dyn PackageSource> {
        match kind {
            SourceKind::WinGet | SourceKind::MsStore => Some(&self.winget),
            SourceKind::Scoop => Some(&self.scoop),
            SourceKind::Chocolatey => Some(&self.choco),
            SourceKind::Cargo => Some(&self.cargo),
            SourceKind::Npm => Some(&self.npm),
            SourceKind::Pip => Some(&self.pip),
            _ => None,
        }
    }

    /// Whether updating an app shows an administrator prompt.
    async fn needs_admin(&self, fingerprint: &str) -> bool {
        match self.app(fingerprint).map(|a| a.target) {
            Some(UpdateTarget::Other { kind, id }) => match self.manager(kind) {
                Some(manager) => manager.needs_admin(&id).await,
                None => false,
            },
            _ => false,
        }
    }

    /// Lists a package manager's packages; empty when it is missing or off.
    async fn scan_source(&self, source: &dyn PackageSource, enabled: bool) -> Vec<Package> {
        if !cfg!(windows) {
            return Vec::new();
        }
        let kind = source.kind();
        let known = self.state().available.get(&kind).copied();
        let available = match known {
            Some(a) => a,
            None => source.is_available().await,
        };
        self.state().available.insert(kind, available);
        if !available || !enabled {
            return Vec::new();
        }
        match source.list_installed().await {
            Ok(packages) => packages,
            Err(e) => {
                self.notice(true, format!("{}: {e:#}", kind.label()));
                Vec::new()
            }
        }
    }

    fn progress_fn(self: &Arc<Self>, fingerprint: Option<String>) -> ProgressFn {
        let me = Arc::downgrade(self);
        Arc::new(move |p: Progress| {
            if let Some(me) = me.upgrade() {
                if let Some(fp) = &fingerprint {
                    match me.ops.progress(fp, &p.message, p.fraction) {
                        ops::Change::Step => me.emit_ops(true),
                        ops::Change::Progress => me.emit_ops(false),
                        ops::Change::None => {}
                    }
                }
                me.emit(Event::Progress { fingerprint: fingerprint.clone(), message: p.message, fraction: p.fraction });
            }
        })
    }

    /// Scans installed apps and checks every source for updates.
    pub async fn refresh(self: &Arc<Self>) {
        let _guard = self.op.lock().await;
        self.refresh_locked().await;
    }

    async fn refresh_locked(self: &Arc<Self>) {
        let progress = self.progress_fn(None);
        progress(Progress { message: "Scanning installed apps…".into(), fraction: None });
        if let Err(e) = self.scan().await {
            self.notice(true, format!("Scan failed: {e:#}"));
        }
        self.load_icons();
        progress(Progress { message: "Checking for updates…".into(), fraction: None });
        self.check_targets(None).await;
        self.detect_versions().await;
        self.resolve_all();
        self.emit_sources();
        self.emit(Event::Done { fingerprint: None });
    }

    async fn scan(&self) -> anyhow::Result<()> {
        let settings = self.settings();
        // The registry and every package manager are read at the same time.
        let (registry, winget_pkgs, choco_pkgs, scoop_pkgs, cargo_pkgs, npm_pkgs, pip_pkgs) = tokio::join!(
            scan_registry(),
            self.scan_source(&self.winget, settings.winget_enabled),
            self.scan_source(&self.choco, settings.chocolatey_enabled),
            self.scan_source(&self.scoop, settings.scoop_enabled),
            self.scan_source(&self.cargo, settings.cargo_enabled),
            self.scan_source(&self.npm, settings.npm_enabled),
            self.scan_source(&self.pip, settings.pip_enabled),
        );
        let mut packages = merge(registry, winget_pkgs);
        for managed in [choco_pkgs, scoop_pkgs, cargo_pkgs, npm_pkgs, pip_pkgs] {
            packages = attach(packages, managed);
        }

        // User-added GitHub apps that are not in the registry.
        let (custom, overrides) = {
            let db = self.db();
            (db.custom_entries()?, db.overrides()?)
        };
        for entry in custom {
            if packages.iter().any(|p| p.fingerprint == entry.fingerprint) {
                continue;
            }
            let ov = overrides.get(&entry.fingerprint);
            let repo = entry.fingerprint.trim_start_matches("github:").to_string();
            packages.push(Package {
                fingerprint: entry.fingerprint.clone(),
                name: entry.name.clone(),
                installed_version: ov.and_then(|o| o.last_installed_version.clone()).unwrap_or_default(),
                source: SourceKind::GitHub,
                source_id: repo,
                install_location: ov.and_then(|o| match &o.binding {
                    am_core::SourceBinding::GitHub(b) => b.method.target_dir().map(PathBuf::from),
                    _ => None,
                }),
                ..Default::default()
            });
        }
        packages.sort_by_key(|p| p.name.to_lowercase());
        if let Err(e) = self.db().save_snapshot(&packages) {
            tracing::warn!("could not save snapshot: {e:#}");
        }
        let mut st = self.state();
        st.packages = packages;
        st.overrides = overrides;
        Ok(())
    }

    /// Looks up the latest version for every target the scanners cannot
    /// answer (GitHub repos, WinGet ids the user picked). `only` limits the
    /// lookup to one app.
    async fn check_targets(&self, only: Option<&str>) {
        let github_enabled = self.settings().github_enabled;
        let targets: Vec<(String, UpdateTarget)> = {
            let st = self.state();
            let mut seen = std::collections::HashSet::new();
            st.packages
                .iter()
                .filter(|p| only.is_none_or(|fp| p.fingerprint == fp))
                .filter_map(|p| {
                    let ov = effective_override(st.overrides.get(&p.fingerprint), github_enabled);
                    if ov.policy == UpdatePolicy::Ignore {
                        return None;
                    }
                    let target = target_for(p, &ov);
                    if target.uses_detected_availability(p) {
                        return None;
                    }
                    let key = lookup_key(&target)?;
                    seen.insert(key.clone()).then_some((key, target))
                })
                .collect()
        };
        let lookups = targets.into_iter().map(|(key, target)| async move {
            let result = match &target {
                UpdateTarget::GitHub(b) => self.github.latest(b).await.map(|r| r.map(|r| r.version())),
                UpdateTarget::WinGet { id, .. } => self.winget.latest_version(id).await,
                UpdateTarget::Other { kind, id } => match self.manager(*kind) {
                    Some(manager) => manager.latest_version(id).await,
                    None => Ok(None),
                },
                _ => Ok(None),
            };
            (key, result.map_err(|e| format!("{e:#}")))
        });
        // A handful at a time keeps GitHub and WinGet happy.
        let mut results = Vec::new();
        let lookups: Vec<_> = lookups.collect();
        let mut iter = lookups.into_iter();
        loop {
            let batch: Vec<_> = iter.by_ref().take(6).collect();
            if batch.is_empty() {
                break;
            }
            results.extend(join_all(batch).await);
        }
        let errors: Vec<String> = results.iter().filter_map(|(_, r)| r.as_ref().err().cloned()).collect();
        if errors.iter().any(|e| e.contains("rate limit")) {
            self.notice(true, "GitHub API rate limit reached. Add a GitHub token in Settings.");
        }
        let mut st = self.state();
        for (key, result) in results {
            st.latest.insert(key, result);
        }
    }

    async fn detect_versions(&self) {
        let jobs: Vec<(String, VersionDetection)> = {
            let st = self.state();
            st.packages
                .iter()
                .filter_map(|p| {
                    let ov = st.overrides.get(&p.fingerprint)?;
                    matches!(
                        ov.version_detection,
                        VersionDetection::FileVersion { .. } | VersionDetection::Command { .. }
                    )
                    .then(|| (p.fingerprint.clone(), ov.version_detection.clone()))
                })
                .collect()
        };
        for (fp, detection) in jobs {
            let result = match &detection {
                VersionDetection::FileVersion { path } => install::file_version(Path::new(&expand_env(path))).await,
                VersionDetection::Command { command, regex } => {
                    install::command_version(&expand_env(command), regex).await
                }
                _ => Ok(None),
            };
            let mut st = self.state();
            match result {
                Ok(Some(v)) => {
                    st.detected.insert(fp, v);
                }
                Ok(None) => {
                    st.detected.remove(&fp);
                }
                Err(e) => {
                    tracing::warn!("version detection for {fp} failed: {e:#}");
                    st.detected.remove(&fp);
                }
            }
        }
    }

    /// The scheduled check: refresh, then install updates of apps set to
    /// update automatically.
    pub async fn scheduled_check(self: &Arc<Self>) -> CheckReport {
        let _guard = self.op.lock().await;
        self.refresh_locked().await;
        let auto: Vec<String> = self
            .state()
            .apps
            .iter()
            .filter(|a| a.has_update && a.auto_update)
            .map(|a| a.package.fingerprint.clone())
            .collect();
        // Nobody is there to confirm closing an app: leave running apps for
        // the next check.
        let busy = self.running(&auto);
        let auto: Vec<String> = auto.into_iter().filter(|fp| !busy.iter().any(|r| &r.fingerprint == fp)).collect();
        if !busy.is_empty() {
            let names: Vec<&str> = busy.iter().map(|r| r.name.as_str()).collect();
            tracing::info!("auto-update skipped running apps: {}", names.join(", "));
            self.notice(false, format!("Not updated automatically while running: {}.", names.join(", ")));
        }
        // Nobody is there to approve an administrator prompt either.
        let (mut ready, mut needs_admin) = (Vec::new(), Vec::new());
        for fp in auto {
            if self.needs_admin(&fp).await {
                needs_admin.push(fp);
            } else {
                ready.push(fp);
            }
        }
        let auto = ready;
        if !needs_admin.is_empty() {
            let names: Vec<String> = needs_admin.iter().filter_map(|fp| self.app(fp)).map(|a| a.name).collect();
            self.notice(
                false,
                format!("These updates need administrator approval; update them from the list: {}.", names.join(", ")),
            );
        }
        let auto = if auto.is_empty() {
            UpdateReport::default()
        } else {
            let op_ids = self.queue_updates(&auto);
            self.update_locked(&auto, &op_ids, "auto-update", &UpdateOptions::default()).await
        };
        let available = self
            .state()
            .apps
            .iter()
            .filter(|a| a.has_update)
            .map(|a| {
                let version = a.available_version.clone().unwrap_or_default();
                (a.package.fingerprint.clone(), a.name.clone(), version)
            })
            .collect();
        CheckReport { available, auto }
    }

    /// The apps among `fingerprints` that have processes running.
    pub fn running(&self, fingerprints: &[String]) -> Vec<RunningApp> {
        let apps: Vec<ResolvedApp> = {
            let st = self.state();
            fingerprints
                .iter()
                .filter_map(|fp| st.apps.iter().find(|a| &a.package.fingerprint == fp).cloned())
                .collect()
        };
        if apps.is_empty() {
            return Vec::new();
        }
        let procs = running::snapshot();
        apps.iter()
            .filter_map(|app| {
                let processes = running::matching(app, &procs);
                (!processes.is_empty()).then(|| RunningApp {
                    fingerprint: app.package.fingerprint.clone(),
                    name: app.name.clone(),
                    processes,
                })
            })
            .collect()
    }

    /// Apps "Update all" would update.
    pub fn update_candidates(&self) -> Vec<String> {
        self.state()
            .apps
            .iter()
            .filter(|a| a.has_update && !a.over.hidden)
            .map(|a| a.package.fingerprint.clone())
            .collect()
    }

    /// Whether any app is set to update automatically on its own.
    pub fn has_auto_apps(&self) -> bool {
        let sources_auto =
            self.settings().source_updates.values().any(|u| *u == am_core::settings::SourceUpdates::Automatic);
        sources_auto || self.state().overrides.values().any(|o| o.policy == UpdatePolicy::Auto)
    }

    /// Updates the given apps one after another, then rescans.
    pub async fn update(self: &Arc<Self>, fingerprints: Vec<String>) {
        self.update_with(fingerprints, UpdateOptions::default()).await;
    }

    /// Updates the given apps, closing the ones listed in `options` first.
    pub async fn update_with(self: &Arc<Self>, fingerprints: Vec<String>, options: UpdateOptions) {
        // Apps already queued or updating are not updated twice. The running
        // App Manager cannot replace its own files: it updates itself.
        let fingerprints: Vec<String> = fingerprints
            .into_iter()
            .filter(|fp| self.ops.active(fp).is_none())
            .filter(|fp| {
                let own = self.app(fp).is_some_and(|a| Engine::is_self(&a));
                if own {
                    tracing::info!("{fp} is this App Manager: left to the self-update");
                }
                !own
            })
            .collect();
        if fingerprints.is_empty() {
            return;
        }
        let op_ids = self.queue_updates(&fingerprints);
        let _guard = self.op.lock().await;
        self.update_locked(&fingerprints, &op_ids, "update", &options).await;
    }

    /// Updates every app that has an update and is not ignored.
    pub async fn update_all(self: &Arc<Self>) {
        let fps = self.update_candidates();
        if fps.is_empty() {
            self.notice(false, "Everything is up to date.");
            return;
        }
        self.update(fps).await;
    }

    /// Queues an update operation per app, by fingerprint.
    fn queue_updates(&self, fingerprints: &[String]) -> HashMap<String, u64> {
        let ids = fingerprints.iter().map(|fp| (fp.clone(), self.queue_op(fp, OpKind::Update))).collect();
        self.emit_ops(true);
        ids
    }

    async fn update_locked(
        self: &Arc<Self>,
        fingerprints: &[String],
        op_ids: &HashMap<String, u64>,
        action: &str,
        options: &UpdateOptions,
    ) -> UpdateReport {
        let mut report = UpdateReport::default();
        let mut done: Vec<(ResolvedApp, String)> = Vec::new();
        let mut failed: Vec<(String, String, u64)> = Vec::new();
        let mut to_reopen: Vec<std::path::PathBuf> = Vec::new();
        // Apps the user cancelled while they waited are skipped.
        let mut apps: Vec<ResolvedApp> = Vec::new();
        for fp in fingerprints {
            let Some(&id) = op_ids.get(fp) else { continue };
            if !self.ops.is_queued(id) {
                self.emit(Event::Done { fingerprint: Some(fp.clone()) });
                continue;
            }
            match self.app(fp) {
                Some(app) => apps.push(app),
                None => self.ops.finish(id, Err(&anyhow::anyhow!("the app is no longer in the list"))),
            }
        }
        self.emit_ops(true);
        let op_of = |app: &ResolvedApp| op_ids.get(&app.package.fingerprint).copied().unwrap_or_default();
        for app in &apps {
            self.progress_fn(Some(app.package.fingerprint.clone()))(Progress {
                message: "Waiting…".into(),
                fraction: None,
            });
        }

        // Scoop and Chocolatey get all their apps in one call (Chocolatey then
        // asks for administrator rights once); WinGet and GitHub go one by one.
        // WinGet apps installed for all users each show an administrator
        // prompt, so two or more of them run together, with one prompt.
        let elevate_winget =
            cfg!(windows) && !crate::process::is_elevated() && apps.iter().filter(|a| machine_winget(a)).count() >= 2;
        let mut batches: Vec<(SourceKind, Vec<ResolvedApp>)> = Vec::new();
        let mut single = Vec::new();
        for app in apps {
            let kind = match &app.target {
                UpdateTarget::Other { kind, .. } if self.manager(*kind).is_some() => *kind,
                UpdateTarget::WinGet { .. } if elevate_winget && machine_winget(&app) => SourceKind::WinGet,
                _ => {
                    single.push(app);
                    continue;
                }
            };
            match batches.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, list)) => list.push(app),
                None => batches.push((kind, vec![app])),
            }
        }
        for (kind, apps) in batches {
            let mut ready = Vec::new();
            for app in apps {
                if !self.ops.start(op_of(&app)) {
                    self.emit(Event::Done { fingerprint: Some(app.package.fingerprint.clone()) });
                    continue;
                }
                self.emit_ops(true);
                match self.close_for_update(&app, options, &mut to_reopen).await {
                    Ok(()) => ready.push(app),
                    Err(message) => {
                        self.record_failure(&app, op_of(&app), action, &message, &mut failed);
                        self.emit(Event::Done { fingerprint: Some(app.package.fingerprint.clone()) });
                    }
                }
            }
            if ready.is_empty() {
                continue;
            }
            let mut ids: Vec<String> = Vec::new();
            for id in ready.iter().map(|a| a.target.id()) {
                if !ids.iter().any(|i| i.eq_ignore_ascii_case(&id)) {
                    ids.push(id);
                }
            }
            let sinks: Vec<ProgressFn> =
                ready.iter().map(|a| self.progress_fn(Some(a.package.fingerprint.clone()))).collect();
            let progress: ProgressFn = Arc::new(move |p: Progress| {
                for sink in &sinks {
                    sink(p.clone());
                }
            });
            let results = if kind == SourceKind::WinGet {
                let per_id: Vec<ProgressFn> = ids
                    .iter()
                    .map(|id| {
                        let sinks: Vec<ProgressFn> = ready
                            .iter()
                            .filter(|a| a.target.id().eq_ignore_ascii_case(id))
                            .map(|a| self.progress_fn(Some(a.package.fingerprint.clone())))
                            .collect();
                        Arc::new(move |p: Progress| {
                            for sink in &sinks {
                                sink(p.clone());
                            }
                        }) as ProgressFn
                    })
                    .collect();
                self.winget.update_elevated(&ids, &per_id).await
            } else {
                let Some(manager) = self.manager(kind) else { continue };
                manager.update_many(&ids, progress).await
            };
            for app in ready {
                let id = app.target.id();
                match ids.iter().position(|i| i.eq_ignore_ascii_case(&id)).and_then(|i| results.get(i)) {
                    Some(Ok(())) => {
                        let version = app.available_version.clone().unwrap_or_default();
                        self.ops.finish(op_of(&app), Ok(String::new()));
                        done.push((app.clone(), version));
                    }
                    Some(Err(e)) => self.record_failure(&app, op_of(&app), action, &format!("{e:#}"), &mut failed),
                    None => self.record_failure(
                        &app,
                        op_of(&app),
                        action,
                        "no result from the package manager",
                        &mut failed,
                    ),
                }
                self.emit(Event::Done { fingerprint: Some(app.package.fingerprint.clone()) });
            }
            self.emit_ops(true);
        }

        let mut started = Vec::new();
        for app in single {
            if self.ops.start(op_of(&app)) {
                started.push(app);
            } else {
                self.emit(Event::Done { fingerprint: Some(app.package.fingerprint.clone()) });
            }
        }
        self.emit_ops(true);
        // GitHub downloads run side by side (three at a time) and can be
        // cancelled; the installers then run one after another.
        let mut fetched: HashMap<String, anyhow::Result<Fetched>> = HashMap::new();
        {
            let downloads: Vec<_> = started
                .iter()
                .filter_map(|app| match &app.target {
                    UpdateTarget::GitHub(binding) => Some((app, binding)),
                    _ => None,
                })
                .map(|(app, binding)| {
                    let id = op_of(app);
                    let fp = app.package.fingerprint.clone();
                    async move {
                        self.ops.set_cancellable(id, true);
                        self.emit_ops(true);
                        let work = self.fetch_github(binding, self.progress_fn(Some(fp.clone())));
                        let result = ops::cancellable(self.ops.cancel_signal(id), work).await;
                        self.ops.set_cancellable(id, false);
                        self.emit_ops(true);
                        (fp, result)
                    }
                })
                .collect();
            let mut downloads = downloads.into_iter();
            loop {
                let batch: Vec<_> = downloads.by_ref().take(3).collect();
                if batch.is_empty() {
                    break;
                }
                fetched.extend(join_all(batch).await);
            }
        }
        for app in started {
            let fp = app.package.fingerprint.clone();
            let id = op_of(&app);
            let download = fetched.remove(&fp);
            if let Some(Err(e)) = &download
                && ops::is_cancelled(e)
            {
                self.ops.finish(id, Err(e));
                self.emit_ops(true);
                self.emit(Event::Done { fingerprint: Some(fp) });
                continue;
            }
            if let Err(message) = self.close_for_update(&app, options, &mut to_reopen).await {
                self.record_failure(&app, id, action, &message, &mut failed);
                self.emit(Event::Done { fingerprint: Some(fp) });
                continue;
            }
            let progress = self.progress_fn(Some(fp.clone()));
            let result = match (download, &app.target) {
                (Some(download), UpdateTarget::GitHub(binding)) => match download {
                    Ok(download) => self.apply_github(&app, binding, download, progress).await,
                    Err(e) => Err(e),
                },
                _ => self.update_one(&app, progress).await,
            };
            match result {
                Ok(version) => {
                    self.ops.finish(id, Ok(String::new()));
                    done.push((app, version));
                }
                Err(e) => self.record_failure(&app, id, action, &format!("{e:#}"), &mut failed),
            }
            self.emit(Event::Done { fingerprint: Some(fp) });
            self.emit_ops(true);
        }

        // Rescan and check that the new versions are really there: installers
        // and WinGet can report success while the app still runs the old one.
        self.refresh_locked().await;
        let mut ok = 0;
        let mut pending = Vec::new();
        for (app, version) in &done {
            let now = self.app(app.fingerprint()).map(|a| a.installed_version).unwrap_or_default();
            if update_is_pending(&app.installed_version, &now, version) {
                let message = format!(
                    "Installed, but {} still reports version {now}. Close or restart it to finish the update.",
                    app.name
                );
                self.add_history(app, action, version, true, &message);
                self.ops.annotate(op_of(app), &message);
                self.state().pending.insert(app.package.fingerprint.clone(), version.clone());
                pending.push(app.name.clone());
            } else {
                self.add_history(app, action, version, true, "");
                report.updated.push(app.name.clone());
                ok += 1;
            }
        }
        if !pending.is_empty() {
            self.resolve_all();
        }
        self.emit_history();
        self.emit_ops(true);

        let reopen_errors = running::reopen(&to_reopen).await;
        if !reopen_errors.is_empty() {
            tracing::warn!("could not reopen: {}", reopen_errors.join("; "));
        }

        let mut parts = Vec::new();
        if ok > 0 {
            parts.push(format!("{ok} app(s) updated."));
        }
        if !pending.is_empty() {
            parts.push(format!("Restart {} to finish the update.", pending.join(", ")));
        }
        let link = match failed.as_slice() {
            [] => NoticeLink::None,
            [(name, message, op)] => {
                parts.push(format!("{name} could not be updated: {}", brief(message)));
                NoticeLink::Log(*op)
            }
            many => {
                let names: Vec<&str> = many.iter().map(|(name, _, _)| name.as_str()).collect();
                parts.push(format!("{} updates failed: {}.", many.len(), names.join(", ")));
                NoticeLink::Operations
            }
        };
        if !reopen_errors.is_empty() {
            parts.push(format!("Could not start again: {}.", reopen_errors.join("; ")));
        }
        if !parts.is_empty() {
            self.emit(Event::Notice { error: !failed.is_empty(), message: parts.join(" "), link });
        }
        report.pending = pending;
        report.failed = failed.into_iter().map(|(name, _, _)| name).collect();
        report
    }

    /// Closes the app first when the user asked for it, and remembers what to
    /// start again afterwards.
    async fn close_for_update(
        self: &Arc<Self>,
        app: &ResolvedApp,
        options: &UpdateOptions,
        to_reopen: &mut Vec<std::path::PathBuf>,
    ) -> Result<(), String> {
        let fp = &app.package.fingerprint;
        if !options.close.contains(fp) {
            return Ok(());
        }
        // Look again: the app may have been closed or started meanwhile.
        let Some(running) = self.running(std::slice::from_ref(fp)).into_iter().next() else { return Ok(()) };
        let progress = self.progress_fn(Some(fp.clone()));
        progress(Progress { message: format!("Closing {}…", app.name), fraction: None });
        running::close(&running, CLOSE_GRACE).await.map_err(|e| format!("{e:#}"))?;
        if options.reopen {
            to_reopen.extend(running.main_executables());
        }
        Ok(())
    }

    fn record_failure(
        &self,
        app: &ResolvedApp,
        op: u64,
        action: &str,
        message: &str,
        failed: &mut Vec<(String, String, u64)>,
    ) {
        self.ops.finish(op, Err(&anyhow::anyhow!("{message}")));
        self.add_history(app, action, &app.available_version.clone().unwrap_or_default(), false, message);
        failed.push((app.name.clone(), message.to_string(), op));
    }

    /// Adds something that is not an operation on an installed app (autostart
    /// changes) to the history. Without an error, the history shows `detail`.
    pub fn record(&self, key: &str, app: &str, action: &str, detail: &str, error: Option<&anyhow::Error>) {
        let entry = HistoryEntry {
            id: 0,
            time: now(),
            fingerprint: format!("autostart:{key}"),
            app: app.into(),
            action: action.into(),
            from_version: String::new(),
            to_version: String::new(),
            success: error.is_none(),
            message: error.map_or_else(|| detail.to_string(), |e| format!("{e:#}")),
        };
        if let Err(e) = self.db().add_history(&entry) {
            tracing::warn!("could not write history: {e:#}");
        }
        self.emit_history();
    }

    fn add_history(&self, app: &ResolvedApp, action: &str, to: &str, success: bool, message: &str) {
        let entry = HistoryEntry {
            id: 0,
            time: now(),
            fingerprint: app.package.fingerprint.clone(),
            app: app.name.clone(),
            action: action.into(),
            from_version: app.installed_version.clone(),
            to_version: to.into(),
            success,
            message: message.into(),
        };
        if let Err(e) = self.db().add_history(&entry) {
            tracing::warn!("could not write history: {e:#}");
        }
    }

    /// Updates one app from its resolved target; returns the new version.
    async fn update_one(&self, app: &ResolvedApp, progress: ProgressFn) -> anyhow::Result<String> {
        match &app.target {
            UpdateTarget::WinGet { id, .. } | UpdateTarget::MsStore { id } => {
                self.winget.update(id, progress).await?;
                Ok(app.available_version.clone().unwrap_or_default())
            }
            UpdateTarget::GitHub(binding) => self.install_github(app, binding, progress).await,
            UpdateTarget::None => anyhow::bail!("{} has no update source", app.name),
            UpdateTarget::Other { kind, id } => {
                let manager = self
                    .manager(*kind)
                    .with_context(|| format!("updating from {} is not supported yet", kind.label()))?;
                manager.update(id, progress).await?;
                Ok(app.available_version.clone().unwrap_or_default())
            }
        }
    }

    async fn install_github(
        &self,
        app: &ResolvedApp,
        binding: &GithubBinding,
        progress: ProgressFn,
    ) -> anyhow::Result<String> {
        let download = self.fetch_github(binding, progress.clone()).await?;
        self.apply_github(app, binding, download, progress).await
    }

    /// Finds the latest release asset, downloads and verifies it. Nothing on
    /// the PC changes yet, so this part can be cancelled.
    async fn fetch_github(&self, binding: &GithubBinding, progress: ProgressFn) -> anyhow::Result<Fetched> {
        progress(Progress { message: format!("Looking up the latest release of {}…", binding.repo), fraction: None });
        let release = self.github.latest(binding).await?.context("the repo has no matching release")?;
        let asset = github::pick_asset(&release, binding)?
            .with_context(|| format!("no asset in release {} matches '{}'", release.tag_name, binding.asset_pattern))?
            .clone();
        let slug = binding.repo.replace(['/', '\\', ':'], "_");
        let dir = self.paths.downloads_dir().join(slug);
        let file =
            install::download(self.github.http(), &asset.browser_download_url, &dir, &asset.name, &progress).await?;

        if binding.verify_checksums
            && let Some(sums) = github::checksum_asset(&release, &asset)
        {
            progress(Progress { message: "Verifying the download…".into(), fraction: None });
            let text = self.github.text(&sums.browser_download_url).await?;
            match install::parse_sha256sums(&text, &asset.name) {
                Some(expected) => {
                    let actual = install::sha256_file(&file).await?;
                    if actual != expected {
                        let _ = tokio::fs::remove_file(&file).await;
                        anyhow::bail!("checksum mismatch for {} — the download was deleted", asset.name);
                    }
                }
                None => tracing::info!("{} lists no hash for {}", sums.name, asset.name),
            }
        }
        Ok(Fetched { file, version: release.version() })
    }

    /// Runs the installer of a downloaded release and records its version.
    async fn apply_github(
        &self,
        app: &ResolvedApp,
        binding: &GithubBinding,
        download: Fetched,
        progress: ProgressFn,
    ) -> anyhow::Result<String> {
        let Fetched { file, version } = download;
        let result = install::install_into(&file, &binding.method, &binding.install_dir, &progress).await;
        let _ = tokio::fs::remove_file(&file).await;
        result?;

        let fp = app.package.fingerprint.clone();
        if crate::arp_register::is_registered(&fp) {
            let (key, v) = (fp.clone(), version.clone());
            if let Err(e) = tokio::task::spawn_blocking(move || crate::arp_register::set_version(&key, &v)).await? {
                tracing::warn!("could not update the Installed apps entry of {}: {e:#}", app.name);
            }
        }
        let mut ov = self.state().overrides.get(&fp).cloned().unwrap_or_default();
        ov.last_installed_version = Some(version.clone());
        self.db().set_override(&fp, &ov)?;
        self.state().overrides.insert(fp, ov);
        Ok(version)
    }

    /// Uninstalls an app with WinGet or its own uninstaller.
    pub async fn uninstall(self: &Arc<Self>, fingerprint: String) {
        if self.ops.active(&fingerprint).is_some() {
            return;
        }
        let op = self.queue_op(&fingerprint, OpKind::Uninstall);
        self.emit_ops(true);
        let _guard = self.op.lock().await;
        let app = self.app(&fingerprint);
        if !self.ops.start(op) || app.is_none() {
            self.ops.finish(op, Err(&anyhow::Error::new(ops::Cancelled)));
            self.emit_ops(true);
            return;
        }
        self.emit_ops(true);
        let Some(app) = app else { return };
        let progress = self.progress_fn(Some(fingerprint.clone()));
        let result = async {
            if Engine::is_managed_portable(&app) {
                return self.remove_portable(&app, &progress).await;
            }
            if fingerprint.starts_with("github:") {
                self.db().remove_custom_entry(&fingerprint)?;
                return anyhow::Ok(());
            }
            if let UpdateTarget::WinGet { id, detected: true } = &app.target {
                return self.winget.uninstall(id, progress.clone()).await;
            }
            // Installed by Scoop or Chocolatey: let it remove its own records too.
            if let UpdateTarget::Other { kind, id } = &app.target
                && app.target.uses_detected_availability(&app.package)
                && let Some(manager) = self.manager(*kind)
            {
                return manager.uninstall(id, progress.clone()).await;
            }
            let cmd = app
                .package
                .quiet_uninstall_command
                .clone()
                .or_else(|| app.package.uninstall_command.clone())
                .context("this app has no uninstaller")?;
            progress(Progress { message: "Running the uninstaller…".into(), fraction: None });
            let status = tokio::process::Command::new("cmd.exe").args(["/C", &cmd]).status().await?;
            anyhow::ensure!(status.success(), "the uninstaller exited with {status}");
            Ok(())
        }
        .await;
        let (success, message) = match &result {
            Ok(()) => (true, String::new()),
            Err(e) => (false, format!("{e:#}")),
        };
        self.ops.finish(op, result.as_ref().map(|_| String::new()));
        self.emit_ops(true);
        self.add_history(&app, "uninstall", "", success, &message);
        self.emit(Event::Done { fingerprint: Some(fingerprint) });
        self.emit_history();
        if success {
            self.notice(false, format!("{} was uninstalled.", app.name));
        } else {
            self.failure(format!("Uninstalling {} failed: {}", app.name, brief(&message)), op);
        }
        self.refresh_locked().await;
    }

    /// Installs a package that is not installed yet, through its package
    /// manager, then rescans so it shows up in the list.
    pub async fn install_package(
        self: &Arc<Self>,
        kind: SourceKind,
        id: String,
        name: String,
        options: InstallOptions,
    ) {
        let key = format!("install:{}:{}", kind.label().to_lowercase(), id.to_lowercase());
        if self.ops.active(&key).is_some() {
            return;
        }
        let retry = Retry::Install { kind, id: id.clone(), name: name.clone(), options: options.clone() };
        let op = self.ops.queue(&key, &name, OpKind::Install, retry);
        self.emit_ops(true);
        let _guard = self.op.lock().await;
        if !self.ops.start(op) {
            self.emit_ops(true);
            return;
        }
        self.emit_ops(true);
        let progress = self.progress_fn(Some(key.clone()));
        let mut options = options;
        if kind == SourceKind::WinGet && options.scope.is_none() {
            options.scope = match self.settings().winget_scope {
                am_core::settings::InstallScope::Any => None,
                am_core::settings::InstallScope::User => Some(am_core::source::Scope::User),
                am_core::settings::InstallScope::Machine => Some(am_core::source::Scope::Machine),
            };
        }
        let result = match self.manager(kind) {
            Some(manager) => manager.install(&id, &options, progress).await,
            None => Err(anyhow::anyhow!("installing from {} is not supported", kind.label())),
        };
        self.ops.finish(op, result.as_ref().map(|_| String::new()));
        self.emit_ops(true);
        let entry = HistoryEntry {
            id: 0,
            time: now(),
            fingerprint: format!("{}:{id}", kind.label().to_lowercase()),
            app: name.clone(),
            action: "install".into(),
            from_version: String::new(),
            to_version: String::new(),
            success: result.is_ok(),
            message: result.as_ref().err().map(|e| format!("{e:#}")).unwrap_or_default(),
        };
        if let Err(e) = self.db().add_history(&entry) {
            tracing::warn!("could not write history: {e:#}");
        }
        self.emit(Event::Done { fingerprint: Some(key) });
        self.emit_history();
        match &result {
            Ok(()) => self.notice(false, format!("{name} was installed.")),
            Err(e) => self.failure(format!("Installing {name} failed: {}", brief(&format!("{e:#}"))), op),
        }
        self.refresh_locked().await;
    }

    /// Searches GitHub for Windows apps: a shelf of `explore::CATEGORIES`,
    /// or the typed text.
    pub async fn explore(&self, category: usize, text: &str) -> anyhow::Result<crate::explore::ExploreResult> {
        anyhow::ensure!(self.settings().github_enabled, "GitHub is turned off in Settings → Sources.");
        let shelf = crate::explore::CATEGORIES.get(category).unwrap_or(&crate::explore::CATEGORIES[0]);
        crate::explore::search(&self.github, &self.paths.cache_dir, shelf, text).await
    }

    /// The avatar image of a GitHub owner, downloaded once.
    pub async fn explore_avatar(&self, owner: &str, url: &str) -> Option<PathBuf> {
        crate::explore::avatar(&self.github, &self.paths.cache_dir, owner, url).await
    }

    /// Searches WinGet for packages to install.
    pub async fn search_winget(&self, query: &str) -> anyhow::Result<Vec<SearchHit>> {
        self.winget.search(query).await
    }

    /// Stores what the user corrected about an app and re-checks it.
    pub async fn save_override(self: &Arc<Self>, fingerprint: String, ov: Override) {
        let old = self.state().overrides.get(&fingerprint).cloned().unwrap_or_default();
        if let Err(e) = self.db().set_override(&fingerprint, &ov) {
            self.notice(true, format!("Could not save: {e:#}"));
            return;
        }
        self.state().overrides.insert(fingerprint.clone(), ov.clone());
        if let Some(custom) = self
            .state()
            .packages
            .iter_mut()
            .find(|p| p.fingerprint == fingerprint && p.fingerprint.starts_with("github:"))
            && let Some(name) = &ov.name
        {
            custom.name = name.clone();
        }
        if ov.winget_pin != old.winget_pin {
            if let Some(id) = &old.winget_pin
                && let Err(e) = self.winget.unpin(id).await
            {
                self.notice(true, format!("{e:#}"));
            }
            if let Some(id) = &ov.winget_pin
                && let Err(e) = self.winget.pin(id).await
            {
                self.notice(true, format!("{e:#}"));
            }
        }
        self.resolve_all();
        self.check_targets(Some(&fingerprint)).await;
        self.detect_versions().await;
        self.resolve_all();
    }

    /// Updates just the policy or skipped version, keeping the rest.
    pub async fn modify_override(self: &Arc<Self>, fingerprint: String, change: impl FnOnce(&mut Override)) {
        let mut ov = self.state().overrides.get(&fingerprint).cloned().unwrap_or_default();
        change(&mut ov);
        self.save_override(fingerprint, ov).await;
    }

    pub async fn skip_version(self: &Arc<Self>, fingerprint: String) {
        let Some(version) = self.app(&fingerprint).and_then(|a| a.available_version) else { return };
        self.modify_override(fingerprint, |o| o.skipped_version = Some(version)).await;
    }

    /// Adds a GitHub repo as an app of its own (for apps the registry does
    /// not list, like portable ZIP apps).
    pub async fn add_github_app(self: &Arc<Self>, name: String, mut ov: Override) -> anyhow::Result<String> {
        let am_core::SourceBinding::GitHub(binding) = &ov.binding else {
            anyhow::bail!("not a GitHub binding");
        };
        let fp = custom_fingerprint(binding).context("enter the repo as owner/repo")?;
        let name = if name.trim().is_empty() {
            binding.owner_repo().map(|(_, r)| r.to_string()).unwrap_or_default()
        } else {
            name
        };
        if ov.version_detection == VersionDetection::Auto {
            ov.version_detection = VersionDetection::LastInstalled;
        }
        self.db().add_custom_entry(&CustomEntry { fingerprint: fp.clone(), name: name.clone() })?;
        self.db().set_override(&fp, &ov)?;
        {
            let mut st = self.state();
            st.overrides.insert(fp.clone(), ov.clone());
            if !st.packages.iter().any(|p| p.fingerprint == fp) {
                st.packages.push(Package {
                    fingerprint: fp.clone(),
                    name,
                    installed_version: ov.last_installed_version.clone().unwrap_or_default(),
                    source: SourceKind::GitHub,
                    source_id: binding.repo.clone(),
                    ..Default::default()
                });
            }
        }
        self.check_targets(Some(&fp)).await;
        self.detect_versions().await;
        self.resolve_all();
        Ok(fp)
    }

    /// Removes a user-added app (the installed files stay).
    pub fn remove_custom(&self, fingerprint: &str) {
        if let Err(e) = self.db().remove_custom_entry(fingerprint) {
            self.notice(true, format!("{e:#}"));
        }
        {
            let mut st = self.state();
            st.packages.retain(|p| p.fingerprint != fingerprint);
            st.overrides.remove(fingerprint);
        }
        self.resolve_all();
    }

    /// A one-line description of what an update from `binding` would install.
    pub async fn preview_github(&self, binding: &GithubBinding) -> anyhow::Result<String> {
        let release = self.github.latest(binding).await?.context("no release found")?;
        let date = release.published_at.as_deref().and_then(|d| d.get(..10)).unwrap_or("");
        let mut text = format!("Latest: {} ({}) {}", release.tag_name, release.version(), date);
        match github::pick_asset(&release, binding)? {
            Some(asset) => {
                text.push_str(&format!(" · asset {} ({:.1} MB)", asset.name, asset.size as f64 / 1_048_576.0));
                if let Some(sums) = github::checksum_asset(&release, asset) {
                    text.push_str(&format!(" · verified by {}", sums.name));
                }
            }
            None => text.push_str(&format!(
                " · no asset matches — available: {}",
                release.assets.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
            )),
        }
        Ok(text)
    }

    pub fn clear_history(&self) {
        if let Err(e) = self.db().clear_history() {
            self.notice(true, format!("{e:#}"));
        }
        self.emit_history();
    }

    pub fn export(&self, path: &Path) -> anyhow::Result<()> {
        let data = self.db().export()?;
        std::fs::write(path, serde_json::to_string_pretty(&data)?)?;
        Ok(())
    }

    /// Reads a fixes file and compares it with the stored corrections;
    /// nothing is imported yet.
    pub fn preview_import(&self, path: &Path) -> anyhow::Result<(Export, Vec<am_core::fixes::FixChange>)> {
        let size = std::fs::metadata(path)?.len();
        anyhow::ensure!(size <= am_core::fixes::MAX_FILE_BYTES, "the file is too large for an App Manager export");
        let data: Export =
            serde_json::from_str(&std::fs::read_to_string(path)?).context("not an App Manager export file")?;
        let (overrides, custom) = {
            let db = self.db();
            (db.overrides()?, db.custom_entries()?)
        };
        let apps = self.apps();
        let name_of = |fp: &str| apps.iter().find(|a| a.package.fingerprint == fp).map(|a| a.package.name.clone());
        let plan = am_core::fixes::plan(&overrides, &custom, &data, name_of);
        Ok((data, plan))
    }

    /// Imports the chosen apps of a fixes file and checks them again.
    pub async fn import_fixes(self: &Arc<Self>, data: Export, chosen: HashSet<String>) -> anyhow::Result<usize> {
        let part = {
            let mut db = self.db();
            let part = am_core::fixes::select(&data, &chosen, &db.overrides()?);
            db.import(&part)?;
            part
        };
        let n = part
            .overrides
            .keys()
            .chain(part.custom_entries.iter().map(|e| &e.fingerprint))
            .collect::<HashSet<_>>()
            .len();
        self.refresh().await;
        Ok(n)
    }
}

/// Runs futures concurrently on the current task and collects their results.
async fn scan_registry() -> Vec<Package> {
    #[cfg(windows)]
    return tokio::task::spawn_blocking(crate::arp::scan).await.unwrap_or_default();
    #[cfg(not(windows))]
    return Vec::new();
}

/// Runs the futures concurrently on the current task, keeping their order.
pub(crate) async fn join_all<F: std::future::Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut futures: Vec<_> = futures.into_iter().map(Box::pin).collect();
    let mut results: Vec<Option<F::Output>> = futures.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (i, f) in futures.iter_mut().enumerate() {
            if results[i].is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(v) => results[i] = Some(v),
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        if pending { std::task::Poll::Pending } else { std::task::Poll::Ready(()) }
    })
    .await;
    results.into_iter().map(|r| r.expect("all futures finished")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn token_moves_from_the_settings_file_to_credential_manager() {
        let home = std::env::temp_dir().join(format!("am-token-{}", std::process::id()));
        let paths =
            AppPaths { config_dir: home.join("config"), data_dir: home.join("data"), cache_dir: home.join("cache") };
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        let target = paths.credential_target("github");
        assert!(target.starts_with("AppManager/github@"), "a test profile never uses the real name: {target}");

        let old = Settings { github_token: "ghp_old".into(), ..Default::default() };
        old.save(&paths.settings_file()).unwrap();
        let loaded = load_token(&paths, Settings::load(&paths.settings_file()));
        assert_eq!(loaded.github_token, "ghp_old");
        assert_eq!(Settings::load(&paths.settings_file()).github_token, "", "removed from the file");
        assert_eq!(crate::credential::read(&target).as_deref(), Some("ghp_old"));
        // Next start: read back from Credential Manager.
        assert_eq!(load_token(&paths, Settings::load(&paths.settings_file())).github_token, "ghp_old");

        crate::credential::write(&target, "").unwrap();
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn brief_error_messages() {
        assert_eq!(
            brief("\n  WinGet upgrade failed (exit code 1)\nlong output…"),
            "WinGet upgrade failed (exit code 1)"
        );
        let long = format!("The installer failed: {}", "word ".repeat(60));
        let short = brief(&long);
        assert!(short.ends_with('…') && short.chars().count() <= 161, "{short}");
        assert!(short.trim_end_matches('…').ends_with(" word"), "cut between words: {short}");
    }

    #[test]
    fn github_links_are_ignored_while_github_is_off() {
        let linked = Override {
            binding: am_core::SourceBinding::GitHub(GithubBinding { repo: "o/r".into(), ..Default::default() }),
            policy: UpdatePolicy::Manual,
            ..Default::default()
        };
        assert_eq!(effective_override(Some(&linked), true), linked);
        let off = effective_override(Some(&linked), false);
        assert_eq!(off.binding, am_core::SourceBinding::Auto);
        assert_eq!(off.policy, UpdatePolicy::Manual, "the rest of the fix stays");
        let winget = Override { binding: am_core::SourceBinding::WinGet { id: "A.B".into() }, ..Default::default() };
        assert_eq!(effective_override(Some(&winget), false), winget);
        assert_eq!(effective_override(None, false), Override::default());
    }

    #[test]
    fn lookup_keys() {
        let gh = UpdateTarget::GitHub(GithubBinding { repo: "J-Loewen/Magpie".into(), ..Default::default() });
        assert_eq!(lookup_key(&gh).as_deref(), Some("github:j-loewen/magpie:false"));
        assert_eq!(lookup_key(&UpdateTarget::WinGet { id: "A.B".into(), detected: true }), None);
        assert_eq!(
            lookup_key(&UpdateTarget::WinGet { id: "A.B".into(), detected: false }).as_deref(),
            Some("winget:a.b")
        );
        let choco = UpdateTarget::Other { kind: SourceKind::Chocolatey, id: "Yarn".into() };
        assert_eq!(lookup_key(&choco).as_deref(), Some("chocolatey:yarn"));
    }

    #[test]
    fn env_expansion() {
        // SAFETY: tests in this module do not read this variable concurrently.
        unsafe { std::env::set_var("AM_TEST_DIR", "C:\\x") };
        assert_eq!(expand_env("%AM_TEST_DIR%\\app.exe"), "C:\\x\\app.exe");
        assert_eq!(expand_env("%AM_NOT_SET_123%\\a"), "%AM_NOT_SET_123%\\a");
    }

    #[test]
    fn pending_detection() {
        // WinGet staged 1.46.0 but Proton Pass kept running 1.45.0.0.
        assert!(update_is_pending("1.45.0.0", "1.45.0.0", "1.46.0"));
        assert!(!update_is_pending("1.45.0.0", "1.46.0.0", "1.46.0"), "update is active");
        assert!(!update_is_pending("1.0", "1.0", ""), "unknown target version");
        assert!(!update_is_pending("Unknown", "Unknown", "2.0"), "unknown installed version");
    }

    #[test]
    fn custom_fingerprints() {
        let b = GithubBinding { repo: "https://github.com/J-Loewen/Magpie".into(), ..Default::default() };
        assert_eq!(custom_fingerprint(&b).as_deref(), Some("github:j-loewen/magpie"));
    }

    #[tokio::test]
    async fn join_all_keeps_order() {
        let futs = vec![
            Box::pin(async {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                1
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = i32> + Send>>,
            Box::pin(async { 2 }),
        ];
        assert_eq!(join_all(futs).await, vec![1, 2]);
    }
}
