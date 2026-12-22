//! Installing apps from GitHub releases (the install dialog), and removing
//! the portable apps App Manager installed.

use super::*;
use crate::arp_register::{self, Registration};
use crate::asset_pick::{self, Candidate};
use crate::github::Release;
use crate::icons;
use crate::ops::GithubInstall;
use crate::shortcut::{self, Place};
use am_core::{GithubBinding, InstallMethod, SourceBinding};
use std::collections::HashSet;

/// What the install dialog shows for a repo before anything is installed.
#[derive(Clone, Debug)]
pub struct InstallPreview {
    /// `owner/repo` as GitHub spells it in the request.
    pub repo: String,
    pub name: String,
    pub release: Release,
    /// The release's assets that can be installed on this PC, best first.
    pub candidates: Vec<Candidate>,
}

/// How a download is installed, as the install dialog and lists name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallAs {
    Installer,
    Msi,
    Msix,
    /// Unpack a ZIP into a folder.
    Zip,
    /// Copy a single `.exe` into a folder.
    Portable,
}

impl InstallAs {
    pub fn of(kind: asset_pick::AssetKind) -> InstallAs {
        match kind {
            asset_pick::AssetKind::Installer => InstallAs::Installer,
            asset_pick::AssetKind::Msi => InstallAs::Msi,
            asset_pick::AssetKind::Msix => InstallAs::Msix,
            asset_pick::AssetKind::Zip => InstallAs::Zip,
            asset_pick::AssetKind::PortableExe => InstallAs::Portable,
        }
    }

    pub fn of_method(method: &InstallMethod) -> InstallAs {
        match method {
            InstallMethod::Exe { .. } => InstallAs::Installer,
            InstallMethod::Msi { .. } => InstallAs::Msi,
            InstallMethod::Msix => InstallAs::Msix,
            InstallMethod::Zip { .. } => InstallAs::Zip,
            InstallMethod::Portable { .. } => InstallAs::Portable,
        }
    }

    pub fn parse(name: &str) -> Option<InstallAs> {
        Some(match name {
            "installer" => InstallAs::Installer,
            "msi" => InstallAs::Msi,
            "msix" => InstallAs::Msix,
            "zip" => InstallAs::Zip,
            "portable" => InstallAs::Portable,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            InstallAs::Installer => "installer",
            InstallAs::Msi => "msi",
            InstallAs::Msix => "msix",
            InstallAs::Zip => "zip",
            InstallAs::Portable => "portable",
        }
    }

    pub fn is_portable(self) -> bool {
        matches!(self, InstallAs::Zip | InstallAs::Portable)
    }
}

/// `<folder for portable apps>\<Name>`: by default `%LOCALAPPDATA%\Programs`,
/// where per-user programs go.
pub fn default_portable_folder(defaults: &am_core::settings::GithubDefaults, name: &str) -> String {
    let base = match defaults.folder.trim() {
        "" => {
            let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| r"C:\Tools".into());
            format!(r"{local}\Programs")
        }
        folder => expand_env(folder).trim_end_matches(['\\', '/']).to_string(),
    };
    format!(r"{base}\{}", asset_pick::safe_file_name(name))
}

/// What to install from a looked-up release, and how.
#[derive(Clone, Debug, PartialEq)]
pub struct InstallChoice {
    pub asset_index: usize,
    pub install_as: InstallAs,
    pub name: String,
    /// Portable apps: required. Installers: optional (their default).
    pub folder: String,
    pub start_menu: bool,
    pub desktop: bool,
    pub register: bool,
    pub auto_update: bool,
    /// From the GitHub defaults in Settings.
    pub include_prereleases: bool,
    pub verify_checksums: bool,
}

/// Turns a choice into an install request, or says what is missing.
pub fn plan_install(preview: &InstallPreview, choice: &InstallChoice) -> Result<GithubInstall, String> {
    let candidate = preview.candidates.get(choice.asset_index).ok_or("Choose a download.")?;
    let folder = choice.folder.trim().to_string();
    let portable = choice.install_as.is_portable();
    if portable {
        if folder.is_empty() {
            return Err("Choose the folder to install the app into.".into());
        }
        if !Path::new(&folder).is_absolute() {
            return Err("The folder must be a full path, like C:\\Tools\\App.".into());
        }
    }
    let method = match choice.install_as {
        InstallAs::Installer => InstallMethod::Exe { args: String::new() },
        InstallAs::Msi => InstallMethod::Msi { args: String::new() },
        InstallAs::Msix => InstallMethod::Msix,
        InstallAs::Zip => InstallMethod::Zip { target_dir: folder.clone(), keep: Vec::new() },
        InstallAs::Portable => InstallMethod::Portable { target_dir: folder.clone(), exe: String::new() },
    };
    let name = if choice.name.trim().is_empty() { preview.name.clone() } else { choice.name.trim().to_string() };
    let binding = GithubBinding {
        repo: preview.repo.clone(),
        asset_pattern: asset_pick::pattern_for(&candidate.asset.name, &preview.release.version()),
        install_dir: if portable || choice.install_as == InstallAs::Msix { String::new() } else { folder },
        method,
        include_prereleases: choice.include_prereleases,
        verify_checksums: choice.verify_checksums,
        portable: am_core::PortableSetup {
            start_menu: portable && choice.start_menu,
            desktop: portable && choice.desktop,
            register: portable && choice.register,
            ..Default::default()
        },
    };
    let policy = if choice.auto_update { am_core::UpdatePolicy::Auto } else { am_core::UpdatePolicy::Inherit };
    Ok(GithubInstall { name, binding, policy })
}

/// How an app of a list is installed: the download its pattern names (else
/// the best one), the method it names (else the download's own), and its
/// folder with variables expanded (else the default for portable apps).
pub fn list_choice(
    preview: &InstallPreview,
    app: &am_core::lists::ListApp,
    defaults: &am_core::settings::GithubDefaults,
) -> Result<InstallChoice, String> {
    if preview.candidates.is_empty() {
        return Err(format!("the latest release of {} has no download for this PC", preview.repo));
    }
    let by_pattern = (!app.asset_pattern.is_empty())
        .then(|| github::pattern_matcher(&app.asset_pattern).ok())
        .flatten()
        .and_then(|matches| preview.candidates.iter().position(|c| matches(&c.asset.name)));
    let asset_index = by_pattern.unwrap_or(0);
    let kind = preview.candidates[asset_index].kind;
    let install_as = InstallAs::parse(&app.install_as)
        // A method that does not fit the download (msi for a zip) is ignored.
        .filter(|a| match a {
            InstallAs::Installer | InstallAs::Portable => {
                kind == asset_pick::AssetKind::Installer || kind == asset_pick::AssetKind::PortableExe
            }
            other => *other == InstallAs::of(kind),
        })
        .unwrap_or_else(|| InstallAs::of(kind));
    let name = if app.name.trim().is_empty() { preview.name.clone() } else { app.name.trim().to_string() };
    let folder = if !app.folder.is_empty() {
        expand_env(&app.folder)
    } else if install_as.is_portable() {
        default_portable_folder(defaults, &name)
    } else {
        String::new()
    };
    Ok(InstallChoice {
        asset_index,
        install_as,
        name,
        folder,
        start_menu: app.start_menu,
        desktop: app.desktop,
        register: true,
        auto_update: false,
        include_prereleases: defaults.include_prereleases,
        verify_checksums: defaults.verify_checksums,
    })
}

/// [`Engine::is_self`] for a given exe path.
pub fn is_self_at(app: &ResolvedApp, exe: &Path) -> bool {
    let UpdateTarget::GitHub(binding) = &app.target else { return false };
    let own = format!("{}/{}", crate::self_update::OWNER, crate::self_update::REPO);
    if !binding.repo.trim().eq_ignore_ascii_case(&own) {
        return false;
    }
    let folders: Vec<std::path::PathBuf> = [binding.method.target_dir(), Some(binding.install_dir.trim())]
        .into_iter()
        .flatten()
        .filter(|d| !d.is_empty())
        .map(|d| std::path::PathBuf::from(expand_env(d)))
        .chain(app.package.install_location.clone())
        .collect();
    let lower = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\").trim_end_matches('\\').to_string();
    let exe = lower(exe);
    folders.is_empty() || folders.iter().any(|d| exe.starts_with(&format!("{}\\", lower(d))))
}

/// Of the registry entries that appeared during an install, the one that
/// belongs to the app: the best name match, or the only new entry.
pub fn best_new_entry(new: &[Package], name: &str, repo: &str) -> Option<String> {
    let squash = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let wanted: Vec<String> = [squash(name), squash(repo)].into_iter().filter(|w| !w.is_empty()).collect();
    let score = |p: &Package| {
        let n = squash(&p.name);
        if wanted.contains(&n) {
            3
        } else if wanted.iter().any(|w| n.starts_with(w.as_str())) {
            2
        } else if wanted.iter().any(|w| n.contains(w.as_str()) || (!n.is_empty() && w.contains(n.as_str()))) {
            1
        } else {
            0
        }
    };
    match new.iter().max_by_key(|p| score(p)) {
        Some(best) if score(best) > 0 => Some(best.fingerprint.clone()),
        _ if new.len() == 1 => Some(new[0].fingerprint.clone()),
        _ => None,
    }
}

impl Engine {
    /// Looks up a repo's latest release and the assets that fit this PC.
    pub async fn preview_install(&self, repo: &str) -> anyhow::Result<InstallPreview> {
        anyhow::ensure!(self.settings().github_enabled, "GitHub is turned off in Settings → Sources.");
        let binding = GithubBinding { repo: repo.trim().to_string(), ..Default::default() };
        let (owner, name) = binding.owner_repo().context("enter the repo as owner/repo or its GitHub link")?;
        let (owner, name) = (owner.to_string(), name.to_string());
        let release = self.github.latest(&binding).await?.context("this repo has no stable release")?;
        let candidates = asset_pick::candidates(&release);
        Ok(InstallPreview { repo: format!("{owner}/{name}"), name, release, candidates })
    }

    /// Installs an app from its latest GitHub release and starts tracking
    /// it, as one operation in the queue.
    pub async fn install_github_app(self: &Arc<Self>, request: GithubInstall) {
        let Some((owner, repo)) = request.binding.owner_repo().map(|(o, r)| (o.to_string(), r.to_string())) else {
            self.notice(true, "Enter the repo as owner/repo.");
            return;
        };
        let key = format!("install:github:{}/{}", owner.to_lowercase(), repo.to_lowercase());
        if self.ops.active(&key).is_some() {
            return;
        }
        let op = self.ops.queue(&key, &request.name, OpKind::Install, Retry::InstallGithub(request.clone()));
        self.emit_ops(true);
        let _guard = self.op.lock().await;
        if !self.ops.start(op) {
            self.emit_ops(true);
            return;
        }
        let progress = self.progress_fn(Some(key.clone()));
        self.ops.set_cancellable(op, true);
        self.emit_ops(true);
        let fetched =
            ops::cancellable(self.ops.cancel_signal(op), self.fetch_github(&request.binding, progress.clone())).await;
        self.ops.set_cancellable(op, false);
        self.emit_ops(true);
        let result = match fetched {
            Ok(fetched) => self.set_up(&request, &owner, &repo, fetched, &progress).await,
            Err(e) => Err(e),
        };
        self.ops.finish(op, result.as_ref().map(|_| String::new()));
        self.emit_ops(true);

        let entry = HistoryEntry {
            id: 0,
            time: now(),
            fingerprint: result.as_ref().map(|(fp, _)| fp.clone()).unwrap_or_else(|_| key.clone()),
            app: request.name.clone(),
            action: "install".into(),
            from_version: String::new(),
            to_version: result.as_ref().map(|(_, v)| v.clone()).unwrap_or_default(),
            success: result.is_ok(),
            message: result.as_ref().err().map(|e| format!("{e:#}")).unwrap_or_default(),
        };
        if let Err(e) = self.db().add_history(&entry) {
            tracing::warn!("could not write history: {e:#}");
        }
        self.emit(Event::Done { fingerprint: Some(key) });
        self.emit_history();
        match &result {
            Ok((_, version)) => self.notice(false, format!("{} {version} was installed.", request.name)),
            Err(e) if ops::is_cancelled(e) => {}
            Err(e) => self.failure(format!("Installing {} failed: {}", request.name, brief(&format!("{e:#}"))), op),
        }
        self.refresh_locked().await;
    }

    /// Installs the downloaded release and saves how the app is updated.
    /// Returns the app's fingerprint and the installed version.
    async fn set_up(
        &self,
        request: &GithubInstall,
        owner: &str,
        repo: &str,
        fetched: Fetched,
        progress: &ProgressFn,
    ) -> anyhow::Result<(String, String)> {
        let mut binding = request.binding.clone();
        // An .exe the name did not reveal as a setup program can still be one:
        // run it as an installer, into the chosen folder where it allows that.
        if let InstallMethod::Portable { target_dir, .. } = &binding.method {
            let path = fetched.file.clone();
            let kind = tokio::task::spawn_blocking(move || install::installer_kind(&path)).await??;
            if kind != install::InstallerKind::Unknown {
                progress(Progress {
                    message: format!("The download is a {} installer — running it instead of copying it", kind.label()),
                    fraction: None,
                });
                binding.install_dir = target_dir.clone();
                binding.method = InstallMethod::Exe { args: String::new() };
                binding.portable = Default::default();
            }
        }
        let result = if binding.method.is_portable() {
            self.install_portable(request, &mut binding, owner, repo, &fetched, progress).await
        } else {
            self.run_installer(request, &binding, repo, &fetched, progress).await
        };
        let _ = tokio::fs::remove_file(&fetched.file).await;
        let fp = result?;

        let mut ov = self.state().overrides.get(&fp).cloned().unwrap_or_default();
        ov.binding = SourceBinding::GitHub(binding);
        ov.policy = request.policy;
        // Registry entries report the version (App Manager writes it for the
        // ones it registers); entries of its own only know what it installed.
        ov.version_detection =
            if fp.starts_with("github:") { VersionDetection::LastInstalled } else { VersionDetection::Auto };
        ov.last_installed_version = Some(fetched.version.clone());
        self.db().set_override(&fp, &ov)?;
        self.state().overrides.insert(fp.clone(), ov);
        Ok((fp, fetched.version))
    }

    /// Runs an installer and adopts the registry entry it creates.
    async fn run_installer(
        &self,
        request: &GithubInstall,
        binding: &GithubBinding,
        repo: &str,
        fetched: &Fetched,
        progress: &ProgressFn,
    ) -> anyhow::Result<String> {
        let before: HashSet<String> = scan_registry().await.into_iter().map(|p| p.fingerprint).collect();
        install::install_into(&fetched.file, &binding.method, &binding.install_dir, progress).await?;
        let new: Vec<Package> =
            scan_registry().await.into_iter().filter(|p| !before.contains(&p.fingerprint)).collect();
        if let Some(fp) = best_new_entry(&new, &request.name, repo) {
            return Ok(fp);
        }
        // MSIX packages and installers that write no Uninstall entry.
        let fp = custom_fingerprint(binding).context("enter the repo as owner/repo")?;
        self.db().add_custom_entry(&CustomEntry { fingerprint: fp.clone(), name: request.name.clone() })?;
        Ok(fp)
    }

    /// Puts a portable app (ZIP or single exe) into its folder, with
    /// shortcuts and the "Installed apps" entry the request asks for.
    async fn install_portable(
        &self,
        request: &GithubInstall,
        binding: &mut GithubBinding,
        owner: &str,
        repo: &str,
        fetched: &Fetched,
        progress: &ProgressFn,
    ) -> anyhow::Result<String> {
        let target = PathBuf::from(binding.method.target_dir().context("choose the folder to install into")?);
        anyhow::ensure!(target.is_absolute(), "the install folder must be a full path, like C:\\Tools\\App");
        anyhow::ensure!(
            !running::is_broad(&target),
            "{} is a shared folder — choose a folder of the app's own",
            target.display()
        );
        if let Ok(mut entries) = std::fs::read_dir(&target) {
            anyhow::ensure!(
                entries.next().is_none(),
                "{} is not empty — choose a new or empty folder",
                target.display()
            );
        }
        if let InstallMethod::Portable { exe, .. } = &mut binding.method
            && exe.trim().is_empty()
        {
            *exe = format!("{}.exe", asset_pick::safe_file_name(repo));
        }
        install::install_into(&fetched.file, &binding.method, "", progress).await?;

        let exe = match &binding.method {
            InstallMethod::Portable { exe, .. } => Some(target.join(exe)),
            _ if !binding.portable.exe.is_empty() => Some(target.join(&binding.portable.exe)),
            _ => icons::guess_exe(&target, &request.name).or_else(|| icons::guess_exe(&target, repo)),
        };
        binding.portable.managed = true;
        binding.portable.exe = exe
            .as_deref()
            .and_then(|e| e.strip_prefix(&target).ok())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        binding.portable.links.clear();
        let wanted = [(binding.portable.start_menu, Place::StartMenu), (binding.portable.desktop, Place::Desktop)];
        if wanted.iter().any(|(on, _)| *on) {
            match &exe {
                Some(exe) => {
                    for (_, place) in wanted.into_iter().filter(|(on, _)| *on) {
                        let (exe, name) = (exe.clone(), request.name.clone());
                        let made = tokio::task::spawn_blocking(move || {
                            let link = shortcut::link_path(place, &name)?;
                            shortcut::create(&link, &exe, &name).map(|()| link)
                        })
                        .await?;
                        match made {
                            Ok(link) => binding.portable.links.push(link.display().to_string()),
                            Err(e) => progress(Progress { message: format!("No shortcut: {e:#}"), fraction: None }),
                        }
                    }
                }
                None => progress(Progress {
                    message: "The folder has several programs — no shortcuts were created".into(),
                    fraction: None,
                }),
            }
        }

        if binding.portable.register {
            let fp = arp_register::fingerprint(owner, repo);
            let reg = Registration {
                name: request.name.clone(),
                version: fetched.version.clone(),
                publisher: owner.to_string(),
                exe,
                location: target,
                url: format!("https://github.com/{owner}/{repo}"),
            };
            let key = fp.clone();
            tokio::task::spawn_blocking(move || arp_register::register(&key, &reg)).await??;
            Ok(fp)
        } else {
            let fp = custom_fingerprint(binding).context("enter the repo as owner/repo")?;
            self.db().add_custom_entry(&CustomEntry { fingerprint: fp.clone(), name: request.name.clone() })?;
            Ok(fp)
        }
    }

    /// Whether this entry is the running App Manager: its repo, in the
    /// folder this program runs from (or no folder is known). Such an entry
    /// is updated by the self-update, never by replacing its folder.
    pub fn is_self(app: &ResolvedApp) -> bool {
        let Ok(exe) = std::env::current_exe() else { return false };
        is_self_at(app, &exe)
    }

    /// Whether App Manager installed this app's files itself (so it removes
    /// them itself instead of running an uninstaller).
    pub fn is_managed_portable(app: &ResolvedApp) -> bool {
        matches!(&app.target, UpdateTarget::GitHub(b) if b.portable.managed)
            || arp_register::is_registered(&app.package.fingerprint)
    }

    /// Deletes a portable app App Manager installed: its folder, shortcuts,
    /// "Installed apps" entry and what App Manager knows about it.
    pub(super) async fn remove_portable(&self, app: &ResolvedApp, progress: &ProgressFn) -> anyhow::Result<()> {
        let fp = &app.package.fingerprint;
        let binding = match &app.target {
            UpdateTarget::GitHub(b) => Some(b.clone()),
            _ => None,
        };
        let dir = binding
            .as_ref()
            .and_then(|b| b.method.target_dir().map(PathBuf::from))
            .or_else(|| app.package.install_location.clone());
        let procs = running::snapshot();
        let open = running::matching(app, &procs);
        anyhow::ensure!(open.is_empty(), "{} is running — close it and try again", app.name);
        if let Some(dir) = dir.filter(|d| d.exists()) {
            anyhow::ensure!(!running::is_broad(&dir), "{} is a shared folder — it was not deleted", dir.display());
            progress(Progress { message: format!("Deleting {}…", dir.display()), fraction: None });
            let target = dir.clone();
            tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&target))
                .await?
                .with_context(|| format!("could not delete {} — close the app and try again", dir.display()))?;
        }
        for link in binding.iter().flat_map(|b| &b.portable.links) {
            if let Err(e) = shortcut::remove(Path::new(link)) {
                tracing::warn!("could not delete the shortcut {link}: {e}");
            }
        }
        let key = fp.clone();
        tokio::task::spawn_blocking(move || arp_register::unregister(&key)).await??;
        self.db().remove_custom_entry(fp)?;
        self.state().overrides.remove(fp);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(fp: &str, name: &str) -> Package {
        Package { fingerprint: fp.into(), name: name.into(), ..Default::default() }
    }

    #[test]
    fn adopts_the_entry_the_installer_wrote() {
        let new = [pkg("arp:user:{GUID-1}", "Microsoft Edge Update"), pkg("arp:user:Magpie_is1", "Magpie 1.2.0")];
        assert_eq!(best_new_entry(&new, "Magpie", "magpie").as_deref(), Some("arp:user:Magpie_is1"));
        // The display name differs, but the repo name matches.
        let new = [pkg("arp:user:x", "Other"), pkg("arp:user:obs", "OBS Studio")];
        assert_eq!(best_new_entry(&new, "OBS", "obs-studio").as_deref(), Some("arp:user:obs"));
        // A single new entry is taken even without a name match.
        assert_eq!(best_new_entry(&[pkg("arp:user:t", "Tool")], "Magpie", "magpie").as_deref(), Some("arp:user:t"));
        assert_eq!(best_new_entry(&[pkg("a", "One"), pkg("b", "Two")], "Magpie", "magpie"), None);
        assert_eq!(best_new_entry(&[], "Magpie", "magpie"), None);
    }

    fn preview(names: &[(&str, asset_pick::AssetKind)]) -> InstallPreview {
        let candidates: Vec<asset_pick::Candidate> = names
            .iter()
            .map(|(name, kind)| asset_pick::Candidate {
                asset: github::Asset { name: name.to_string(), browser_download_url: String::new(), size: 1 },
                kind: *kind,
                score: 0,
            })
            .collect();
        InstallPreview {
            repo: "o/tool".into(),
            name: "tool".into(),
            release: Release {
                tag_name: "v1.2".into(),
                name: None,
                prerelease: false,
                draft: false,
                html_url: String::new(),
                published_at: None,
                assets: candidates.iter().map(|c| c.asset.clone()).collect(),
            },
            candidates,
        }
    }

    #[test]
    fn the_running_app_manager_is_recognised() {
        use am_core::{GithubBinding, Override, Package, SourceBinding, SourceKind};
        let base = std::env::temp_dir().join("Programs");
        let exe = base.join("app-manager").join("app-manager.exe");
        let app = |repo: &str, method: InstallMethod| {
            let binding = GithubBinding { repo: repo.into(), method, ..Default::default() };
            let ov = Override { binding: SourceBinding::GitHub(binding), ..Default::default() };
            let p = Package {
                fingerprint: "custom:x".into(),
                name: "App Manager".into(),
                source: SourceKind::GitHub,
                ..Default::default()
            };
            am_core::identity::resolve(&p, &ov, None, None, false)
        };
        let zip = |dir: &std::path::Path| InstallMethod::Zip { target_dir: dir.display().to_string(), keep: vec![] };

        // Its own folder (any case), and no folder known: the running copy.
        assert!(is_self_at(&app("j-loewen/app-manager", zip(&base.join("app-manager"))), &exe));
        assert!(is_self_at(&app("J-Loewen/App-Manager", zip(&base.join("APP-MANAGER"))), &exe));
        assert!(is_self_at(&app("j-loewen/app-manager", InstallMethod::Exe { args: String::new() }), &exe));
        // Another copy, a folder that only starts alike, another repo: not.
        assert!(!is_self_at(&app("j-loewen/app-manager", zip(&base.join("other"))), &exe));
        assert!(!is_self_at(&app("j-loewen/app-manager", zip(&base.join("app-man"))), &exe));
        assert!(!is_self_at(&app("j-loewen/magpie", zip(&base.join("app-manager"))), &exe));
    }

    #[test]
    fn list_entries_choose_their_download() {
        use am_core::lists::ListApp;
        use asset_pick::AssetKind;
        let p = preview(&[("tool-1.2-win-x64.zip", AssetKind::Zip), ("tool-setup-1.2.exe", AssetKind::Installer)]);

        // No saved settings: the best download, portable into the default folder.
        let defaults = am_core::settings::GithubDefaults::default();
        let choice = list_choice(&p, &ListApp::github("o/tool", "Tool"), &defaults).unwrap();
        assert_eq!((choice.asset_index, choice.install_as), (0, InstallAs::Zip));
        assert_eq!(choice.folder, default_portable_folder(&defaults, "Tool"));
        assert!(choice.start_menu && !choice.desktop && choice.register);
        assert!(choice.verify_checksums && !choice.include_prereleases);

        // The defaults from Settings: another folder for portable apps.
        let base = std::env::temp_dir().join("Apps");
        let own = am_core::settings::GithubDefaults {
            folder: format!("{}\\", base.display()),
            include_prereleases: true,
            ..Default::default()
        };
        let choice = list_choice(&p, &ListApp::github("o/tool", "Tool"), &own).unwrap();
        assert_eq!(choice.folder, format!(r"{}\Tool", base.display()));
        assert!(choice.include_prereleases);

        // The saved pattern picks the asset; a method that does not fit it is ignored.
        let mut app = ListApp::github("o/tool", "Tool");
        app.asset_pattern = "tool-setup-*.exe".into();
        app.install_as = "msi".into();
        let choice = list_choice(&p, &app, &defaults).unwrap();
        assert_eq!((choice.asset_index, choice.install_as), (1, InstallAs::Installer));
        assert_eq!(choice.folder, "", "installers choose their own folder");

        let empty = preview(&[]);
        assert!(list_choice(&empty, &app, &defaults).is_err());
    }
}
