// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart_ui;
mod desktop;
mod edit;
mod explore_ui;
mod fixes_ui;
mod install_dialog;
mod instance;
mod lists_ui;
mod notify;
mod updater;
mod view;

use am_core::paths::AppPaths;
use am_core::settings::{
    AutoUpdate, GithubDefaults, InstallScope, Settings, SourceUpdates, Theme as ThemeSetting, ViewMode,
};
use am_core::{Override, ResolvedApp, UpdatePolicy, UpdateTarget};
use am_sources::engine::{Engine, Event, UpdateOptions};
use am_sources::ops::{OpState, Retry};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

slint::include_modules!();

/// UI-thread state that does not live in Slint properties.
struct Ui {
    apps: Vec<ResolvedApp>,
    /// Per-app operation status: (message, fraction or -1).
    busy: HashMap<String, (String, f32)>,
    /// Scan status.
    global: Option<(String, f32)>,
    /// Apps whose update is installed, until the scan after it confirms it.
    settled: HashSet<String>,
    model: Rc<VecModel<AppItem>>,
    /// Fingerprints in model order.
    shown: Vec<String>,
    notice_timer: slint::Timer,
    confirm: Option<Box<dyn FnOnce()>>,
    /// Update waiting for the running-apps dialog: all apps, running apps.
    pending_update: Option<(Vec<String>, Vec<String>)>,
    /// Which package managers are installed, from the last scan.
    sources: HashMap<am_core::SourceKind, bool>,
    tray: Option<desktop::Tray>,
    /// App icons by fingerprint, loaded from the engine's image files.
    icons: HashMap<String, slint::Image>,
    /// Loaded images by file, so a new icon list reloads only new files.
    icon_files: HashMap<std::path::PathBuf, slint::Image>,
    /// What starts each app, by fingerprint.
    launchers: HashMap<String, am_sources::launch::Target>,
    /// A newer App Manager, from the last check.
    self_update: Option<am_sources::self_update::Available>,
    /// The version last announced with a toast.
    self_update_announced: Option<String>,
    /// The operations queue, for the log dialog.
    ops: Vec<am_sources::ops::Operation>,
    /// Which apps Installed and Updates show.
    filter: view::Filter,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> R {
    UI.with(|u| f(u.borrow_mut().as_mut().expect("UI state initialised")))
}

fn theme_index(t: ThemeSetting) -> i32 {
    match t {
        ThemeSetting::System => 0,
        ThemeSetting::Light => 1,
        ThemeSetting::Dark => 2,
    }
}

fn view_index(v: ViewMode) -> i32 {
    match v {
        ViewMode::LargeGrid => 0,
        ViewMode::MediumGrid => 1,
        ViewMode::List => 3,
    }
}

fn view_from_index(i: i32) -> ViewMode {
    match i {
        0 => ViewMode::LargeGrid,
        1 => ViewMode::MediumGrid,
        _ => ViewMode::List,
    }
}

fn to_item(app: &ResolvedApp, busy: Option<&(String, f32)>, icon: Option<&slint::Image>, can_launch: bool) -> AppItem {
    let (r, g, b) = view::tint(&app.name);
    let location = match &app.target {
        UpdateTarget::GitHub(bind) => {
            bind.owner_repo().map(|(o, r)| format!("https://github.com/{o}/{r}")).unwrap_or_default()
        }
        _ => app.package.install_location.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
    };
    let source_id = match app.target.id() {
        id if id.is_empty() => app.package.source_id.clone(),
        id => id,
    };
    AppItem {
        id: app.package.fingerprint.as_str().into(),
        name: app.name.as_str().into(),
        publisher: app.package.publisher.as_str().into(),
        initial: view::initial(&app.name).into(),
        tint: slint::Color::from_rgb_u8(r, g, b),
        icon: icon.cloned().unwrap_or_default(),
        has_icon: icon.is_some(),
        source: app.target.kind().label().into(),
        source_id: source_id.into(),
        installed: app.installed_version.as_str().into(),
        available: app.available_version.clone().unwrap_or_default().into(),
        has_update: app.has_update,
        auto_update: app.auto_update,
        ignored: app.ignored,
        hidden: app.over.hidden,
        overridden: app.overridden,
        custom: app.package.fingerprint.starts_with("github:") && !Engine::is_managed_portable(app),
        error: app.check_error.clone().unwrap_or_default().into(),
        note: app.note.clone().unwrap_or_default().into(),
        busy: busy.is_some(),
        settled: false,
        status: busy.map(|b| b.0.clone()).unwrap_or_default().into(),
        progress: busy.map(|b| b.1).unwrap_or(-1.0),
        location: location.into(),
        // App Manager itself is already open.
        can_launch: can_launch && !Engine::is_self(app),
    }
}

fn item(u: &Ui, app: &ResolvedApp) -> AppItem {
    let fp = &app.package.fingerprint;
    AppItem {
        settled: u.settled.contains(fp),
        ..to_item(app, u.busy.get(fp), u.icons.get(fp), u.launchers.contains_key(fp))
    }
}

/// "1 app", "3 apps".
pub(crate) fn apps(n: usize) -> String {
    if n == 1 { "1 app".to_string() } else { format!("{n} apps") }
}

/// Recomputes the visible list and the sidebar counts.
fn rebuild(ui: &MainWindow) {
    let state = ui.global::<AppState>();
    let page = view::Page::parse(&state.get_page());
    let sort = view::sort_from_index(state.get_sort_index());
    let search = state.get_search().to_string();
    let show_hidden = state.get_show_hidden();
    with_ui(|u| {
        let idx = view::select(&u.apps, page, &search, sort, show_hidden, &u.filter);
        let items: Vec<AppItem> = idx.iter().map(|&i| item(u, &u.apps[i])).collect();
        // The keyboard selection stays on its app, wherever the app moved.
        // When the app left the list (hidden), its neighbour takes its place.
        let old = usize::try_from(state.get_selected()).ok();
        let selected = old.and_then(|i| u.shown.get(i).cloned());
        u.shown = idx.iter().map(|&i| u.apps[i].package.fingerprint.clone()).collect();
        u.model.set_vec(items);
        let index = match selected {
            Some(fp) => u
                .shown
                .iter()
                .position(|s| *s == fp)
                .or(old.filter(|_| !u.shown.is_empty()).map(|i| i.min(u.shown.len() - 1))),
            None => None,
        };
        state.set_selected(index.map_or(-1, |i| i as i32));
        // What the filter leaves out of this page and search.
        let everything = view::Filter { untracked: true, ..Default::default() };
        let unfiltered = view::select(&u.apps, page, &search, sort, show_hidden, &everything).len();
        state.set_filtered_out(unfiltered.saturating_sub(idx.len()) as i32);
        let c = view::counts(&u.apps, &u.filter);
        state.set_count_installed(c.installed as i32);
        state.set_count_updates(c.updates as i32);
        state.set_count_ignored(c.ignored as i32);
        let github = ui.global::<SettingsState>().get_github_enabled();
        let entries: Vec<SourceEntry> = view::source_entries(&c, &u.sources, github, &u.filter)
            .into_iter()
            .map(|e| SourceEntry {
                key: e.kind.label().into(),
                label: if e.kind == am_core::SourceKind::Local { "No update source" } else { e.kind.label() }.into(),
                count: e.count as i32,
                shown: e.shown,
            })
            .collect();
        state.set_sources(ModelRc::new(VecModel::from(entries)));
        state.set_filter_changed(u.filter.changed());
        if let Some(tray) = &u.tray {
            tray.set_updates(c.updates);
        }
    });
    update_status(ui);
}

/// Refreshes one row after its progress changed, without rebuilding the list.
fn refresh_row(fingerprint: &str) {
    with_ui(|u| {
        let Some(row) = u.shown.iter().position(|f| f == fingerprint) else { return };
        let Some(app) = u.apps.iter().find(|a| a.package.fingerprint == fingerprint) else { return };
        u.model.set_row_data(row, item(u, app));
    });
}

fn update_status(ui: &MainWindow) {
    let state = ui.global::<AppState>();
    let scanning = with_ui(|u| u.global.is_some());
    let (busy, text, progress) = with_ui(|u| {
        if let Some((fp, (msg, p))) = u.busy.iter().next() {
            let name = u.apps.iter().find(|a| &a.package.fingerprint == fp).map(|a| a.name.clone()).unwrap_or_default();
            let more = if u.busy.len() > 1 { format!(" (+{} queued)", u.busy.len() - 1) } else { String::new() };
            (true, format!("{name}: {msg}{more}"), *p)
        } else if let Some((msg, p)) = &u.global {
            (true, msg.clone(), *p)
        } else {
            (false, String::new(), -1.0)
        }
    });
    state.set_busy(busy);
    state.set_scanning(scanning);
    state.set_status(text.into());
    state.set_status_progress(progress);
}

fn show_notice(ui: &MainWindow, message: &str, error: bool) {
    show_notice_with(ui, message, error, am_sources::NoticeLink::None);
}

/// A notice with a link to the details (an operation's log, or the list).
fn show_notice_with(ui: &MainWindow, message: &str, error: bool, link: am_sources::NoticeLink) {
    use am_sources::NoticeLink;
    let state = ui.global::<AppState>();
    state.set_notice(message.into());
    state.set_notice_error(error);
    let (text, op) = match link {
        NoticeLink::None => ("", -1),
        NoticeLink::Log(op) => ("Show log", op as i32),
        NoticeLink::Operations => ("Show operations", -1),
    };
    state.set_notice_link(text.into());
    state.set_notice_op(op);
    let weak = ui.as_weak();
    let timeout = if error { Duration::from_secs(20) } else { Duration::from_secs(6) };
    with_ui(|u| {
        u.notice_timer.start(slint::TimerMode::SingleShot, timeout, move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<AppState>().set_notice(SharedString::new());
            }
        })
    });
}

fn handle_event(ui: &MainWindow, event: Event) {
    match event {
        Event::Apps(apps) => {
            with_ui(|u| u.apps = apps);
            rebuild(ui);
            autostart_ui::apps_known(ui);
            explore_ui::refresh(ui);
            lists_ui::refresh(ui);
        }
        Event::Progress { fingerprint: Some(fp), message, fraction } => {
            with_ui(|u| u.busy.insert(fp.clone(), (message, fraction.unwrap_or(-1.0))));
            refresh_row(&fp);
            update_status(ui);
        }
        Event::Progress { fingerprint: None, message, fraction } => {
            with_ui(|u| u.global = Some((message, fraction.unwrap_or(-1.0))));
            update_status(ui);
        }
        Event::Done { fingerprint: Some(fp) } => {
            with_ui(|u| u.busy.remove(&fp));
            refresh_row(&fp);
            update_status(ui);
        }
        Event::Done { fingerprint: None } => {
            let settled = with_ui(|u| {
                u.global = None;
                std::mem::take(&mut u.settled)
            });
            settled.iter().for_each(|fp| refresh_row(fp));
            update_status(ui);
            explore_ui::refresh(ui);
            lists_ui::refresh(ui);
        }
        Event::Notice { error, message, link } => show_notice_with(ui, &message, error, link),
        Event::History(entries) => {
            let items: Vec<HistoryItem> = entries
                .iter()
                .map(|h| HistoryItem {
                    time: h.time.as_str().into(),
                    app: h.app.as_str().into(),
                    action: h.action.as_str().into(),
                    versions: match (h.from_version.is_empty(), h.to_version.is_empty()) {
                        (false, false) => format!("{} → {}", h.from_version, h.to_version),
                        (false, true) => h.from_version.clone(),
                        (true, false) => format!("→ {}", h.to_version),
                        _ => String::new(),
                    }
                    .into(),
                    ok: h.success,
                    message: h.message.as_str().into(),
                })
                .collect();
            ui.global::<AppState>().set_history(ModelRc::new(VecModel::from(items)));
        }
        Event::Sources(sources) => {
            let state = ui.global::<AppState>();
            for s in &sources {
                match s.kind {
                    am_core::SourceKind::WinGet => state.set_winget_available(s.available),
                    am_core::SourceKind::Scoop => state.set_scoop_available(s.available),
                    am_core::SourceKind::Chocolatey => state.set_choco_available(s.available),
                    am_core::SourceKind::Cargo => state.set_cargo_available(s.available),
                    am_core::SourceKind::Npm => state.set_npm_available(s.available),
                    am_core::SourceKind::Pip => state.set_pip_available(s.available),
                    _ => {}
                }
            }
            with_ui(|u| u.sources = sources.iter().map(|s| (s.kind, s.available)).collect());
            rebuild(ui);
        }
        Event::Operations(list) => {
            let os = ui.global::<OpsState>();
            let items: Vec<OpItem> = list.iter().map(op_item).collect();
            os.set_items(ModelRc::new(VecModel::from(items)));
            os.set_summary(ops_summary(&list).into());
            os.set_active(list.iter().any(|o| o.state.is_active()));
            os.set_failed(list.iter().any(|o| o.state == OpState::Failed));
            let settled = with_ui(|u| {
                let settled = newly_updated(&u.ops, &list);
                u.settled.extend(settled.iter().cloned());
                u.ops = list;
                settled
            });
            settled.iter().for_each(|fp| refresh_row(fp));
            explore_ui::refresh(ui);
            lists_ui::refresh(ui);
        }
        Event::Lists(lists) => lists_ui::set_lists(ui, lists),
        Event::Launchers(targets) => {
            with_ui(|u| u.launchers = targets);
            rebuild(ui);
        }
        Event::Icons(files) => {
            with_ui(|u| {
                let mut loaded = HashMap::new();
                u.icons = files
                    .into_iter()
                    .filter_map(|(fp, file)| {
                        let image = match loaded.get(&file).or_else(|| u.icon_files.get(&file)) {
                            Some(image) => image.clone(),
                            None => slint::Image::load_from_path(&file).ok()?,
                        };
                        loaded.insert(file, image.clone());
                        Some((fp, image))
                    })
                    .collect();
                u.icon_files = loaded;
            });
            rebuild(ui);
        }
    }
}

fn op_item(op: &am_sources::ops::Operation) -> OpItem {
    let message = match (op.state, op.elapsed) {
        (OpState::Done, Some(t)) if op.message == "Done" => format!("Done in {}", duration_text(t)),
        _ => op.message.clone(),
    };
    OpItem {
        id: op.id as i32,
        name: op.name.as_str().into(),
        kind: op.kind.label().into(),
        state: match op.state {
            OpState::Queued => 0,
            OpState::Running => 1,
            OpState::Done => 2,
            OpState::Failed => 3,
            OpState::Cancelled => 4,
        },
        message: message.into(),
        fraction: op.fraction.unwrap_or(-1.0),
        cancellable: op.cancellable,
        can_retry: matches!(op.state, OpState::Failed | OpState::Cancelled),
        has_log: !op.log.is_empty(),
    }
}

/// The apps whose update finished between two states of the queue.
fn newly_updated(old: &[am_sources::ops::Operation], new: &[am_sources::ops::Operation]) -> Vec<String> {
    let done = |o: &am_sources::ops::Operation| o.state == OpState::Done;
    new.iter()
        .filter(|o| o.kind == am_sources::ops::OpKind::Update && done(o))
        .filter(|o| !old.iter().any(|p| p.id == o.id && done(p)))
        .map(|o| o.key.clone())
        .collect()
}

/// "2 running · 1 waiting · 1 failed"; once nothing runs, "3 done · 1 failed".
fn ops_summary(list: &[am_sources::ops::Operation]) -> String {
    let count = |state: OpState| list.iter().filter(|o| o.state == state).count();
    let mut parts = Vec::new();
    let idle = !list.iter().any(|o| o.state.is_active());
    if idle && count(OpState::Done) > 0 {
        parts.push(format!("{} done", count(OpState::Done)));
    }
    for (n, label) in
        [(count(OpState::Running), "running"), (count(OpState::Queued), "waiting"), (count(OpState::Failed), "failed")]
    {
        if n > 0 {
            parts.push(format!("{n} {label}"));
        }
    }
    if idle && count(OpState::Cancelled) > 0 {
        parts.push(format!("{} cancelled", count(OpState::Cancelled)));
    }
    parts.join(" · ")
}

fn duration_text(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 { format!("{} s", secs.max(1)) } else { format!("{} min {} s", secs / 60, secs % 60) }
}

fn read_form(es: &EditState) -> edit::Form {
    edit::Form {
        name: es.get_name().into(),
        source_index: es.get_source_index(),
        package_id: es.get_package_id().into(),
        repo: es.get_repo().into(),
        asset_pattern: es.get_asset_pattern().into(),
        method_index: es.get_method_index(),
        installer_args: es.get_installer_args().into(),
        zip_target: es.get_zip_target().into(),
        zip_keep: es.get_zip_keep().into(),
        prereleases: es.get_prereleases(),
        verify: es.get_verify(),
        version_index: es.get_version_index(),
        version_path: es.get_version_path().into(),
        version_regex: es.get_version_regex().into(),
        policy_index: es.get_policy_index(),
        hidden: es.get_hidden(),
        pin_winget: es.get_pin_winget(),
    }
}

fn write_form(es: &EditState, f: &edit::Form) {
    es.set_name(f.name.as_str().into());
    es.set_source_index(f.source_index);
    es.set_package_id(f.package_id.as_str().into());
    es.set_repo(f.repo.as_str().into());
    es.set_asset_pattern(f.asset_pattern.as_str().into());
    es.set_method_index(f.method_index);
    es.set_installer_args(f.installer_args.as_str().into());
    es.set_zip_target(f.zip_target.as_str().into());
    es.set_zip_keep(f.zip_keep.as_str().into());
    es.set_prereleases(f.prereleases);
    es.set_verify(f.verify);
    es.set_version_index(f.version_index);
    es.set_version_path(f.version_path.as_str().into());
    es.set_version_regex(f.version_regex.as_str().into());
    es.set_policy_index(f.policy_index);
    es.set_hidden(f.hidden);
    es.set_pin_winget(f.pin_winget);
    es.set_preview(SharedString::new());
    es.set_preview_busy(false);
    es.set_error(SharedString::new());
}

/// The Updates choice of a source card: 0 general, 1 automatic, 2 only show.
fn source_updates_index(u: SourceUpdates) -> i32 {
    match u {
        SourceUpdates::General => 0,
        SourceUpdates::Automatic => 1,
        SourceUpdates::Manual => 2,
    }
}

fn source_updates_from(index: i32) -> SourceUpdates {
    match index {
        1 => SourceUpdates::Automatic,
        2 => SourceUpdates::Manual,
        _ => SourceUpdates::General,
    }
}

/// The per-source Updates choices, keeping only those that differ from
/// the general setting.
fn read_source_updates(s: &SettingsState) -> HashMap<am_core::SourceKind, SourceUpdates> {
    use am_core::SourceKind as K;
    [
        (K::WinGet, s.get_winget_updates()),
        (K::Scoop, s.get_scoop_updates()),
        (K::Chocolatey, s.get_choco_updates()),
        (K::Cargo, s.get_cargo_updates()),
        (K::Npm, s.get_npm_updates()),
        (K::Pip, s.get_pip_updates()),
        (K::GitHub, s.get_github_updates()),
    ]
    .into_iter()
    .map(|(kind, index)| (kind, source_updates_from(index)))
    .filter(|(_, u)| *u != SourceUpdates::General)
    .collect()
}

fn read_settings(ui: &MainWindow, base: &Settings) -> Settings {
    let s = ui.global::<SettingsState>();
    let state = ui.global::<AppState>();
    Settings {
        source_updates: read_source_updates(&s),
        winget_scope: match s.get_winget_scope() {
            1 => InstallScope::User,
            2 => InstallScope::Machine,
            _ => InstallScope::Any,
        },
        scoop_update_buckets: s.get_scoop_buckets(),
        chocolatey_prereleases: s.get_choco_prereleases(),
        github_defaults: GithubDefaults {
            folder: s.get_github_folder().trim().to_string(),
            start_menu: s.get_github_start_menu(),
            desktop: s.get_github_desktop(),
            include_prereleases: s.get_github_prereleases(),
            verify_checksums: s.get_github_verify(),
        },
        theme: match s.get_theme_index() {
            1 => ThemeSetting::Light,
            2 => ThemeSetting::Dark,
            _ => ThemeSetting::System,
        },
        auto_update: match s.get_auto_update_index() {
            0 => AutoUpdate::Off,
            2 => AutoUpdate::Install,
            _ => AutoUpdate::Notify,
        },
        check_interval_hours: s.get_interval_hours().clamp(1, 168) as u32,
        github_token: s.get_github_token().trim().to_string(),
        winget_enabled: s.get_winget_enabled(),
        scoop_enabled: s.get_scoop_enabled(),
        chocolatey_enabled: s.get_choco_enabled(),
        cargo_enabled: s.get_cargo_enabled(),
        npm_enabled: s.get_npm_enabled(),
        pip_enabled: s.get_pip_enabled(),
        github_enabled: s.get_github_enabled(),
        show_msix: s.get_show_msix(),
        close_to_tray: s.get_close_to_tray(),
        notifications: s.get_notifications(),
        self_update_check: s.get_self_update_check(),
        view_mode: view_from_index(state.get_view_mode()),
        sort: view::sort_from_index(state.get_sort_index()),
        ..base.clone()
    }
}

fn init_logging(paths: &AppPaths) {
    let _ = std::fs::create_dir_all(paths.log_dir());
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    match std::fs::File::create(paths.log_dir().join("app-manager.log")) {
        Ok(file) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .try_init();
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
        }
    }
}

/// Shows the window and brings it to the front.
fn show_window(ui: &MainWindow) {
    if let Err(e) = ui.show() {
        tracing::warn!("could not show the window: {e}");
        return;
    }
    ui.window().set_minimized(false);
    // After the window exists again.
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(50), move || {
        if let Some(ui) = weak.upgrade() {
            desktop::bring_to_front(ui.window());
        }
    });
}

/// Whether the user is looking at the window (then the in-app notice is
/// enough and no toast is shown).
fn window_in_view(ui: &MainWindow) -> bool {
    ui.window().is_visible() && !ui.window().is_minimized()
}

fn toast(data_dir: &std::path::Path, weak: &slint::Weak<MainWindow>, title: &str, text: &str, page: &'static str) {
    let weak = weak.clone();
    desktop::toast(data_dir, title, text, move || {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                if !page.is_empty() {
                    ui.global::<AppState>().set_page(page.into());
                    rebuild(&ui);
                }
                show_window(&ui);
            }
        });
    });
}

/// A check without the user: scheduled, or at sign-in. Announces new
/// updates and automatic installs with a toast while the window is away.
async fn background_check(engine: &Arc<Engine>, weak: &slint::Weak<MainWindow>, seen: &mut HashSet<String>) {
    let settings = engine.settings();
    if settings.auto_update == AutoUpdate::Off && !engine.has_auto_apps() {
        engine.refresh().await;
        return;
    }
    tracing::info!("scheduled update check");
    let report = engine.scheduled_check().await;
    let Some((title, text)) = notify::summary(&report, seen) else { return };
    if !settings.notifications {
        return;
    }
    let (weak, data_dir) = (weak.clone(), engine.paths().data_dir.clone());
    let _ = slint::invoke_from_event_loop(move || {
        if weak.upgrade().is_some_and(|ui| !window_in_view(&ui)) {
            toast(&data_dir, &weak, &title, &text, "updates");
        }
    });
}

fn main() -> anyhow::Result<()> {
    // --background: started at sign-in, stay in the tray. --quit: ask the
    // running App Manager to exit and wait for it (used by the installer).
    let args: Vec<String> = std::env::args().skip(1).collect();
    let background = args.iter().any(|a| a == "--background");
    let quit = args.iter().any(|a| a == "--quit");
    // --uninstall <fingerprint>: Windows "Installed apps" removing a portable
    // app App Manager installed and registered.
    let uninstall = args.iter().position(|a| a == "--uninstall").and_then(|i| args.get(i + 1)).cloned();
    // --wait-for <pid>: started by a self-update, which exits first.
    if let Some(pid) = args.iter().position(|a| a == "--wait-for").and_then(|i| args.get(i + 1)?.parse().ok()) {
        desktop::wait_for_exit(pid, Duration::from_secs(30));
    }
    let paths = AppPaths::detect()?;
    // Before logging, which would empty the running instance's log file.
    let lock = paths.data_dir.join("instance");
    let request = match (quit, background, &uninstall) {
        (true, ..) => instance::Request::Quit,
        (false, _, Some(fp)) => instance::Request::Uninstall(fp.clone()),
        (false, true, None) => instance::Request::Ping,
        (false, false, None) => instance::Request::Show,
    };
    let background = background && uninstall.is_none();
    let mut instance = match instance::claim(&lock, request, desktop::allow_foreground) {
        Ok(instance::Claim::Running { pid }) => {
            if quit && !instance::wait_for_exit(&lock, Duration::from_secs(15)) {
                anyhow::bail!("App Manager (process {pid}) did not exit");
            }
            return Ok(());
        }
        Ok(instance::Claim::First(_)) if quit => return Ok(()),
        Ok(instance::Claim::First(instance)) => Some(instance),
        Err(e) => {
            eprintln!("single-instance check failed: {e}");
            None
        }
    };
    init_logging(&paths);
    let settings = Settings::load(&paths.settings_file());

    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let rt = runtime.handle().clone();

    let ui = MainWindow::new()?;
    let model = Rc::new(VecModel::<AppItem>::default());
    ui.global::<AppState>().set_apps(ModelRc::from(model.clone()));
    UI.with(|u| {
        *u.borrow_mut() = Some(Ui {
            apps: Vec::new(),
            busy: HashMap::new(),
            global: None,
            settled: HashSet::new(),
            model,
            shown: Vec::new(),
            notice_timer: slint::Timer::default(),
            confirm: None,
            pending_update: None,
            sources: HashMap::new(),
            tray: None,
            icons: HashMap::new(),
            icon_files: HashMap::new(),
            launchers: HashMap::new(),
            self_update: None,
            self_update_announced: None,
            ops: Vec::new(),
            filter: view::Filter {
                hidden: settings.hidden_sources.iter().copied().collect(),
                untracked: settings.show_untracked,
            },
        })
    });

    // Initial UI state from settings.
    ui.invoke_apply_theme(theme_index(settings.theme));
    {
        let state = ui.global::<AppState>();
        state.set_view_mode(view_index(settings.view_mode));
        state.set_sort_index(view::sort_to_index(settings.sort));
        let s = ui.global::<SettingsState>();
        s.set_theme_index(theme_index(settings.theme));
        s.set_auto_update_index(match settings.auto_update {
            AutoUpdate::Off => 0,
            AutoUpdate::Notify => 1,
            AutoUpdate::Install => 2,
        });
        s.set_interval_hours(settings.check_interval_hours as i32);
        s.set_github_token(settings.github_token.as_str().into());
        s.set_winget_enabled(settings.winget_enabled);
        s.set_scoop_enabled(settings.scoop_enabled);
        s.set_choco_enabled(settings.chocolatey_enabled);
        s.set_cargo_enabled(settings.cargo_enabled);
        s.set_npm_enabled(settings.npm_enabled);
        s.set_pip_enabled(settings.pip_enabled);
        s.set_github_enabled(settings.github_enabled);
        s.set_show_msix(settings.show_msix);
        {
            use am_core::SourceKind as K;
            let index = |kind| source_updates_index(settings.source_updates(kind));
            s.set_winget_updates(index(K::WinGet));
            s.set_scoop_updates(index(K::Scoop));
            s.set_choco_updates(index(K::Chocolatey));
            s.set_cargo_updates(index(K::Cargo));
            s.set_npm_updates(index(K::Npm));
            s.set_pip_updates(index(K::Pip));
            s.set_github_updates(index(K::GitHub));
        }
        s.set_winget_scope(match settings.winget_scope {
            InstallScope::Any => 0,
            InstallScope::User => 1,
            InstallScope::Machine => 2,
        });
        s.set_scoop_buckets(settings.scoop_update_buckets);
        s.set_choco_prereleases(settings.chocolatey_prereleases);
        let gd = &settings.github_defaults;
        s.set_github_folder(gd.folder.as_str().into());
        s.set_github_start_menu(gd.start_menu);
        s.set_github_desktop(gd.desktop);
        s.set_github_prereleases(gd.include_prereleases);
        s.set_github_verify(gd.verify_checksums);
        s.set_desktop_supported(desktop::SUPPORTED);
        s.set_close_to_tray(settings.close_to_tray);
        s.set_notifications(settings.notifications);
        s.set_self_update_check(settings.self_update_check);
        s.set_autostart(desktop::autostart_enabled());
        s.set_data_folder(paths.data_dir.display().to_string().into());
        s.set_version(env!("CARGO_PKG_VERSION").into());
    }

    // Engine events are delivered on the UI thread.
    let weak = ui.as_weak();
    let sink: am_sources::engine::EventSink = Arc::new(move |event| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                handle_event(&ui, event);
            }
        });
    });
    let engine = Engine::new(paths.clone(), settings, sink)?;
    // The engine read the token from Credential Manager.
    ui.global::<SettingsState>().set_github_token(engine.settings().github_token.as_str().into());

    wire_app_state(&ui, &engine, &rt);
    wire_edit(&ui, &engine, &rt);
    wire_settings(&ui, &engine, &rt);
    wire_running(&ui, &engine, &rt);
    wire_ops(&ui, &engine, &rt);
    install_dialog::wire(&ui, &engine, &rt);
    explore_ui::wire(&ui, &engine, &rt);
    explore_ui::set_github(&ui, &engine.settings());
    lists_ui::wire(&ui, &engine, &rt);
    autostart_ui::wire(&ui, &engine, &rt);
    fixes_ui::wire(&ui, &engine, &rt);
    wire_desktop(&ui, &engine, &rt, instance.as_mut());
    updater::init(&ui, &engine, &rt, background);
    ui.global::<ConfirmState>().on_accepted(|| {
        if let Some(action) = with_ui(|u| u.confirm.take()) {
            action();
        }
    });

    // Show the last scan immediately, then check in the background. At
    // sign-in the first check waits a little, so it does not slow down the
    // rest of the start.
    engine.load_cached();
    if !background {
        let engine = engine.clone();
        rt.spawn(async move { engine.refresh().await });
    }
    if let Some(fingerprint) = uninstall {
        uninstall_requested(&ui, &engine, &rt, fingerprint);
    }
    {
        let (engine, weak) = (engine.clone(), ui.as_weak());
        rt.spawn(async move {
            let mut seen = HashSet::new();
            if background {
                tokio::time::sleep(Duration::from_secs(90)).await;
                background_check(&engine, &weak, &mut seen).await;
            }
            let mut last = Instant::now();
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let s = engine.settings();
                let due = last.elapsed() >= Duration::from_secs(u64::from(s.check_interval_hours.max(1)) * 3600);
                if due && (s.auto_update != AutoUpdate::Off || engine.has_auto_apps()) {
                    background_check(&engine, &weak, &mut seen).await;
                    last = Instant::now();
                }
            }
        });
    }

    // Without a tray icon there is no way back to a hidden window.
    if !(background && with_ui(|u| u.tray.is_some())) {
        ui.show()?;
    }
    // Runs on while the window is hidden in the tray, until Quit.
    slint::run_event_loop_until_quit()?;
    let _ = ui.hide();
    with_ui(|u| u.tray = None);
    runtime.shutdown_timeout(Duration::from_secs(2));
    drop(instance);
    Ok(())
}

/// Windows asked to uninstall an app App Manager installed: no question,
/// Windows already asked. Other apps are left alone, so the request cannot
/// be used to run uninstallers.
fn uninstall_requested(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, fingerprint: String) {
    show_window(ui);
    let (eng, weak) = (engine.clone(), ui.as_weak());
    rt.spawn(async move {
        if eng.app(&fingerprint).is_none() {
            eng.refresh().await;
        }
        match eng.app(&fingerprint) {
            Some(app) if Engine::is_managed_portable(&app) => eng.uninstall(fingerprint).await,
            found => {
                let text = match found {
                    Some(app) => {
                        format!("{} was not installed by App Manager — uninstall it from Windows Settings.", app.name)
                    }
                    None => format!("App Manager does not know the app {fingerprint}."),
                };
                tracing::warn!("--uninstall {fingerprint}: {text}");
                let _ = weak.upgrade_in_event_loop(move |ui| show_notice(&ui, &text, true));
            }
        }
    });
}

/// Tray icon, close-to-tray, autostart and second starts.
fn wire_desktop(
    ui: &MainWindow,
    engine: &Arc<Engine>,
    rt: &tokio::runtime::Handle,
    instance: Option<&mut instance::Instance>,
) {
    if let Some(instance) = instance {
        let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
        instance.listen(move |request| {
            let (eng, h, weak) = (eng.clone(), h.clone(), weak.clone());
            let _ = slint::invoke_from_event_loop(move || match request {
                instance::Request::Show => {
                    if let Some(ui) = weak.upgrade() {
                        show_window(&ui);
                    }
                }
                instance::Request::Quit => {
                    let _ = slint::quit_event_loop();
                }
                instance::Request::Ping => {}
                instance::Request::Uninstall(fingerprint) => {
                    if let Some(ui) = weak.upgrade() {
                        uninstall_requested(&ui, &eng, &h, fingerprint);
                    }
                }
            });
        });
    }

    if desktop::SUPPORTED {
        let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
        let tray = desktop::tray(move |action| {
            let (eng, h, weak) = (eng.clone(), h.clone(), weak.clone());
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match action {
                    desktop::TrayAction::Open => show_window(&ui),
                    desktop::TrayAction::Check => {
                        show_window(&ui);
                        h.spawn(async move { eng.refresh().await });
                    }
                    desktop::TrayAction::UpdateAll => {
                        show_window(&ui);
                        ui.global::<AppState>().invoke_update_all();
                    }
                    desktop::TrayAction::Quit => {
                        let _ = slint::quit_event_loop();
                    }
                }
            });
        });
        match tray {
            Ok(tray) => with_ui(|u| u.tray = Some(tray)),
            Err(e) => tracing::warn!("no tray icon: {e:#}"),
        }
    }

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ui.window().on_close_requested(move || {
        let settings = eng.settings();
        if !(settings.close_to_tray && with_ui(|u| u.tray.is_some())) {
            let _ = slint::quit_event_loop();
            return slint::CloseRequestResponse::HideWindow;
        }
        if !settings.tray_hint_shown {
            toast(
                &eng.paths().data_dir,
                &weak,
                "App Manager is still running",
                "It checks for updates in the background. Quit it from the tray icon's menu.",
                "",
            );
            eng.save_settings(Settings { tray_hint_shown: true, ..settings });
        }
        slint::CloseRequestResponse::HideWindow
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ui.global::<SettingsState>().on_autostart_toggled(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        if let Err(e) = desktop::set_autostart(on) {
            ui.global::<SettingsState>().set_autostart(desktop::autostart_enabled());
            show_notice(&ui, &format!("Could not change the start with Windows setting: {e:#}"), true);
        }
        autostart_ui::own_entry_changed(&ui, &eng);
    });
}

fn wire_app_state(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let state = ui.global::<AppState>();

    let weak = ui.as_weak();
    let eng = engine.clone();
    state.on_view_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let current = eng.settings();
        let new = Settings {
            view_mode: view_from_index(ui.global::<AppState>().get_view_mode()),
            sort: view::sort_from_index(ui.global::<AppState>().get_sort_index()),
            ..current.clone()
        };
        if new != current {
            // Saving re-publishes the apps, which rebuilds the list too.
            eng.save_settings(new);
        }
        rebuild(&ui);
        autostart_ui::refresh(&ui);
    });

    let (eng, h) = (engine.clone(), rt.clone());
    state.on_refresh(move || {
        let eng = eng.clone();
        h.spawn(async move { eng.refresh().await });
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    state.on_update_all(move || {
        // What the Updates page shows: the filter leaves sources out.
        let fps: Vec<String> = with_ui(|u| {
            let shown: HashSet<&str> =
                u.apps.iter().filter(|a| u.filter.shows(a)).map(|a| a.package.fingerprint.as_str()).collect();
            eng.update_candidates().into_iter().filter(|fp| shown.contains(fp.as_str())).collect()
        });
        request_update(&weak, &eng, &h, fps);
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    state.on_toggle_source(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        let filter = with_ui(|u| {
            match view::FILTER_SOURCES
                .into_iter()
                .chain([am_core::SourceKind::GitHub])
                .find(|k| k.label() == key.as_str())
            {
                Some(kind) => {
                    if !u.filter.hidden.remove(&kind) {
                        u.filter.hidden.insert(kind);
                    }
                }
                None => u.filter.untracked = !u.filter.untracked,
            }
            u.filter.clone()
        });
        let mut hidden: Vec<am_core::SourceKind> = filter.hidden.into_iter().collect();
        hidden.sort_by_key(|k| k.label());
        eng.save_settings(Settings { hidden_sources: hidden, show_untracked: filter.untracked, ..eng.settings() });
        rebuild(&ui);
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    state.on_update(move |id| {
        request_update(&weak, &eng, &h, vec![id.to_string()]);
    });

    let (eng, h) = (engine.clone(), rt.clone());
    state.on_skip_version(move |id| {
        let eng = eng.clone();
        let id = id.to_string();
        h.spawn(async move { eng.skip_version(id).await });
    });

    let (eng, h) = (engine.clone(), rt.clone());
    state.on_set_ignored(move |id, ignored| {
        let eng = eng.clone();
        let id = id.to_string();
        h.spawn(async move {
            eng.modify_override(id, |o| o.policy = if ignored { UpdatePolicy::Ignore } else { UpdatePolicy::Inherit })
                .await
        });
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    state.on_set_hidden(move |id, hidden| {
        let eng = eng.clone();
        let name =
            with_ui(|u| u.apps.iter().find(|a| a.package.fingerprint == id.as_str()).map(|a| a.package.name.clone()))
                .unwrap_or_default();
        if let Some(ui) = weak.upgrade() {
            let message = if hidden {
                format!("{name} is hidden. It is listed under Ignored & hidden.")
            } else {
                format!("{name} is shown again.")
            };
            show_notice(&ui, &message, false);
        }
        let id = id.to_string();
        h.spawn(async move { eng.modify_override(id, |o| o.hidden = hidden).await });
    });

    let (eng, h) = (engine.clone(), rt.clone());
    state.on_set_auto(move |id, auto| {
        let eng = eng.clone();
        let id = id.to_string();
        // "Automatic" by default for this app's source: no override needed.
        let default_auto = eng.app(&id).map(|a| eng.settings().auto_install(a.target.kind())).unwrap_or(false);
        h.spawn(async move {
            eng.modify_override(id, |o| {
                o.policy = match (auto, default_auto) {
                    (true, true) | (false, false) => UpdatePolicy::Inherit,
                    (true, false) => UpdatePolicy::Auto,
                    (false, true) => UpdatePolicy::Manual,
                }
            })
            .await
        });
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    state.on_edit(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(app) = eng.app(&id) else { return };
        let es = ui.global::<EditState>();
        write_form(&es, &edit::form_from(&app));
        es.set_is_new(false);
        es.set_id(id);
        es.set_title(format!("Edit entry — {}", app.package.name).into());
        es.set_detected(edit::detected_text(&app).into());
        let can_pin = app.package.source == am_core::SourceKind::WinGet && !app.package.source_id.is_empty();
        es.set_can_pin(can_pin);
        es.set_pin_id(app.package.source_id.as_str().into());
        es.set_open(true);
    });

    let weak = ui.as_weak();
    state.on_add_github_app(move || {
        if let Some(ui) = weak.upgrade() {
            install_dialog::open(&ui, "");
        }
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    state.on_uninstall(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(app) = eng.app(&id) else { return };
        let managed = Engine::is_managed_portable(&app);
        let custom = id.starts_with("github:") && !managed;
        let cs = ui.global::<ConfirmState>();
        if managed {
            cs.set_title(format!("Uninstall {}?", app.name).into());
            let dir = app.package.install_location.as_ref().map(|d| format!(" ({})", d.display())).unwrap_or_default();
            cs.set_text(format!("App Manager deletes its folder{dir} and its shortcuts.").into());
            cs.set_action("Uninstall".into());
        } else if custom {
            cs.set_title(format!("Stop tracking {}?", app.name).into());
            cs.set_text("App Manager forgets it. Files that were installed stay where they are.".into());
            cs.set_action("Stop tracking".into());
        } else {
            let how = match &app.target {
                UpdateTarget::WinGet { id, detected: true } => format!("WinGet uninstalls {id} silently."),
                UpdateTarget::Other { kind, id } if app.target.uses_detected_availability(&app.package) => {
                    let admin = if *kind == am_core::SourceKind::Chocolatey {
                        " (asks for administrator approval)"
                    } else {
                        ""
                    };
                    format!("{} uninstalls {id}{admin}.", kind.label())
                }
                _ => "The app's own uninstaller is started.".to_string(),
            };
            cs.set_title(format!("Uninstall {}?", app.name).into());
            cs.set_text(how.into());
            cs.set_action("Uninstall".into());
        }
        let (eng, h, id) = (eng.clone(), h.clone(), id.to_string());
        with_ui(|u| {
            u.confirm = Some(Box::new(move || {
                if custom {
                    eng.remove_custom(&id);
                } else {
                    h.spawn(async move { eng.uninstall(id).await });
                }
            }))
        });
        cs.set_open(true);
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    state.on_open_location(move |id| {
        let Some(app) = eng.app(&id) else { return };
        let item = to_item(&app, None, None, false);
        if let Err(e) = open::that_detached(item.location.as_str())
            && let Some(ui) = weak.upgrade()
        {
            show_notice(&ui, &format!("Could not open {}: {e}", item.location), true);
        }
    });

    let weak = ui.as_weak();
    state.on_launch(move |id| {
        let Some(target) = with_ui(|u| u.launchers.get(id.as_str()).cloned()) else { return };
        let weak = weak.clone();
        // Starting can wait for the shell (or a UAC prompt): not on the UI thread.
        std::thread::spawn(move || {
            if let Err(e) = am_sources::launch::start(&target) {
                tracing::warn!("could not start {target:?}: {e}");
                let _ = weak
                    .upgrade_in_event_loop(move |ui| show_notice(&ui, &format!("Could not start the app: {e}"), true));
            }
        });
    });

    let weak = ui.as_weak();
    state.on_dismiss_notice(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<AppState>().set_notice(SharedString::new());
        }
    });
}

/// "Track an app": adds an app that is already installed by its GitHub
/// releases, without installing anything.
fn open_track_dialog(ui: &MainWindow, repo: &str) {
    let es = ui.global::<EditState>();
    let mut form = edit::new_github_form();
    form.repo = repo.to_string();
    write_form(&es, &form);
    es.set_is_new(true);
    es.set_id(SharedString::new());
    es.set_title("Track a GitHub app".into());
    es.set_detected("Track an app that is already installed but not found by the scan (for example a portable ZIP app) by its GitHub releases. To fix an installed app that was matched wrongly, use Edit entry on it instead.".into());
    es.set_can_pin(false);
    es.set_open(true);
}

fn wire_edit(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let es = ui.global::<EditState>();

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    es.on_save(move || {
        let Some(ui) = weak.upgrade() else { return };
        let es = ui.global::<EditState>();
        let form = read_form(&es);
        let id = es.get_id().to_string();
        if es.get_is_new() {
            let ov = match edit::override_from(&form, &Override::default(), "", None) {
                Ok(ov) => ov,
                Err(e) => return es.set_error(e.into()),
            };
            es.set_open(false);
            let (eng, weak) = (eng.clone(), weak.clone());
            h.spawn(async move {
                let result = eng.add_github_app(form.name.clone(), ov).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        match result {
                            Ok(_) => show_notice(
                                &ui,
                                &format!("Added {}. Use Update to install the latest release.", form.name.trim()),
                                false,
                            ),
                            Err(e) => show_notice(&ui, &format!("Could not add the app: {e:#}"), true),
                        }
                    }
                });
            });
            return;
        }
        let Some(app) = eng.app(&id) else {
            es.set_open(false);
            return;
        };
        let pin_id = es.get_can_pin().then(|| app.package.source_id.clone());
        match edit::override_from(&form, &app.over, &app.package.name, pin_id.as_deref()) {
            Ok(ov) => {
                es.set_open(false);
                let eng = eng.clone();
                h.spawn(async move { eng.save_override(id, ov).await });
            }
            Err(e) => es.set_error(e.into()),
        }
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    es.on_reset(move || {
        let Some(ui) = weak.upgrade() else { return };
        let es = ui.global::<EditState>();
        let id = es.get_id().to_string();
        es.set_open(false);
        let eng = eng.clone();
        h.spawn(async move {
            eng.modify_override(id, |o| {
                *o = Override { last_installed_version: o.last_installed_version.clone(), ..Override::default() };
            })
            .await
        });
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    es.on_check_release(move || {
        let Some(ui) = weak.upgrade() else { return };
        let es = ui.global::<EditState>();
        let mut form = read_form(&es);
        form.source_index = edit::SOURCE_GITHUB;
        // Validate only the GitHub part.
        form.version_index = 0;
        if form.method_index >= 3 && form.zip_target.trim().is_empty() {
            form.zip_target = "-".into();
        }
        let binding = match edit::override_from(&form, &Override::default(), "", None) {
            Ok(Override { binding: am_core::SourceBinding::GitHub(b), .. }) => b,
            Ok(_) => return,
            Err(e) => return es.set_preview(e.into()),
        };
        es.set_preview_busy(true);
        es.set_preview("Checking…".into());
        let (eng, weak) = (eng.clone(), weak.clone());
        h.spawn(async move {
            let text = match eng.preview_github(&binding).await {
                Ok(t) => t,
                Err(e) => format!("{e:#}"),
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    let es = ui.global::<EditState>();
                    es.set_preview(text.into());
                    es.set_preview_busy(false);
                }
            });
        });
    });

    let weak = ui.as_weak();
    es.on_browse_folder(move || {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(dir) = rfd::FileDialog::new().set_title("Install folder of the ZIP app").pick_folder() {
            ui.global::<EditState>().set_zip_target(dir.display().to_string().into());
        }
    });

    let weak = ui.as_weak();
    es.on_browse_exe(move || {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(file) = rfd::FileDialog::new()
            .set_title("Executable with the version")
            .add_filter("Programs", &["exe", "dll"])
            .pick_file()
        {
            ui.global::<EditState>().set_version_path(file.display().to_string().into());
        }
    });
}

fn wire_settings(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let ss = ui.global::<SettingsState>();

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    ss.on_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let old = eng.settings();
        let new = read_settings(&ui, &old);
        ui.invoke_apply_theme(theme_index(new.theme));
        let github_on = new.github_enabled && !old.github_enabled;
        eng.save_settings(new.clone());
        explore_ui::set_github(&ui, &new);
        lists_ui::refresh(&ui);
        if github_on {
            // GitHub links were not checked while the source was off.
            let eng = eng.clone();
            h.spawn(async move { eng.refresh().await });
        }
        // The filter lists GitHub only while it is on.
        rebuild(&ui);
    });

    let weak = ui.as_weak();
    ss.on_browse_github_folder(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(dir) = rfd::FileDialog::new().set_title("Folder for portable GitHub apps").pick_folder() else {
            return;
        };
        let ss = ui.global::<SettingsState>();
        ss.set_github_folder(dir.display().to_string().into());
        ss.invoke_changed();
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ss.on_export_data(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(path) =
            rfd::FileDialog::new().set_file_name("app-manager-entries.json").add_filter("JSON", &["json"]).save_file()
        else {
            return;
        };
        match eng.export(&path) {
            Ok(()) => show_notice(&ui, &format!("Saved to {}", path.display()), false),
            Err(e) => show_notice(&ui, &format!("Export failed: {e:#}"), true),
        }
    });

    let eng = engine.clone();
    ss.on_open_data_folder(move || {
        let _ = open::that_detached(&eng.paths().data_dir);
    });

    let eng = engine.clone();
    ss.on_clear_history(move || eng.clear_history());
}

/// Starts an update, first asking to close apps that are running.
fn request_update(weak: &slint::Weak<MainWindow>, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, fps: Vec<String>) {
    // The running App Manager cannot replace its own files like other
    // apps: its own entry goes to the self-update.
    let (own, fps): (Vec<String>, Vec<String>) =
        fps.into_iter().partition(|fp| engine.app(fp).is_some_and(|a| Engine::is_self(&a)));
    if !own.is_empty()
        && let Some(ui) = weak.upgrade()
    {
        if fps.is_empty() {
            updater::update_self(&ui, engine, rt);
            return;
        }
        show_notice(
            &ui,
            "App Manager was left out: it updates itself, with Update in Settings → App Manager once these updates are done.",
            false,
        );
    }
    if fps.is_empty() {
        if let Some(ui) = weak.upgrade() {
            show_notice(&ui, "Everything is up to date.", false);
        }
        return;
    }
    for fp in &fps {
        with_ui(|u| u.busy.insert(fp.clone(), ("Checking whether it is running…".into(), -1.0)));
        refresh_row(fp);
    }
    if let Some(ui) = weak.upgrade() {
        update_status(&ui);
    }
    let (eng, h, weak) = (engine.clone(), rt.clone(), weak.clone());
    rt.spawn(async move {
        let check = { let eng = eng.clone(); let fps = fps.clone(); tokio::task::spawn_blocking(move || eng.running(&fps)) };
        let running = check.await.unwrap_or_default();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if running.is_empty() {
                start_update(&ui, &eng, &h, fps, UpdateOptions::default());
                return;
            }
            // Ask; the rows are not busy while the dialog is open.
            for fp in &fps {
                with_ui(|u| u.busy.remove(fp));
                refresh_row(fp);
            }
            update_status(&ui);
            let rs = ui.global::<RunningState>();
            if running.len() == 1 {
                let r = &running[0];
                rs.set_title(format!("Close {} to update it?", r.name).into());
            } else {
                rs.set_title(format!("Close {} running apps to update them?", running.len()).into());
            }
            rs.set_text(
                "Running apps are closed before their update. An app that does not close within a few seconds is ended, so save your work in it first. Updating a running app usually fails or only finishes after a restart."
                    .into(),
            );
            let lines: Vec<String> = running.iter().map(|r| format!("{} — {}", r.name, r.summary())).collect();
            rs.set_apps(lines.join("\n").into());
            rs.set_can_skip(fps.len() > running.len());
            let running_fps: Vec<String> = running.iter().map(|r| r.fingerprint.clone()).collect();
            with_ui(|u| u.pending_update = Some((fps, running_fps)));
            rs.set_open(true);
        });
    });
}

fn start_update(
    ui: &MainWindow,
    engine: &Arc<Engine>,
    rt: &tokio::runtime::Handle,
    fps: Vec<String>,
    options: UpdateOptions,
) {
    if fps.is_empty() {
        return;
    }
    for fp in &fps {
        with_ui(|u| u.busy.insert(fp.clone(), ("Queued…".into(), -1.0)));
        refresh_row(fp);
    }
    update_status(ui);
    let eng = engine.clone();
    rt.spawn(async move { eng.update_with(fps, options).await });
}

fn wire_ops(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let os = ui.global::<OpsState>();
    let eng = engine.clone();
    os.on_cancel(move |id| eng.cancel_operation(id as u64));

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    os.on_retry(move |id| {
        let Some(retry) = eng.take_retry(id as u64) else { return };
        match retry {
            // Through the UI, so a running app is asked about again.
            Retry::Update { fingerprint } => request_update(&weak, &eng, &h, vec![fingerprint]),
            Retry::Uninstall { fingerprint } => {
                let eng = eng.clone();
                h.spawn(async move { eng.uninstall(fingerprint).await });
            }
            Retry::Install { kind, id, name, options } => {
                let eng = eng.clone();
                h.spawn(async move { eng.install_package(kind, id, name, options).await });
            }
            Retry::InstallGithub(request) => {
                let eng = eng.clone();
                h.spawn(async move { eng.install_github_app(request).await });
            }
            Retry::InstallListApp(app) => {
                let eng = eng.clone();
                h.spawn(async move { eng.install_list(vec![app]).await });
            }
        }
    });

    let weak = ui.as_weak();
    os.on_show_log(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let Some((title, text)) = with_ui(|u| {
            u.ops
                .iter()
                .find(|o| o.id == id as u64)
                .map(|o| (format!("{} · {}", o.name, o.kind.label()), o.log.join("\n")))
        }) else {
            return;
        };
        let os = ui.global::<OpsState>();
        os.set_log_title(title.into());
        os.set_log_text(text.into());
        os.set_log_open(true);
    });

    let eng = engine.clone();
    os.on_clear_finished(move || eng.clear_finished_operations());
}

fn wire_running(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let rs = ui.global::<RunningState>();

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    rs.on_close_and_update(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((all, running)) = with_ui(|u| u.pending_update.take()) else { return };
        let reopen = ui.global::<RunningState>().get_reopen();
        start_update(&ui, &eng, &h, all, UpdateOptions { close: running, reopen });
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    rs.on_update_anyway(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((all, _)) = with_ui(|u| u.pending_update.take()) else { return };
        start_update(&ui, &eng, &h, all, UpdateOptions::default());
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    rs.on_skip_running(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((all, running)) = with_ui(|u| u.pending_update.take()) else { return };
        let rest: Vec<String> = all.into_iter().filter(|fp| !running.contains(fp)).collect();
        start_update(&ui, &eng, &h, rest, UpdateOptions::default());
    });

    rs.on_cancel(|| {
        with_ui(|u| u.pending_update = None);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_summary() {
        use am_sources::ops::{OpKind, Ops, Retry};
        let ops = Ops::default();
        let retry = |fp: &str| Retry::Update { fingerprint: fp.into() };
        let a = ops.queue("a", "A", OpKind::Update, retry("a"));
        ops.start(a);
        assert_eq!(ops_summary(&ops.snapshot()), "1 running");
        let b = ops.queue("b", "B", OpKind::Update, retry("b"));
        assert_eq!(ops_summary(&ops.snapshot()), "1 running · 1 waiting");
        ops.finish(a, Err(&anyhow::anyhow!("boom")));
        assert_eq!(ops_summary(&ops.snapshot()), "1 waiting · 1 failed");
        ops.cancel(b);
        assert_eq!(ops_summary(&ops.snapshot()), "1 failed · 1 cancelled");
        let c = ops.queue("c", "C", OpKind::Install, retry("c"));
        ops.start(c);
        ops.finish(c, Ok(String::new()));
        assert_eq!(ops_summary(&ops.snapshot()), "1 done · 1 failed · 1 cancelled");
    }

    #[test]
    fn finished_updates_are_noticed_once() {
        use am_sources::ops::{OpKind, Ops, Retry};
        let ops = Ops::default();
        let queue = |fp: &str, kind| {
            let id = ops.queue(fp, fp, kind, Retry::Update { fingerprint: fp.into() });
            ops.start(id);
            id
        };
        let (a, b, c) = (queue("a", OpKind::Update), queue("b", OpKind::Update), queue("c", OpKind::Install));
        let running = ops.snapshot();
        assert!(newly_updated(&[], &running).is_empty());
        ops.finish(a, Ok(String::new()));
        ops.finish(b, Err(&anyhow::anyhow!("boom")));
        ops.finish(c, Ok(String::new()));
        let finished = ops.snapshot();
        // A failed update can be tried again right away.
        assert_eq!(newly_updated(&running, &finished), ["a"]);
        assert!(newly_updated(&finished, &finished).is_empty());
    }

    #[test]
    fn view_mode_indices_roundtrip() {
        // 2 was the small tiles view, which is gone.
        for i in [0, 1, 3] {
            assert_eq!(view_index(view_from_index(i)), i);
        }
    }
}
