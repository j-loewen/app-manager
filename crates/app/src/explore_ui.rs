//! The Explore page: GitHub shelves and searches, WinGet search results,
//! and whether each app is installed already.

use crate::{AppState, ExploreItem, ExploreState, MainWindow, install_dialog, view, with_ui};
use am_core::source::{InstallOptions, SearchHit};
use am_core::{ResolvedApp, SourceKind, UpdateTarget};
use am_sources::engine::Engine;
use am_sources::explore::{CATEGORIES, ExploreResult};
use am_sources::ops::Operation;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
struct Page {
    github: Option<ExploreResult>,
    winget: Vec<SearchHit>,
    avatars: HashMap<String, slint::Image>,
    /// Counts searches, so a slow answer to an older one is dropped.
    generation: u64,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::new(Page::default());
}

/// Whether an Explore entry is installed: 0 no, 1 yes, 2 with an update,
/// with the installed app's fingerprint.
pub fn installed_state(apps: &[ResolvedApp], key: &str) -> (i32, Option<String>) {
    let found = if let Some(repo) = key.strip_prefix("github:") {
        apps.iter().find(|a| match &a.target {
            UpdateTarget::GitHub(b) => {
                b.owner_repo().is_some_and(|(o, r)| format!("{o}/{r}").eq_ignore_ascii_case(repo))
            }
            _ => false,
        })
    } else if let Some(id) = key.strip_prefix("winget:") {
        apps.iter().find(|a| match &a.target {
            UpdateTarget::WinGet { id: target, .. } => target.eq_ignore_ascii_case(id),
            _ => a.package.source == SourceKind::WinGet && a.package.source_id.eq_ignore_ascii_case(id),
        })
    } else {
        None
    };
    match found {
        Some(app) => (if app.has_update { 2 } else { 1 }, Some(app.package.fingerprint.clone())),
        None => (0, None),
    }
}

/// The operation key an install of `key` runs under.
fn op_key(key: &str) -> String {
    match key.strip_prefix("github:") {
        Some(repo) => format!("install:github:{}", repo.to_lowercase()),
        None => format!("install:winget:{}", key.trim_start_matches("winget:").to_lowercase()),
    }
}

/// `47448` → `47k`, `2481` → `2.5k`
pub fn stars_text(stars: u64) -> String {
    match stars {
        s if s >= 10_000 => format!("{}k", s / 1000),
        s if s >= 1000 => format!("{:.1}k", s as f64 / 1000.0),
        s => s.to_string(),
    }
}

pub(crate) fn state_of(apps: &[ResolvedApp], ops: &[Operation], key: &str) -> (i32, Option<String>) {
    let (state, fp) = installed_state(apps, key);
    let installing = |k: &str| ops.iter().any(|o| o.key == k && o.state.is_active());
    let busy = installing(&op_key(key)) || fp.as_deref().is_some_and(installing);
    (if busy { 3 } else { state }, fp)
}

fn entry(key: String, name: &str, owner: &str, icon: Option<slint::Image>) -> ExploreItem {
    let (r, g, b) = view::tint(name);
    ExploreItem {
        key: key.into(),
        name: name.into(),
        owner: owner.into(),
        initial: view::initial(name).into(),
        tint: slint::Color::from_rgb_u8(r, g, b),
        has_icon: icon.is_some(),
        icon: icon.unwrap_or_default(),
        ..Default::default()
    }
}

/// Rebuilds the page's entries (after a search, an install, a rescan).
pub fn refresh(ui: &MainWindow) {
    // Opening the page refreshes it.
    if ui.global::<AppState>().get_page() != "explore" {
        return;
    }
    let es = ui.global::<ExploreState>();
    let (github, winget) = with_ui(|u| {
        PAGE.with(|p| {
            let p = p.borrow();
            let github: Vec<ExploreItem> = p
                .github
                .iter()
                .flat_map(|r| &r.repos)
                .map(|repo| {
                    let key = format!("github:{}", repo.repo);
                    let (state, fp) = state_of(&u.apps, &u.ops, &key);
                    let mut meta: Vec<&str> = Vec::new();
                    for part in [&repo.language, &repo.release, &repo.released] {
                        if !part.is_empty() {
                            meta.push(part);
                        }
                    }
                    ExploreItem {
                        description: repo.description.as_str().into(),
                        stars: stars_text(repo.stars).into(),
                        meta: meta.join(" · ").into(),
                        state,
                        settled: fp.is_some_and(|fp| u.settled.contains(&fp)),
                        url: repo.url.as_str().into(),
                        ..entry(key, &repo.name, &repo.owner, p.avatars.get(&repo.owner.to_lowercase()).cloned())
                    }
                })
                .collect();
            let winget: Vec<ExploreItem> = p
                .winget
                .iter()
                .map(|hit| {
                    let key = format!("winget:{}", hit.id);
                    let (state, fp) = state_of(&u.apps, &u.ops, &key);
                    let settled = fp.as_ref().is_some_and(|fp| u.settled.contains(fp));
                    let icon = fp.and_then(|fp| u.icons.get(&fp).cloned());
                    ExploreItem {
                        meta: hit.version.as_str().into(),
                        state,
                        settled,
                        ..entry(key, &hit.name, &hit.id, icon)
                    }
                })
                .collect();
            (github, winget)
        })
    });
    es.set_items(ModelRc::new(VecModel::from(github)));
    es.set_winget(ModelRc::new(VecModel::from(winget)));
}

fn heading(category: usize, text: &str) -> String {
    if text.is_empty() {
        format!("GitHub · {}", CATEGORIES.get(category).map_or("Popular", |c| c.label))
    } else {
        format!("GitHub · results for \"{text}\"")
    }
}

/// Whether GitHub can be browsed: the source is on and there is a token.
/// GitHub's search without a token cannot tell which repos have a download
/// for this PC, so the page then searches WinGet only.
pub fn github_browsable(settings: &am_core::settings::Settings) -> bool {
    settings.github_enabled && !settings.github_token.trim().is_empty()
}

/// Follows the GitHub settings: shows or hides GitHub on the page.
pub fn set_github(ui: &MainWindow, settings: &am_core::settings::Settings) {
    let es = ui.global::<ExploreState>();
    es.set_github_source(settings.github_enabled);
    let browsable = github_browsable(settings);
    if es.get_github() == browsable {
        return;
    }
    es.set_github(browsable);
    PAGE.with(|p| {
        let mut p = p.borrow_mut();
        p.generation += 1;
        p.github = None;
    });
    es.set_busy(false);
    es.set_note(SharedString::new());
    es.set_note_error(false);
    if ui.global::<AppState>().get_page() == "explore" {
        es.invoke_opened();
    }
    refresh(ui);
}

/// Runs the search the page shows: the chosen shelf, or the typed text on
/// GitHub and WinGet at the same time.
fn search(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let es = ui.global::<ExploreState>();
    let github = es.get_github();
    let text = es.get_text().trim().to_string();
    let category = es.get_category().max(0) as usize;
    let generation = PAGE.with(|p| {
        let mut p = p.borrow_mut();
        p.generation += 1;
        p.github = None;
        p.winget.clear();
        p.generation
    });
    es.set_heading(heading(category, &text).into());
    es.set_busy(github);
    es.set_note(SharedString::new());
    es.set_note_error(false);
    es.set_winget_for(text.as_str().into());
    es.set_winget_busy(!text.is_empty());
    refresh(ui);

    let (eng, weak, t) = (engine.clone(), ui.as_weak(), text.clone());
    if github {
        rt.spawn(async move {
            let result = eng.explore(category, &t).await;
            let owners: Vec<(String, String)> = result
                .as_ref()
                .map(|r| r.repos.iter().map(|x| (x.owner.clone(), x.avatar_url.clone())).collect())
                .unwrap_or_default();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if PAGE.with(|p| p.borrow().generation) != generation {
                    return;
                }
                let es = ui.global::<ExploreState>();
                es.set_busy(false);
                match result {
                    Ok(r) => {
                        es.set_note_error(r.stale.is_some());
                        es.set_note(r.stale.clone().unwrap_or_default().into());
                        PAGE.with(|p| p.borrow_mut().github = Some(r));
                    }
                    Err(e) => {
                        es.set_note_error(true);
                        es.set_note(format!("{e:#}").into());
                    }
                }
                refresh(&ui);
            });
            // Avatars one by one; each shows up as it arrives.
            let mut seen = std::collections::HashSet::new();
            for (owner, url) in owners {
                let lower = owner.to_lowercase();
                if !seen.insert(lower.clone()) {
                    continue;
                }
                let Some(file) = eng.explore_avatar(&owner, &url).await else { continue };
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if PAGE.with(|p| p.borrow().avatars.contains_key(&lower)) {
                        return;
                    }
                    if let Ok(image) = slint::Image::load_from_path(&file) {
                        PAGE.with(|p| p.borrow_mut().avatars.insert(lower, image));
                        refresh(&ui);
                    }
                });
            }
        });
    }

    if !text.is_empty() {
        let (eng, weak) = (engine.clone(), ui.as_weak());
        rt.spawn(async move {
            let hits = eng.search_winget(&text).await;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if PAGE.with(|p| p.borrow().generation) != generation {
                    return;
                }
                let es = ui.global::<ExploreState>();
                es.set_winget_busy(false);
                match hits {
                    Ok(mut hits) => {
                        hits.truncate(8);
                        PAGE.with(|p| p.borrow_mut().winget = hits);
                    }
                    Err(e) => {
                        tracing::warn!("WinGet search failed: {e:#}");
                        es.set_winget_for(SharedString::new());
                    }
                }
                refresh(&ui);
            });
        });
    }
}

pub fn wire(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let es = ui.global::<ExploreState>();
    let labels: Vec<SharedString> = CATEGORIES.iter().map(|c| c.label.into()).collect();
    es.set_categories(ModelRc::new(VecModel::from(labels)));
    es.set_heading(heading(0, "").into());

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    es.on_opened(move || {
        let Some(ui) = weak.upgrade() else { return };
        let es = ui.global::<ExploreState>();
        let loaded = PAGE.with(|p| p.borrow().github.is_some());
        if es.get_github() && !loaded && !es.get_busy() {
            search(&ui, &eng, &h);
        } else {
            refresh(&ui);
        }
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    es.on_search(move || {
        if let Some(ui) = weak.upgrade() {
            search(&ui, &eng, &h);
        }
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    es.on_pick_category(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let es = ui.global::<ExploreState>();
        es.set_category(index);
        es.set_text(SharedString::new());
        search(&ui, &eng, &h);
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    es.on_install(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        let (state, fp) = with_ui(|u| installed_state(&u.apps, &key));
        if state == 2
            && let Some(fp) = fp
        {
            ui.global::<AppState>().invoke_update(fp.into());
            return;
        }
        if let Some(repo) = key.strip_prefix("github:") {
            install_dialog::open(&ui, repo);
        } else if let Some(id) = key.strip_prefix("winget:") {
            let name = PAGE.with(|p| p.borrow().winget.iter().find(|h| h.id == id).map(|h| h.name.clone()));
            let (eng, id) = (eng.clone(), id.to_string());
            h.spawn(async move {
                eng.install_package(SourceKind::WinGet, id.clone(), name.unwrap_or(id), InstallOptions::default()).await
            });
        }
        refresh(&ui);
    });

    let weak = ui.as_weak();
    es.on_open_page(move |url| {
        if url.starts_with("https://github.com/")
            && let Err(e) = open::that_detached(url.as_str())
            && let Some(ui) = weak.upgrade()
        {
            crate::show_notice(&ui, &format!("Could not open {url}: {e}"), true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::identity::resolve;
    use am_core::{GithubBinding, Override, Package, SourceBinding};

    fn app(fp: &str, source: SourceKind, id: &str, ov: Override) -> ResolvedApp {
        let p = Package {
            fingerprint: fp.into(),
            name: "App".into(),
            installed_version: "1.0".into(),
            source,
            source_id: id.into(),
            ..Default::default()
        };
        resolve(&p, &ov, None, None, false)
    }

    #[test]
    fn matches_installed_apps() {
        let github = Override {
            binding: SourceBinding::GitHub(GithubBinding {
                repo: "https://github.com/Owner/Tool".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let apps = vec![
            app("arp:user:AppManager.GitHub.Owner.Tool", SourceKind::Local, "", github),
            app("arp:machine64:git", SourceKind::WinGet, "Git.Git", Override::default()),
        ];
        assert_eq!(
            installed_state(&apps, "github:owner/tool"),
            (1, Some("arp:user:AppManager.GitHub.Owner.Tool".into()))
        );
        assert_eq!(installed_state(&apps, "winget:git.git").0, 1);
        assert_eq!(installed_state(&apps, "github:other/tool"), (0, None));
        assert_eq!(installed_state(&apps, "winget:Other.App"), (0, None));
        assert_eq!(op_key("github:Owner/Tool"), "install:github:owner/tool");
        assert_eq!(op_key("winget:Git.Git"), "install:winget:git.git");
    }

    #[test]
    fn star_counts() {
        assert_eq!(stars_text(47448), "47k");
        assert_eq!(stars_text(2481), "2.5k");
        assert_eq!(stars_text(312), "312");
    }
}
