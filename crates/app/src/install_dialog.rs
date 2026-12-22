//! The "Install from GitHub" dialog: looks up a repo, lets the user pick a
//! download and a folder, and queues the install.

use crate::{InstallState, MainWindow, SettingsState, open_track_dialog};
use am_sources::asset_pick::{self, AssetKind, Candidate};
use am_sources::engine::{Engine, InstallAs, InstallChoice, InstallPreview, default_portable_folder, plan_install};
use am_sources::ops::GithubInstall;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::sync::Arc;

thread_local! {
    /// The release the dialog shows.
    static PREVIEW: RefCell<Option<InstallPreview>> = const { RefCell::new(None) };
}

/// `name — Installer · 45.2 MB`
pub fn asset_label(c: &Candidate) -> String {
    let kind = match c.kind {
        AssetKind::Installer => "Installer",
        AssetKind::Msi => "MSI package",
        AssetKind::Msix => "MSIX package",
        AssetKind::Zip => "ZIP archive",
        AssetKind::PortableExe => "Program",
    };
    format!("{} — {kind} · {:.1} MB", c.asset.name, c.asset.size as f64 / 1_048_576.0)
}

/// The dialog's `kind` and `exe-mode` for a download.
pub fn kind_index(kind: AssetKind) -> (i32, i32) {
    match kind {
        AssetKind::Installer => (0, 0),
        AssetKind::PortableExe => (0, 1),
        AssetKind::Msi => (1, 0),
        AssetKind::Msix => (2, 0),
        AssetKind::Zip => (3, 0),
    }
}

/// What the user chose in the dialog.
#[derive(Clone, Debug, Default)]
pub struct Choice {
    pub asset_index: usize,
    pub kind: i32,
    pub exe_mode: i32,
    pub name: String,
    pub folder: String,
    pub start_menu: bool,
    pub desktop: bool,
    pub register: bool,
    pub auto_update: bool,
    /// From the GitHub defaults in Settings.
    pub include_prereleases: bool,
    pub verify_checksums: bool,
}

/// Turns the dialog's choices into an install request.
pub fn request(preview: &InstallPreview, choice: &Choice) -> Result<GithubInstall, String> {
    let install_as = match (choice.kind, choice.exe_mode) {
        (1, _) => InstallAs::Msi,
        (2, _) => InstallAs::Msix,
        (3, _) => InstallAs::Zip,
        (_, 1) => InstallAs::Portable,
        _ => InstallAs::Installer,
    };
    plan_install(
        preview,
        &InstallChoice {
            asset_index: choice.asset_index,
            install_as,
            name: choice.name.clone(),
            folder: choice.folder.clone(),
            start_menu: choice.start_menu,
            desktop: choice.desktop,
            register: choice.register,
            auto_update: choice.auto_update,
            include_prereleases: choice.include_prereleases,
            verify_checksums: choice.verify_checksums,
        },
    )
}

/// What the dialog shows now.
fn current_choice(is: &InstallState, engine: &Engine) -> Choice {
    let defaults = engine.settings().github_defaults;
    Choice {
        asset_index: is.get_asset_index().max(0) as usize,
        kind: is.get_kind(),
        exe_mode: is.get_exe_mode(),
        name: is.get_name().to_string(),
        folder: is.get_folder().to_string(),
        start_menu: is.get_start_menu(),
        desktop: is.get_desktop(),
        register: is.get_register(),
        auto_update: is.get_auto_update(),
        include_prereleases: defaults.include_prereleases,
        verify_checksums: defaults.verify_checksums,
    }
}

/// The list entry for an install request. A portable app left in the
/// default folder gets no folder, so each PC uses its own default.
pub fn list_entry(req: &GithubInstall, default_folder: &str) -> Option<am_core::lists::ListApp> {
    let mut item =
        am_sources::engine::github_list_app(&req.name, &req.binding, &am_sources::engine::folder_vars(), true)?;
    let folder = req.binding.method.target_dir().unwrap_or("");
    if !folder.is_empty() && folder.eq_ignore_ascii_case(default_folder.trim()) {
        item.folder.clear();
    }
    Some(item)
}

/// Opens the dialog, empty or with a repo to look up.
pub fn open(ui: &MainWindow, repo: &str) {
    let is = ui.global::<InstallState>();
    PREVIEW.with(|p| *p.borrow_mut() = None);
    is.set_repo(repo.into());
    is.set_release(SharedString::new());
    is.set_assets(ModelRc::default());
    is.set_name(SharedString::new());
    is.set_folder(SharedString::new());
    is.set_error(SharedString::new());
    is.set_busy(false);
    // Shortcuts start as Settings → Sources → GitHub says.
    let ss = ui.global::<SettingsState>();
    is.set_start_menu(ss.get_github_start_menu());
    is.set_desktop(ss.get_github_desktop());
    is.set_open(true);
    if !repo.is_empty() {
        is.invoke_lookup();
    }
}

/// Fills in the form for the chosen download.
fn select_asset(is: &InstallState, index: usize) {
    let Some(kind) = PREVIEW.with(|p| p.borrow().as_ref().and_then(|p| p.candidates.get(index)).map(|c| c.kind)) else {
        return;
    };
    let (kind, exe_mode) = kind_index(kind);
    is.set_kind(kind);
    is.set_exe_mode(exe_mode);
    let folder = is.get_folder();
    if is.get_portable() {
        if folder.is_empty() {
            is.set_folder(is.get_portable_folder());
        }
    } else if folder == is.get_portable_folder() {
        is.set_folder(SharedString::new());
    }
}

pub fn wire(ui: &MainWindow, engine: &Arc<Engine>, rt: &tokio::runtime::Handle) {
    let is = ui.global::<InstallState>();

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    is.on_lookup(move || {
        let Some(ui) = weak.upgrade() else { return };
        let is = ui.global::<InstallState>();
        let repo = is.get_repo().trim().to_string();
        if repo.is_empty() || is.get_busy() {
            return;
        }
        PREVIEW.with(|p| *p.borrow_mut() = None);
        is.set_busy(true);
        is.set_error(SharedString::new());
        is.set_release(SharedString::new());
        is.set_assets(ModelRc::default());
        let (eng, weak) = (eng.clone(), weak.clone());
        h.spawn(async move {
            let result = eng.preview_install(&repo).await;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let is = ui.global::<InstallState>();
                is.set_busy(false);
                if is.get_repo().trim() != repo {
                    return; // The user typed another repo meanwhile.
                }
                let preview = match result {
                    Ok(p) => p,
                    Err(e) => return is.set_error(format!("{e:#}").into()),
                };
                let date = preview.release.published_at.as_deref().and_then(|d| d.get(..10)).unwrap_or("");
                is.set_release(format!("{} · {date} · github.com/{}", preview.release.tag_name, preview.repo).into());
                if preview.candidates.is_empty() {
                    let files: Vec<&str> = preview.release.assets.iter().map(|a| a.name.as_str()).collect();
                    is.set_error(if files.is_empty() {
                        "This release has no downloads.".into()
                    } else {
                        format!("No download in this release fits Windows on this PC: {}", files.join(", ")).into()
                    });
                }
                let labels: Vec<SharedString> = preview.candidates.iter().map(|c| asset_label(c).into()).collect();
                if is.get_name().is_empty() {
                    is.set_name(preview.name.as_str().into());
                }
                let defaults = eng.settings().github_defaults;
                is.set_portable_folder(default_portable_folder(&defaults, &is.get_name()).into());
                is.set_folder(SharedString::new());
                is.set_asset_index(0);
                is.set_assets(ModelRc::new(VecModel::from(labels)));
                PREVIEW.with(|p| *p.borrow_mut() = Some(preview));
                select_asset(&is, 0);
            });
        });
    });

    let weak = ui.as_weak();
    is.on_asset_selected(move |index| {
        if let Some(ui) = weak.upgrade() {
            select_asset(&ui.global::<InstallState>(), index.max(0) as usize);
        }
    });

    let weak = ui.as_weak();
    is.on_browse(move || {
        let Some(ui) = weak.upgrade() else { return };
        let is = ui.global::<InstallState>();
        let Some(mut dir) = rfd::FileDialog::new().set_title("Install folder").pick_folder() else { return };
        // A portable app gets a folder of its own inside a folder that has
        // other things in it already (D:\Tools → D:\Tools\App).
        let busy = std::fs::read_dir(&dir).map(|mut d| d.next().is_some()).unwrap_or(false);
        if is.get_portable() && busy {
            dir = dir.join(asset_pick::safe_file_name(&is.get_name()));
        }
        is.set_folder(dir.display().to_string().into());
    });

    let (eng, h, weak) = (engine.clone(), rt.clone(), ui.as_weak());
    is.on_install(move || {
        let Some(ui) = weak.upgrade() else { return };
        let is = ui.global::<InstallState>();
        let choice = current_choice(&is, &eng);
        let Some(result) = PREVIEW.with(|p| p.borrow().as_ref().map(|p| request(p, &choice))) else { return };
        match result {
            Ok(req) => {
                is.set_open(false);
                let eng = eng.clone();
                h.spawn(async move { eng.install_github_app(req).await });
            }
            Err(e) => is.set_error(e.into()),
        }
    });

    // The same choices, kept in a list instead of installed now.
    let (eng, weak) = (engine.clone(), ui.as_weak());
    is.on_add_to_list(move || {
        let Some(ui) = weak.upgrade() else { return };
        let is = ui.global::<InstallState>();
        let choice = current_choice(&is, &eng);
        let Some(result) = PREVIEW.with(|p| p.borrow().as_ref().map(|p| request(p, &choice))) else { return };
        match result.and_then(|req| {
            list_entry(&req, &is.get_portable_folder()).ok_or_else(|| "This repo name cannot go in a list.".to_string())
        }) {
            Ok(item) => {
                is.set_error(SharedString::new());
                crate::lists_ui::open_pick(&ui, item);
            }
            Err(e) => is.set_error(e.into()),
        }
    });

    let weak = ui.as_weak();
    is.on_track_instead(move || {
        let Some(ui) = weak.upgrade() else { return };
        let is = ui.global::<InstallState>();
        is.set_open(false);
        open_track_dialog(&ui, is.get_repo().trim());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::{InstallMethod, UpdatePolicy};
    use am_sources::github::{Asset, Release};

    /// An absolute folder on the platform the tests run on.
    fn folder(name: &str) -> String {
        std::env::temp_dir().join(name).display().to_string()
    }

    fn preview(asset: &str, kind: AssetKind) -> InstallPreview {
        let a = Asset { name: asset.into(), browser_download_url: String::new(), size: 3 << 20 };
        let release = Release {
            tag_name: "v1.4.2".into(),
            name: None,
            prerelease: false,
            draft: false,
            html_url: String::new(),
            published_at: None,
            assets: vec![a.clone()],
        };
        InstallPreview {
            repo: "owner/tool".into(),
            name: "tool".into(),
            release,
            candidates: vec![Candidate { asset: a, kind, score: 0 }],
        }
    }

    #[test]
    fn portable_zip_request() {
        let p = preview("tool-v1.4.2-win-x64.zip", AssetKind::Zip);
        assert_eq!(asset_label(&p.candidates[0]), "tool-v1.4.2-win-x64.zip — ZIP archive · 3.0 MB");
        let mut choice = Choice { kind: 3, start_menu: true, register: true, ..Default::default() };
        assert!(request(&p, &choice).is_err(), "a portable app needs a folder");
        choice.folder = "relative".into();
        assert!(request(&p, &choice).is_err(), "the folder must be absolute");
        choice.folder = folder("Tool");
        let req = request(&p, &choice).unwrap();
        assert_eq!(req.name, "tool");
        assert_eq!(req.binding.asset_pattern, "tool-*-win-x64.zip");
        assert_eq!(req.binding.method, InstallMethod::Zip { target_dir: folder("Tool"), keep: vec![] });
        assert!(req.binding.portable.start_menu && req.binding.portable.register && !req.binding.portable.desktop);
        assert_eq!(req.binding.install_dir, "");
        assert_eq!(req.policy, UpdatePolicy::Inherit);
    }

    #[test]
    fn installer_and_portable_exe_requests() {
        let p = preview("tool-setup-1.4.2.exe", AssetKind::Installer);
        let choice =
            Choice { kind: 0, folder: folder("App"), start_menu: true, auto_update: true, ..Default::default() };
        let req = request(&p, &choice).unwrap();
        assert_eq!(req.binding.method, InstallMethod::Exe { args: String::new() });
        assert_eq!(req.binding.install_dir, folder("App"));
        assert!(!req.binding.portable.start_menu, "installers make their own shortcuts");
        assert_eq!(req.policy, UpdatePolicy::Auto);

        let portable = request(&p, &Choice { exe_mode: 1, ..choice }).unwrap();
        assert_eq!(portable.binding.method, InstallMethod::Portable { target_dir: folder("App"), exe: String::new() });
        assert!(portable.binding.portable.start_menu);
        assert_eq!(kind_index(AssetKind::PortableExe), (0, 1));
    }

    #[test]
    fn list_entries_keep_the_choices() {
        let p = preview("tool-v1.4.2-win-x64.zip", AssetKind::Zip);
        let choice = Choice { kind: 3, folder: folder("Tool"), desktop: true, ..Default::default() };
        let req = request(&p, &choice).unwrap();

        // Its own folder is kept; shortcuts and the download pattern too.
        let item = list_entry(&req, &folder("Default")).unwrap();
        assert_eq!((item.repo.as_str(), item.name.as_str()), ("owner/tool", "tool"));
        assert_eq!((item.asset_pattern.as_str(), item.install_as.as_str()), ("tool-*-win-x64.zip", "zip"));
        assert!(!item.folder.is_empty());
        assert!(!item.start_menu && item.desktop);

        // The default folder is left out: each PC uses its own default.
        assert_eq!(list_entry(&req, &folder("Tool")).unwrap().folder, "");

        // An installer keeps a chosen folder; without one, it has none.
        let setup = preview("tool-setup-1.4.2.exe", AssetKind::Installer);
        let req = request(&setup, &Choice { kind: 0, ..Default::default() }).unwrap();
        let item = list_entry(&req, &folder("Tool")).unwrap();
        assert_eq!((item.install_as.as_str(), item.folder.as_str()), ("installer", ""));
    }
}
