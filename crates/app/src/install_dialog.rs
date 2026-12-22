//! The "Install from GitHub" dialog: looks up a repo, lets the user pick a
//! download and a folder, and queues the install.

use crate::{InstallState, MainWindow, open_track_dialog};
use am_core::{GithubBinding, InstallMethod, PortableSetup, UpdatePolicy};
use am_sources::asset_pick::{self, AssetKind, Candidate};
use am_sources::engine::{Engine, InstallPreview};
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

/// `%LOCALAPPDATA%\Programs\<Name>`, where per-user programs go.
pub fn portable_folder(name: &str) -> String {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| r"C:\Tools".into());
    format!(r"{base}\Programs\{}", asset_pick::safe_file_name(name))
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
}

/// Turns the dialog's choices into an install request.
pub fn request(preview: &InstallPreview, choice: &Choice) -> Result<GithubInstall, String> {
    let candidate = preview.candidates.get(choice.asset_index).ok_or("Choose a download.")?;
    let folder = choice.folder.trim().to_string();
    let portable = choice.kind == 3 || (choice.kind == 0 && choice.exe_mode == 1);
    if portable {
        if folder.is_empty() {
            return Err("Choose the folder to install the app into.".into());
        }
        if !std::path::Path::new(&folder).is_absolute() {
            return Err("The folder must be a full path, like C:\\Tools\\App.".into());
        }
    }
    let method = match choice.kind {
        1 => InstallMethod::Msi { args: String::new() },
        2 => InstallMethod::Msix,
        3 => InstallMethod::Zip { target_dir: folder.clone(), keep: Vec::new() },
        _ if portable => InstallMethod::Portable { target_dir: folder.clone(), exe: String::new() },
        _ => InstallMethod::Exe { args: String::new() },
    };
    let name = if choice.name.trim().is_empty() { preview.name.clone() } else { choice.name.trim().to_string() };
    let binding = GithubBinding {
        repo: preview.repo.clone(),
        asset_pattern: asset_pick::pattern_for(&candidate.asset.name, &preview.release.version()),
        install_dir: if portable || choice.kind == 2 { String::new() } else { folder },
        method,
        include_prereleases: false,
        verify_checksums: true,
        portable: PortableSetup {
            start_menu: portable && choice.start_menu,
            desktop: portable && choice.desktop,
            register: portable && choice.register,
            ..Default::default()
        },
    };
    let policy = if choice.auto_update { UpdatePolicy::Auto } else { UpdatePolicy::Inherit };
    Ok(GithubInstall { name, binding, policy })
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
                is.set_portable_folder(portable_folder(&is.get_name()).into());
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
        let choice = Choice {
            asset_index: is.get_asset_index().max(0) as usize,
            kind: is.get_kind(),
            exe_mode: is.get_exe_mode(),
            name: is.get_name().to_string(),
            folder: is.get_folder().to_string(),
            start_menu: is.get_start_menu(),
            desktop: is.get_desktop(),
            register: is.get_register(),
            auto_update: is.get_auto_update(),
        };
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
}
