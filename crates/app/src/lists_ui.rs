//! Lists in the sidebar, the list page, sharing and "Add to list…".

use crate::{
    AppState, ConfirmState, ListEntry, ListNav, ListsState, MainWindow, SettingsState, Ui, install_dialog, show_notice,
    view, with_ui,
};
use am_core::lists::{AppList, ListApp, ListFile, ListSource};
use am_sources::engine::{Engine, folder_vars, list_app_for};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::sync::Arc;

#[derive(Default)]
struct Lists {
    all: Vec<AppList>,
    /// A shared list waiting for "Add list".
    import: Option<ListFile>,
    /// The app "Add to list…" was opened for.
    pick: Option<ListApp>,
}

thread_local! {
    static LISTS: RefCell<Lists> = RefCell::new(Lists::default());
}

fn current(ui: &MainWindow) -> Option<AppList> {
    let id = ui.global::<ListsState>().get_current_id() as i64;
    LISTS.with(|l| l.borrow().all.iter().find(|x| x.id == id).cloned())
}

fn page_id(page: &str) -> Option<i64> {
    page.strip_prefix("list:")?.parse().ok()
}

fn detail(app: &ListApp) -> String {
    match app.source {
        ListSource::Winget => format!("WinGet · {}", app.id),
        ListSource::Github => format!("GitHub · {}", app.repo),
    }
}

/// The rows for these apps, with whether each is installed.
/// An entry's state: 0 not installed, 1 installed, 2 update, 3 installing,
/// 4 cannot be installed (a GitHub app while the GitHub source is off).
fn state_of(u: &Ui, app: &ListApp, github: bool) -> (i32, Option<String>) {
    let (state, fp) = crate::explore_ui::state_of(&u.apps, &u.ops, &app.key());
    if state == 0 && app.source == ListSource::Github && !github { (4, None) } else { (state, fp) }
}

fn github_on(ui: &MainWindow) -> bool {
    ui.global::<SettingsState>().get_github_enabled()
}

fn entries(apps: &[ListApp], github: bool) -> Vec<ListEntry> {
    with_ui(|u| {
        apps.iter()
            .map(|app| {
                let key = app.key();
                let (state, fp) = state_of(u, app, github);
                let settled = fp.as_ref().is_some_and(|fp| u.settled.contains(fp));
                let icon = fp.and_then(|fp| u.icons.get(&fp).cloned());
                let (r, g, b) = view::tint(&app.name);
                ListEntry {
                    key: key.into(),
                    name: app.name.as_str().into(),
                    detail: detail(app).into(),
                    initial: view::initial(&app.name).into(),
                    tint: slint::Color::from_rgb_u8(r, g, b),
                    has_icon: icon.is_some(),
                    icon: icon.unwrap_or_default(),
                    state,
                    settled,
                }
            })
            .collect()
    })
}

/// New lists from the engine.
pub fn set_lists(ui: &MainWindow, lists: Vec<AppList>) {
    let nav: Vec<ListNav> = lists
        .iter()
        .map(|l| ListNav {
            id: l.id as i32,
            name: l.name.as_str().into(),
            count: l.apps.len() as i32,
            page: format!("list:{}", l.id).into(),
        })
        .collect();
    LISTS.with(|l| l.borrow_mut().all = lists);
    ui.global::<ListsState>().set_lists(ModelRc::new(VecModel::from(nav)));
    let state = ui.global::<AppState>();
    if let Some(id) = page_id(&state.get_page())
        && current(ui).is_none_or(|l| l.id != id)
    {
        // The open list was deleted.
        state.set_page("installed".into());
        state.invoke_view_changed();
    }
    refresh(ui);
}

/// Rebuilds the open list's rows (after list changes, installs, rescans).
pub fn refresh(ui: &MainWindow) {
    if page_id(&ui.global::<AppState>().get_page()).is_none() {
        return;
    }
    let ls = ui.global::<ListsState>();
    let Some(list) = current(ui) else { return };
    let rows = entries(&list.apps, github_on(ui));
    ls.set_missing(rows.iter().filter(|r| r.state == 0).count() as i32);
    ls.set_blocked(rows.iter().filter(|r| r.state == 4).count() as i32);
    ls.set_name(list.name.as_str().into());
    ls.set_description(list.description.as_str().into());
    ls.set_entries(ModelRc::new(VecModel::from(rows)));
}

fn open_edit(ui: &MainWindow, new: bool) {
    let ls = ui.global::<ListsState>();
    ls.set_edit_new(new);
    ls.set_edit_error(SharedString::new());
    ls.set_edit_busy(false);
    ls.set_edit_url(SharedString::new());
    if new {
        ls.set_edit_name(SharedString::new());
        ls.set_edit_description(SharedString::new());
    } else if let Some(list) = current(ui) {
        ls.set_edit_name(list.name.as_str().into());
        ls.set_edit_description(list.description.as_str().into());
    }
    ls.set_edit_open(true);
}

fn show_list(ui: &MainWindow, id: i64) {
    ui.global::<ListsState>().set_current_id(id as i32);
    ui.global::<AppState>().set_page(format!("list:{id}").into());
    refresh(ui);
}

/// Shows what a shared list would add.
fn preview(ui: &MainWindow, file: ListFile, notes: Vec<String>) {
    let ls = ui.global::<ListsState>();
    ls.set_edit_open(false);
    ls.set_preview_name(file.name.as_str().into());
    ls.set_preview_description(file.description.as_str().into());
    ls.set_preview_entries(ModelRc::new(VecModel::from(entries(&file.apps, github_on(ui)))));
    ls.set_preview_notes(notes.join("\n").into());
    LISTS.with(|l| l.borrow_mut().import = Some(file));
    ls.set_preview_open(true);
}

/// The confirmation text for installing these apps.
pub fn install_text(apps: &[ListApp]) -> String {
    let names: Vec<&str> = apps.iter().take(8).map(|a| a.name.as_str()).collect();
    let more = apps.len().saturating_sub(names.len());
    let mut text = names.join(", ");
    if more > 0 {
        text.push_str(&format!(" and {more} more"));
    }
    text.push_str(". WinGet packages install silently. GitHub apps use the settings saved in the list, otherwise the best download; portable apps go to %LOCALAPPDATA%\\Programs.");
    text
}

fn start_install(engine: &Arc<Engine>, rt: &tokio::runtime::Handle, apps: Vec<ListApp>) {
    let eng = engine.clone();
    rt.spawn(async move { eng.install_list(apps).await });
}

pub fn open_pick(ui: &MainWindow, app: ListApp) {
    let ls = ui.global::<ListsState>();
    ls.set_pick_title(format!("Add {} to a list", app.name).into());
    ls.set_pick_new_name(SharedString::new());
    ls.set_pick_error(SharedString::new());
    LISTS.with(|l| l.borrow_mut().pick = Some(app));
    ls.set_pick_open(true);
}

fn add_picked(ui: &MainWindow, engine: &Engine, id: i64) {
    let ls = ui.global::<ListsState>();
    let Some(app) = LISTS.with(|l| l.borrow().pick.clone()) else { return };
    let list_name = LISTS.with(|l| l.borrow().all.iter().find(|x| x.id == id).map(|x| x.name.clone()));
    match engine.add_to_list(id, &app) {
        Ok(()) => {
            ls.set_pick_open(false);
            // From the install dialog: the app is in the list, nothing to install now.
            ui.global::<crate::InstallState>().set_open(false);
            let target = list_name.unwrap_or_else(|| "the list".into());
            show_notice(ui, &format!("Added {} to {target}.", app.name), false);
        }
        Err(e) => ls.set_pick_error(format!("{e:#}").into()),
    }
}

pub fn wire(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let ls = ui.global::<ListsState>();

    let weak = ui.as_weak();
    ls.on_open(move |id| {
        if let Some(ui) = weak.upgrade() {
            show_list(&ui, id as i64);
        }
    });

    let weak = ui.as_weak();
    ls.on_new_list(move || {
        if let Some(ui) = weak.upgrade() {
            open_edit(&ui, true);
        }
    });

    let weak = ui.as_weak();
    ls.on_rename(move || {
        if let Some(ui) = weak.upgrade() {
            open_edit(&ui, false);
        }
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_save_edit(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ls = ui.global::<ListsState>();
        let (name, description) = (ls.get_edit_name().to_string(), ls.get_edit_description().to_string());
        let result = if ls.get_edit_new() {
            eng.create_list(&name, &description).map(|id| show_list(&ui, id))
        } else {
            eng.rename_list(ls.get_current_id() as i64, &name, &description)
        };
        match result {
            Ok(()) => ls.set_edit_open(false),
            Err(e) => ls.set_edit_error(format!("{e:#}").into()),
        }
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_import_file(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(path) =
            rfd::FileDialog::new().set_title("Import a list").add_filter("App list", &["json"]).pick_file()
        else {
            return;
        };
        match eng.read_list_file(&path) {
            Ok((file, notes)) => preview(&ui, file, notes),
            Err(e) => ui.global::<ListsState>().set_edit_error(format!("{e:#}").into()),
        }
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    ls.on_import_url(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ls = ui.global::<ListsState>();
        let url = ls.get_edit_url().trim().to_string();
        ls.set_edit_busy(true);
        ls.set_edit_error(SharedString::new());
        let (eng, weak) = (eng.clone(), weak.clone());
        h.spawn(async move {
            let result = eng.fetch_list(&url).await;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let ls = ui.global::<ListsState>();
                ls.set_edit_busy(false);
                match result {
                    Ok((file, notes)) => preview(&ui, file, notes),
                    Err(e) => ls.set_edit_error(format!("{e:#}").into()),
                }
            });
        });
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_confirm_import(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(file) = LISTS.with(|l| l.borrow_mut().import.take()) else { return };
        ui.global::<ListsState>().set_preview_open(false);
        match eng.import_list(&file) {
            Ok(id) => {
                show_list(&ui, id);
                show_notice(&ui, &format!("Imported a list with {}.", crate::apps(file.apps.len())), false);
            }
            Err(e) => show_notice(&ui, &format!("Could not add the list: {e:#}"), true),
        }
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_export(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(list) = current(&ui) else { return };
        let file_name = format!("{}.applist.json", am_sources::asset_pick::safe_file_name(&list.name));
        let Some(path) = rfd::FileDialog::new()
            .set_title("Export the list")
            .set_file_name(&file_name)
            .add_filter("App list", &["json"])
            .save_file()
        else {
            return;
        };
        match eng.export_list(list.id, &path) {
            Ok(()) => show_notice(&ui, &format!("Saved {}.", path.display()), false),
            Err(e) => show_notice(&ui, &format!("{e:#}"), true),
        }
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_delete(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(list) = current(&ui) else { return };
        let cs = ui.global::<ConfirmState>();
        cs.set_title(format!("Delete the list {}?", list.name).into());
        cs.set_text("The apps stay installed; only the list goes away.".into());
        cs.set_action("Delete".into());
        let eng = eng.clone();
        with_ui(|u| {
            u.confirm = Some(Box::new(move || {
                if let Err(e) = eng.delete_list(list.id) {
                    tracing::warn!("could not delete the list: {e:#}");
                }
            }))
        });
        cs.set_open(true);
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_remove(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        if let Err(e) = eng.remove_from_list(ui.global::<ListsState>().get_current_id() as i64, &key) {
            show_notice(&ui, &format!("{e:#}"), true);
        }
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    ls.on_install_all(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(list) = current(&ui) else { return };
        let github = github_on(&ui);
        let missing: Vec<ListApp> =
            with_ui(|u| list.apps.iter().filter(|a| state_of(u, a, github).0 == 0).cloned().collect());
        if missing.is_empty() {
            return;
        }
        let cs = ui.global::<ConfirmState>();
        cs.set_title(format!("Install {} from {}?", crate::apps(missing.len()), list.name).into());
        cs.set_text(install_text(&missing).into());
        cs.set_action("Install".into());
        let (eng, h) = (eng.clone(), h.clone());
        with_ui(|u| u.confirm = Some(Box::new(move || start_install(&eng, &h, missing))));
        cs.set_open(true);
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    ls.on_install_one(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(app) = current(&ui).and_then(|l| l.apps.into_iter().find(|a| a.key() == key.as_str())) else {
            return;
        };
        let github = github_on(&ui);
        let (state, fp) = with_ui(|u| state_of(u, &app, github));
        match (state, fp) {
            (2, Some(fp)) => ui.global::<AppState>().invoke_update(fp.into()),
            // Without saved settings, the dialog lets the user choose.
            (0, _) if app.source == ListSource::Github && app.install_as.is_empty() => {
                install_dialog::open(&ui, &app.repo)
            }
            (0, _) => start_install(&eng, &h, vec![app]),
            _ => {}
        }
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_add_app(move |fingerprint| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(app) = eng.app(&fingerprint) else { return };
        match list_app_for(&app, &folder_vars()) {
            Some(item) => open_pick(&ui, item),
            None => show_notice(
                &ui,
                &format!("{} cannot go in a list: lists hold WinGet packages and GitHub apps.", app.name),
                true,
            ),
        }
    });

    let weak = ui.as_weak();
    ls.on_add_explore(move |key, name| {
        let Some(ui) = weak.upgrade() else { return };
        let item = match (key.strip_prefix("github:"), key.strip_prefix("winget:")) {
            (Some(repo), _) => ListApp::github(repo, &name),
            (_, Some(id)) => ListApp::winget(id, &name),
            _ => return,
        };
        open_pick(&ui, item);
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_pick(move |id| {
        if let Some(ui) = weak.upgrade() {
            add_picked(&ui, &eng, id as i64);
        }
    });

    let (eng, weak) = (engine.clone(), ui.as_weak());
    ls.on_pick_new(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ls = ui.global::<ListsState>();
        match eng.create_list(&ls.get_pick_new_name(), "") {
            Ok(id) => add_picked(&ui, &eng, id),
            Err(e) => ls.set_pick_error(format!("{e:#}").into()),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_confirmation_names_the_apps() {
        let apps: Vec<ListApp> = (1..=10).map(|i| ListApp::winget(&format!("A.App{i}"), &format!("App {i}"))).collect();
        let text = install_text(&apps);
        assert!(text.starts_with("App 1, App 2"));
        assert!(text.contains("App 8 and 2 more."), "{text}");
        assert!(install_text(&apps[..1]).starts_with("App 1. WinGet"));
        assert_eq!(page_id("list:12"), Some(12));
        assert_eq!(page_id("installed"), None);
    }
}
