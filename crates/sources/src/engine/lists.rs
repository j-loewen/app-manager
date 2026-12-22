//! Lists of apps: keeping them, sharing them, installing them.

use super::github_install::{self, list_choice, plan_install};
use super::*;
use am_core::lists::{AppList, ListApp, ListFile, MAX_FILE_BYTES, folder_template};

/// The list entry for an installed app: its WinGet id, or its GitHub repo
/// with how App Manager installed it. `None` for apps of other sources.
pub fn list_app_for(app: &ResolvedApp, vars: &[(&str, String)]) -> Option<ListApp> {
    match &app.target {
        UpdateTarget::GitHub(b) => github_list_app(&app.name, b, vars, b.portable.managed),
        UpdateTarget::WinGet { id, .. } => Some(ListApp::winget(id, &app.name)),
        _ if app.package.source == SourceKind::WinGet && !app.package.source_id.is_empty() => {
            Some(ListApp::winget(&app.package.source_id, &app.name))
        }
        _ => None,
    }
}

/// A list entry for a GitHub app with these settings: its download
/// pattern, install type and folder (as a template). `shortcuts`: the
/// binding's Start menu and Desktop choices are real (App Manager set the
/// app up, or the install dialog chose them).
pub fn github_list_app(name: &str, b: &GithubBinding, vars: &[(&str, String)], shortcuts: bool) -> Option<ListApp> {
    let (owner, repo) = b.owner_repo()?;
    let mut item = ListApp::github(&format!("{owner}/{repo}"), name);
    item.asset_pattern = b.asset_pattern.clone();
    item.install_as = github_install::InstallAs::of_method(&b.method).name().to_string();
    let folder = b.method.target_dir().map(str::to_string).unwrap_or_else(|| b.install_dir.clone());
    item.folder = folder_template(folder.trim(), vars);
    if shortcuts {
        item.start_menu = b.portable.start_menu;
        item.desktop = b.portable.desktop;
    }
    Some(item)
}

/// The user folders a list names by variable, longest first so the most
/// specific one wins.
pub fn folder_vars() -> Vec<(&'static str, String)> {
    let mut vars: Vec<(&'static str, String)> = ["LOCALAPPDATA", "APPDATA", "USERPROFILE", "PROGRAMFILES"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok().map(|v| (name, v)))
        .collect();
    vars.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
    vars
}

impl Engine {
    pub fn lists(&self) -> Vec<AppList> {
        self.db().lists().unwrap_or_else(|e| {
            tracing::warn!("could not read the lists: {e:#}");
            Vec::new()
        })
    }

    pub(super) fn emit_lists(&self) {
        self.emit(Event::Lists(self.lists()));
    }

    pub fn create_list(&self, name: &str, description: &str) -> anyhow::Result<i64> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "Give the list a name.");
        let id = self.db().create_list(name, description.trim(), &now())?;
        self.emit_lists();
        Ok(id)
    }

    pub fn rename_list(&self, id: i64, name: &str, description: &str) -> anyhow::Result<()> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "Give the list a name.");
        self.db().rename_list(id, name, description.trim())?;
        self.emit_lists();
        Ok(())
    }

    pub fn delete_list(&self, id: i64) -> anyhow::Result<()> {
        self.db().delete_list(id)?;
        self.emit_lists();
        Ok(())
    }

    pub fn add_to_list(&self, id: i64, app: &ListApp) -> anyhow::Result<()> {
        anyhow::ensure!(self.db().add_to_list(id, app)?, "the list no longer exists");
        self.emit_lists();
        Ok(())
    }

    pub fn remove_from_list(&self, id: i64, key: &str) -> anyhow::Result<()> {
        self.db().remove_from_list(id, key)?;
        self.emit_lists();
        Ok(())
    }

    /// Adds a shared list as a new list. Nothing is installed.
    pub fn import_list(&self, file: &ListFile) -> anyhow::Result<i64> {
        let lists = self.lists();
        let taken: Vec<&str> = lists.iter().map(|l| l.name.as_str()).collect();
        let name = am_core::lists::unique_name(&file.name, &taken);
        let id = {
            let db = self.db();
            let id = db.create_list(&name, &file.description, &now())?;
            for app in &file.apps {
                db.add_to_list(id, app)?;
            }
            id
        };
        self.emit_lists();
        Ok(id)
    }

    /// Writes a list as a shareable `.applist.json` file.
    pub fn export_list(&self, id: i64, path: &Path) -> anyhow::Result<()> {
        let list = self.lists().into_iter().find(|l| l.id == id).context("the list no longer exists")?;
        std::fs::write(path, ListFile::from_list(&list).to_json())
            .with_context(|| format!("could not write {}", path.display()))
    }

    /// Reads a shared list from a file, checked like a download.
    pub fn read_list_file(&self, path: &Path) -> anyhow::Result<(ListFile, Vec<String>)> {
        let size = std::fs::metadata(path)?.len();
        anyhow::ensure!(size as usize <= MAX_FILE_BYTES, "the file is larger than 1 MB");
        ListFile::parse(&std::fs::read_to_string(path).context("the file is not text")?)
    }

    /// Downloads a shared list (http or https, at most 1 MB).
    pub async fn fetch_list(&self, url: &str) -> anyhow::Result<(ListFile, Vec<String>)> {
        let url = reqwest::Url::parse(url.trim()).context("that is not a web address")?;
        anyhow::ensure!(matches!(url.scheme(), "http" | "https"), "only http and https links can be imported");
        let mut resp = self
            .github
            .http()
            .get(url.clone())
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .with_context(|| format!("could not download {url}"))?;
        anyhow::ensure!(resp.status().is_success(), "the server answered {}", resp.status());
        anyhow::ensure!(
            resp.content_length().is_none_or(|n| n as usize <= MAX_FILE_BYTES),
            "the list is larger than 1 MB"
        );
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            body.extend_from_slice(&chunk);
            anyhow::ensure!(body.len() <= MAX_FILE_BYTES, "the list is larger than 1 MB");
        }
        ListFile::parse(&String::from_utf8(body).context("the download is not text")?)
    }

    /// Queues the installs of these apps: WinGet packages directly, GitHub
    /// apps after their latest release was looked up. An app that cannot be
    /// installed shows up as a failed operation.
    pub async fn install_list(self: &Arc<Self>, apps: Vec<ListApp>) {
        let mut tasks = Vec::new();
        for app in apps {
            let engine = self.clone();
            tasks.push(tokio::spawn(async move {
                match app.source {
                    am_core::lists::ListSource::Winget => {
                        engine
                            .install_package(SourceKind::WinGet, app.id.clone(), app.name.clone(), Default::default())
                            .await
                    }
                    am_core::lists::ListSource::Github => engine.install_list_github(app).await,
                }
            }));
            // WinGet installs queue in list order.
            tokio::task::yield_now().await;
        }
        for task in tasks {
            let _ = task.await;
        }
    }

    async fn install_list_github(self: &Arc<Self>, app: ListApp) {
        let planned = match self.preview_install(&app.repo).await {
            Ok(preview) => list_choice(&preview, &app, &self.settings().github_defaults)
                .and_then(|choice| plan_install(&preview, &choice))
                .map_err(|e| anyhow::anyhow!(e)),
            Err(e) => Err(e),
        };
        match planned {
            Ok(request) => self.install_github_app(request).await,
            Err(e) => {
                let key = format!("install:github:{}", app.repo.to_lowercase());
                if self.ops.active(&key).is_some() {
                    return;
                }
                let op = self.ops.queue(&key, &app.name, OpKind::Install, Retry::InstallListApp(app.clone()));
                self.ops.start(op);
                self.ops.finish(op, Err(&e));
                self.emit_ops(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::identity::resolve;
    use am_core::{GithubBinding, InstallMethod, Override, Package, PortableSetup, SourceBinding};

    #[test]
    fn list_entries_for_installed_apps() {
        let vars = [("LOCALAPPDATA", r"C:\Users\Ann\AppData\Local".to_string())];
        let binding = GithubBinding {
            repo: "https://github.com/sxyazi/yazi".into(),
            asset_pattern: "yazi-*-windows.zip".into(),
            method: InstallMethod::Zip { target_dir: r"C:\Users\Ann\AppData\Local\Programs\Yazi".into(), keep: vec![] },
            portable: PortableSetup { managed: true, start_menu: false, desktop: true, ..Default::default() },
            ..Default::default()
        };
        let ov = Override { binding: SourceBinding::GitHub(binding), ..Default::default() };
        let pkg = Package { fingerprint: "github:sxyazi/yazi".into(), name: "Yazi".into(), ..Default::default() };
        let item = list_app_for(&resolve(&pkg, &ov, None, None, false), &vars).unwrap();
        assert_eq!(item.key(), "github:sxyazi/yazi");
        assert_eq!(item.install_as, "zip");
        assert_eq!(item.folder, r"%LOCALAPPDATA%\Programs\Yazi");
        assert!(!item.start_menu && item.desktop);

        let git = Package {
            fingerprint: "arp:machine64:git".into(),
            name: "Git".into(),
            source: SourceKind::WinGet,
            source_id: "Git.Git".into(),
            ..Default::default()
        };
        let item = list_app_for(&resolve(&git, &Override::default(), None, None, false), &vars).unwrap();
        assert_eq!(item.key(), "winget:Git.Git");

        let local = Package { fingerprint: "arp:user:x".into(), name: "X".into(), ..Default::default() };
        assert!(list_app_for(&resolve(&local, &Override::default(), None, None, false), &vars).is_none());
    }
}
