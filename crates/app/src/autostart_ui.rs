//! The Autostart page: what starts with Windows, and adding an app to it.

use crate::{
    AppState, AutostartApp, AutostartItem, AutostartState, ConfirmState, MainWindow, SettingsState, desktop,
    show_notice, view, with_ui,
};
use am_core::settings::Settings;
use am_sources::autostart::{self, Added, Entry, Hive, NewEntry, Place};
use am_sources::engine::Engine;
use am_sources::launch::Target;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Default)]
struct Autostart {
    engine: Option<Arc<Engine>>,
    entries: Vec<Entry>,
    icons: HashMap<PathBuf, slint::Image>,
    /// Entries being changed, with the state a switch is moving to.
    busy: HashMap<String, bool>,
    /// The latest scan; results of older ones are dropped.
    scan: u64,
    /// A scan knew the installed apps, which give the entries their names.
    named: bool,
    /// What the Add dialog adds.
    pick: Option<(String, Target)>,
}

thread_local! {
    static STATE: RefCell<Autostart> = RefCell::new(Autostart::default());
}

fn state<R>(f: impl FnOnce(&mut Autostart) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Reads the entries off the UI thread and shows them.
fn scan(ui: &MainWindow, engine: &Arc<Engine>) {
    ui.global::<AutostartState>().set_loading(true);
    let apps = engine.apps();
    let number = state(|s| {
        s.scan += 1;
        s.named |= !apps.is_empty();
        s.scan
    });
    let dir = engine.paths().cache_dir.join("autostart-icons");
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let entries = autostart::scan(&apps, &dir);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let latest = state(|s| {
                if s.scan != number {
                    return false;
                }
                let mut icons = HashMap::new();
                for file in entries.iter().filter_map(|e| e.icon.as_ref()) {
                    if let Some(image) = s.icons.get(file).cloned().or_else(|| slint::Image::load_from_path(file).ok())
                    {
                        icons.insert(file.clone(), image);
                    }
                }
                s.icons = icons;
                s.entries = entries;
                true
            });
            if latest {
                ui.global::<AutostartState>().set_loading(false);
                refresh(&ui);
            }
        });
    });
}

/// Scans once the installed apps are known, for the number in the sidebar.
/// After that, opening the page scans.
pub fn apps_known(ui: &MainWindow) {
    let Some(engine) = state(|s| s.engine.clone().filter(|_| !s.named)) else { return };
    if cfg!(windows) && !engine.apps().is_empty() {
        scan(ui, &engine);
    }
}

/// The second line of an entry.
fn detail(e: &Entry) -> String {
    let what = match e.place {
        Place::Store => format!("Startup task {}", e.key.rsplit('\\').next().unwrap_or(&e.key)),
        _ if e.command.is_empty() => e.key.clone(),
        _ => e.command.clone(),
    };
    let about = [if e.windows { "Part of Windows" } else { e.publisher.as_str() }, e.locked.unwrap_or_default(), &what];
    about.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ")
}

fn matches(e: &Entry, search: &str) -> bool {
    let search = search.trim().to_lowercase();
    search.is_empty()
        || [&e.name, &e.publisher, &e.command, &e.key].iter().any(|t| t.to_lowercase().contains(&search))
        || e.place.label().to_lowercase().contains(&search)
}

/// Shows the known entries (after a scan, a search or a change).
pub fn refresh(ui: &MainWindow) {
    let page = ui.global::<AutostartState>();
    let system = page.get_show_system();
    let search = ui.global::<AppState>().get_search();
    let app_icons = with_ui(|u| u.icons.clone());
    let (items, count) = state(|s| {
        let listed: Vec<&Entry> = s.entries.iter().filter(|e| system || !e.windows).collect();
        let count = listed.iter().filter(|e| e.enabled).count();
        let items: Vec<AutostartItem> = listed
            .into_iter()
            .filter(|e| matches(e, &search))
            .map(|e| {
                let id = e.id();
                let icon = e
                    .icon
                    .as_ref()
                    .and_then(|f| s.icons.get(f))
                    .or_else(|| e.app.as_ref().and_then(|fp| app_icons.get(fp)));
                let (r, g, b) = view::tint(&e.name);
                AutostartItem {
                    name: e.name.as_str().into(),
                    detail: detail(e).into(),
                    command: e.command.as_str().into(),
                    place: e.place.label().into(),
                    initial: view::initial(&e.name).into(),
                    tint: slint::Color::from_rgb_u8(r, g, b),
                    has_icon: icon.is_some(),
                    icon: icon.cloned().unwrap_or_default(),
                    enabled: s.busy.get(&id).copied().unwrap_or(e.enabled),
                    busy: s.busy.contains_key(&id),
                    can_switch: e.can_switch(),
                    can_remove: e.can_remove(),
                    can_locate: e.program.as_ref().is_some_and(|p| p.is_absolute()) && !e.missing,
                    system: e.windows,
                    missing: e.missing,
                    id: id.into(),
                }
            })
            .collect();
        (items, count)
    });
    page.set_items(ModelRc::new(VecModel::from(items)));
    if state(|s| s.named || !s.entries.is_empty()) {
        page.set_count(count as i32);
    }
}

/// The switch in Settings changed App Manager's own entry.
pub fn own_entry_changed(ui: &MainWindow, engine: &Arc<Engine>) {
    if state(|s| s.named) {
        scan(ui, engine);
    }
}

fn find(id: &str) -> Option<Entry> {
    state(|s| s.entries.iter().find(|e| e.id() == id).cloned())
}

fn log_file(engine: &Engine) -> PathBuf {
    engine.paths().cache_dir.join("autostart.log")
}

/// `None` removes the entry.
fn change(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle, entry: Entry, to: Option<bool>) {
    let id = entry.id();
    if state(|s| s.busy.insert(id.clone(), to.unwrap_or(entry.enabled))).is_some() {
        return; // Being changed already.
    }
    refresh(ui);
    let (eng, weak) = (engine.clone(), ui.as_weak());
    rt.spawn(async move {
        let log = log_file(&eng);
        let result = match to {
            Some(on) => autostart::set_enabled(entry.clone(), on, log).await,
            None => autostart::remove(entry.clone(), log).await,
        };
        let action = match to {
            Some(true) => "autostart on",
            Some(false) => "autostart off",
            None => "removed from autostart",
        };
        eng.record(&id, &entry.name, action, entry.place.label(), result.as_ref().err());
        let _ = weak.upgrade_in_event_loop(move |ui| {
            state(|s| {
                s.busy.remove(&id);
                if result.is_ok() {
                    match to {
                        Some(on) => s.entries.iter_mut().filter(|e| e.id() == id).for_each(|e| e.enabled = on),
                        None => s.entries.retain(|e| e.id() != id),
                    }
                }
            });
            refresh(&ui);
            match result {
                Ok(()) if to.is_none() => {
                    show_notice(&ui, &format!("{} does not start with Windows any more.", entry.name), false);
                }
                Ok(()) => {}
                Err(e) => show_notice(&ui, &format!("Could not change {}: {e:#}", entry.name), true),
            }
            // It may be App Manager's own entry.
            ui.global::<SettingsState>().set_autostart(desktop::autostart_enabled());
            scan(&ui, &eng);
        });
    });
}

/// What removing an entry does.
fn remove_text(e: &Entry) -> String {
    let mut text = match e.place {
        Place::StartupFolder { .. } => format!("This moves {} from the Startup folder to the Recycle Bin.", e.key),
        Place::Task => format!("This deletes the scheduled task {}.", e.key.trim_start_matches('\\')),
        _ => format!("This deletes the entry {} from the registry.", e.key),
    };
    if e.other_triggers {
        text.push_str(" The task also runs at other times, for example to look for updates; those runs stop too.");
    }
    text.push_str(" The app stays installed.");
    if !matches!(e.place, Place::StartupFolder { .. }) {
        text.push_str(" To be able to undo it, switch the entry off instead.");
    }
    if matches!(e.place, Place::Run(Hive::Machine | Hive::Machine32) | Place::StartupFolder { all_users: true }) {
        text.push_str(" The entry is for all users of this PC, so Windows asks for an administrator.");
    }
    text
}

fn confirm(ui: &MainWindow, title: String, text: String, action: &str, then: impl FnOnce() + 'static) {
    let cs = ui.global::<ConfirmState>();
    cs.set_title(title.into());
    cs.set_text(text.into());
    cs.set_action(action.into());
    with_ui(|u| u.confirm = Some(Box::new(then)));
    cs.set_open(true);
}

/// Shows a file in the file manager.
fn locate(file: &std::path::Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer reads the quotes itself, so they are not escaped.
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", file.display()))
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    open::that_detached(file.parent().unwrap_or(file))
}

/// The installed apps that can be started, for the Add dialog.
fn fill_apps(ui: &MainWindow) {
    let page = ui.global::<AutostartState>();
    let search = page.get_add_search().trim().to_lowercase();
    let apps: Vec<AutostartApp> = with_ui(|u| {
        let mut apps: Vec<_> = u
            .apps
            .iter()
            .filter(|a| u.launchers.contains_key(&a.package.fingerprint))
            .filter(|a| a.name.to_lowercase().contains(&search))
            .collect();
        apps.sort_by_cached_key(|a| a.name.to_lowercase());
        apps.into_iter()
            .map(|a| {
                let icon = u.icons.get(&a.package.fingerprint);
                let (r, g, b) = view::tint(&a.name);
                AutostartApp {
                    id: a.package.fingerprint.as_str().into(),
                    name: a.name.as_str().into(),
                    initial: view::initial(&a.name).into(),
                    tint: slint::Color::from_rgb_u8(r, g, b),
                    has_icon: icon.is_some(),
                    icon: icon.cloned().unwrap_or_default(),
                }
            })
            .collect()
    });
    page.set_add_apps(ModelRc::new(VecModel::from(apps)));
}

/// Chooses what the Add dialog adds; `shown` is what it says about it.
fn choose(ui: &MainWindow, id: &str, shown: &str, pick: Option<(String, Target)>) {
    let page = ui.global::<AutostartState>();
    let store = matches!(pick, Some((_, Target::Packaged(_))));
    page.set_add_id(id.into());
    page.set_add_name(shown.into());
    page.set_add_no_args(store);
    page.set_add_error(SharedString::new());
    if store {
        page.set_add_args(SharedString::new());
    }
    state(|s| s.pick = pick);
}

pub fn wire(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let page = ui.global::<AutostartState>();
    state(|s| s.engine = Some(engine.clone()));
    page.set_show_system(engine.settings().autostart_show_system);

    let (eng, weak) = (engine.clone(), ui.as_weak());
    page.on_rescan(move || {
        if let Some(ui) = weak.upgrade() {
            scan(&ui, &eng);
        }
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    page.on_show_system_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let on = ui.global::<AutostartState>().get_show_system();
        eng.save_settings(Settings { autostart_show_system: on, ..eng.settings() });
        refresh(&ui);
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    page.on_switch(move |id, on| {
        let (Some(ui), Some(entry)) = (weak.upgrade(), find(&id)) else { return };
        if !entry.windows || on {
            return change(&ui, &eng, &h, entry, Some(on));
        }
        let (eng, h, weak) = (eng.clone(), h.clone(), weak.clone());
        confirm(
            &ui,
            format!("Switch off {}?", entry.name),
            "This is a system app: it is part of Windows. Without it, something in Windows may stop working. \
             You can switch it on again here."
                .into(),
            "Switch off",
            move || {
                if let Some(ui) = weak.upgrade() {
                    change(&ui, &eng, &h, entry, Some(false));
                }
            },
        );
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    page.on_remove(move |id| {
        let (Some(ui), Some(entry)) = (weak.upgrade(), find(&id)) else { return };
        let (eng, h, weak) = (eng.clone(), h.clone(), weak.clone());
        confirm(&ui, format!("Remove {} from autostart?", entry.name), remove_text(&entry), "Remove", move || {
            if let Some(ui) = weak.upgrade() {
                change(&ui, &eng, &h, entry, None);
            }
        });
    });

    let weak = ui.as_weak();
    page.on_locate(move |id| {
        let (Some(ui), Some(file)) = (weak.upgrade(), find(&id).and_then(|e| e.program)) else { return };
        if let Err(e) = locate(&file) {
            show_notice(&ui, &format!("Could not show {}: {e}", file.display()), true);
        }
    });

    let weak = ui.as_weak();
    page.on_open_add(move || {
        let Some(ui) = weak.upgrade() else { return };
        let page = ui.global::<AutostartState>();
        page.set_add_search(SharedString::new());
        page.set_add_args(SharedString::new());
        choose(&ui, "", "", None);
        fill_apps(&ui);
        page.set_add_open(true);
    });

    let weak = ui.as_weak();
    page.on_add_search_changed(move || {
        if let Some(ui) = weak.upgrade() {
            fill_apps(&ui);
        }
    });

    let weak = ui.as_weak();
    page.on_add_pick(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let found = with_ui(|u| {
            let app = u.apps.iter().find(|a| a.package.fingerprint == id.as_str())?;
            Some((app.name.clone(), u.launchers.get(id.as_str())?.clone()))
        });
        if let Some((name, target)) = found {
            choose(&ui, &id, &name.clone(), Some((name, target)));
        }
    });

    let weak = ui.as_weak();
    page.on_add_browse(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(file) = rfd::FileDialog::new()
            .set_title("Choose what starts with Windows")
            .add_filter("Programs, scripts and shortcuts", &["exe", "lnk", "bat", "cmd", "vbs", "com"])
            .add_filter("All files", &["*"])
            .pick_file()
        else {
            return;
        };
        let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let shown = file.display().to_string();
        let link = file.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"));
        let target = if link { Target::Shortcut(file) } else { Target::Program(file) };
        choose(&ui, "", &shown, Some((name, target)));
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    page.on_add(move || {
        let Some(ui) = weak.upgrade() else { return };
        let page = ui.global::<AutostartState>();
        let Some((name, target)) = state(|s| s.pick.clone()) else { return };
        page.set_add_busy(true);
        page.set_add_error(SharedString::new());
        let new = NewEntry { name: name.clone(), target, args: page.get_add_args().to_string() };
        let (eng, weak) = (eng.clone(), weak.clone());
        h.spawn(async move {
            let result = autostart::add(new, log_file(&eng)).await;
            if let Ok(added) = &result {
                let (key, action, place) = match added {
                    Added::New => {
                        (String::new(), "added to autostart", Place::StartupFolder { all_users: false }.label())
                    }
                    Added::SwitchedOn(e) => (e.id(), "autostart on", e.place.label()),
                };
                eng.record(&key, &name, action, place, None);
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let page = ui.global::<AutostartState>();
                page.set_add_busy(false);
                match result {
                    Ok(added) => {
                        page.set_add_open(false);
                        let text = match added {
                            Added::New => format!("{name} starts with Windows from now on."),
                            Added::SwitchedOn(_) => {
                                format!("{name} had an entry that was switched off. It is on again.")
                            }
                        };
                        show_notice(&ui, &text, false);
                        ui.global::<SettingsState>().set_autostart(desktop::autostart_enabled());
                        scan(&ui, &eng);
                    }
                    Err(e) => page.set_add_error(format!("{e:#}").into()),
                }
            });
        });
    });
}
