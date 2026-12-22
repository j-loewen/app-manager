//! Scoop. Installed apps and their versions are read straight from Scoop's
//! folders (`apps\<name>\current\manifest.json`), the latest version from
//! the local bucket manifests, which `scoop update` refreshes at most once an
//! hour. Changes run through `scoop.ps1`; apps installed with `--global`
//! need administrator rights.

use crate::process;
use am_core::source::{PackageSource, ProgressFn, report};
use am_core::{Package, SourceKind};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BUCKET_REFRESH: Duration = Duration::from_secs(60 * 60);
const BUCKET_TIMEOUT: Duration = Duration::from_secs(300);
const CHANGE_TIMEOUT: Duration = Duration::from_secs(60 * 30);

#[derive(Debug, Default)]
pub struct Scoop {
    roots: Roots,
    buckets_updated: Mutex<Option<Instant>>,
    /// Settings: run `scoop update` before checking.
    update_buckets: std::sync::atomic::AtomicBool,
}

/// Scoop's user root (`%SCOOP%`, default `~\scoop`) and global root
/// (`%SCOOP_GLOBAL%`, default `%ProgramData%\scoop`), when they exist.
#[derive(Clone, Debug, Default)]
pub struct Roots {
    pub user: Option<PathBuf>,
    pub global: Option<PathBuf>,
}

impl Roots {
    pub fn detect() -> Roots {
        let config = config_dir()
            .map(|d| d.join("scoop").join("config.json"))
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .unwrap_or_default();
        let from = |env: &str, key: &str, fallback: Option<PathBuf>| {
            std::env::var_os(env)
                .map(PathBuf::from)
                .or_else(|| config[key].as_str().map(PathBuf::from))
                .or(fallback)
                .filter(|p| p.join("apps").is_dir())
        };
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
        let program_data = std::env::var_os("ProgramData").map(PathBuf::from);
        Roots {
            user: from("SCOOP", "root_path", home.map(|h| h.join("scoop"))),
            global: from("SCOOP_GLOBAL", "global_path", program_data.map(|p| p.join("scoop"))),
        }
    }

    /// Bucket folders: the user root's; global installs use them too.
    fn buckets(&self) -> Option<PathBuf> {
        self.user.as_ref().or(self.global.as_ref()).map(|r| r.join("buckets"))
    }

    fn scoop_ps1(&self) -> Option<PathBuf> {
        [&self.user, &self.global]
            .into_iter()
            .flatten()
            .map(|r| r.join("apps/scoop/current/bin/scoop.ps1"))
            .find(|p| p.is_file())
    }
}

fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".config")))
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

/// The version in the bucket manifest of `name`, looking in `bucket` first
/// and then in every bucket.
pub fn bucket_version(buckets: &Path, bucket: Option<&str>, name: &str) -> Option<String> {
    let file = format!("{name}.json");
    let in_bucket = |dir: &Path| {
        [dir.join("bucket").join(&file), dir.join(&file)]
            .iter()
            .find_map(|f| read_json(f)?["version"].as_str().map(String::from))
    };
    if let Some(b) = bucket {
        return in_bucket(&buckets.join(b));
    }
    std::fs::read_dir(buckets).ok()?.flatten().find_map(|e| in_bucket(&e.path()))
}

/// Installed apps under one Scoop root. `buckets` is where the latest
/// versions are looked up.
pub fn scan_root(root: &Path, global: bool, buckets: Option<&Path>) -> Vec<Package> {
    let Ok(entries) = std::fs::read_dir(root.join("apps")) else { return Vec::new() };
    let mut out = Vec::new();
    for dir in entries.flatten().map(|e| e.path()) {
        let name = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let current = dir.join("current");
        // Scoop itself has no manifest; `scoop update` keeps it current.
        let Some(manifest) = read_json(&current.join("manifest.json")) else { continue };
        let Some(version) = manifest["version"].as_str().map(String::from) else { continue };
        let install = read_json(&current.join("install.json")).unwrap_or_default();
        let held = install["hold"].as_bool().unwrap_or(false);
        let available = buckets
            .filter(|_| !held)
            .and_then(|b| bucket_version(b, install["bucket"].as_str(), &name))
            .filter(|latest| am_core::version::is_newer(latest, &version));
        out.push(Package {
            fingerprint: format!("scoop:{}{}", if global { "global:" } else { "" }, name.to_lowercase()),
            name: name.clone(),
            publisher: manifest["homepage"]
                .as_str()
                .and_then(|h| h.split("://").nth(1))
                .and_then(|h| h.split('/').next())
                .map(|h| h.trim_start_matches("www.").to_string())
                .unwrap_or_default(),
            installed_version: version,
            available_version: available,
            source: SourceKind::Scoop,
            source_id: name,
            icon_path: shortcut_exe(&manifest).map(|exe| current.join(exe)),
            install_location: Some(current),
            ..Default::default()
        });
    }
    out
}

/// The program of the manifest's first shortcut (`"shortcuts": [["app.exe",
/// "App"]]`), for the app's icon.
fn shortcut_exe(manifest: &serde_json::Value) -> Option<String> {
    let exe = manifest["shortcuts"].get(0)?.get(0)?.as_str()?;
    Some(exe.replace('\\', "/"))
}

/// True when Scoop reported an error, which it does not always signal with
/// its exit code.
fn has_error(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| l.starts_with("ERROR") || l.starts_with("Couldn't find manifest"))
        .map(|l| l.trim_start_matches("ERROR").trim().to_string())
}

impl Scoop {
    pub fn new(roots: Roots) -> Scoop {
        Scoop { roots, buckets_updated: Mutex::new(None), update_buckets: std::sync::atomic::AtomicBool::new(true) }
    }

    pub fn set_update_buckets(&self, on: bool) {
        self.update_buckets.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn detect() -> Scoop {
        Scoop::new(Roots::detect())
    }

    /// Whether `name` is installed only globally.
    fn is_global(&self, name: &str) -> bool {
        let has = |root: &Option<PathBuf>| root.as_ref().is_some_and(|r| r.join("apps").join(name).is_dir());
        !has(&self.roots.user) && has(&self.roots.global)
    }

    fn installed_version(&self, name: &str) -> Option<String> {
        let root = if self.is_global(name) { &self.roots.global } else { &self.roots.user };
        read_json(&root.as_ref()?.join("apps").join(name).join("current/manifest.json"))?["version"]
            .as_str()
            .map(String::from)
    }

    /// Runs `scoop <args>`; elevated when `elevated` is set.
    async fn scoop(
        &self,
        args: &[&str],
        elevated: bool,
        timeout: Duration,
        progress: Option<&ProgressFn>,
    ) -> anyhow::Result<process::CmdOutput> {
        let script = self.roots.scoop_ps1().ok_or_else(|| anyhow::anyhow!("Scoop is not installed"))?;
        let script = script.display().to_string();
        let mut all = vec!["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", &script];
        all.extend_from_slice(args);
        let progress = progress.cloned();
        let on_line = move |line: &str| {
            if let Some(p) = &progress
                && line.len() > 3
            {
                report(p, line.to_string(), None);
            }
        };
        if elevated {
            let log = std::env::temp_dir().join(format!("app-manager-scoop-{}.log", std::process::id()));
            let all: Vec<String> = all.iter().map(|s| s.to_string()).collect();
            process::run_elevated("powershell.exe", &all, &log, timeout, on_line).await
        } else {
            process::run_streaming("powershell.exe", &all, timeout, on_line).await
        }
    }

    /// `scoop update` (Scoop and its buckets), at most once an hour.
    async fn refresh_buckets(&self) {
        if !self.update_buckets.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        {
            let last = self.buckets_updated.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|t| t.elapsed() < BUCKET_REFRESH) {
                return;
            }
        }
        match self.scoop(&["update"], false, BUCKET_TIMEOUT, None).await {
            Ok(out) if has_error(&out.stdout).is_none() => {}
            Ok(out) => tracing::warn!("scoop update: {}", out.tail(2)),
            Err(e) => tracing::warn!("scoop update: {e:#}"),
        }
        *self.buckets_updated.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    async fn change(&self, verb: &str, name: &str, progress: &ProgressFn) -> anyhow::Result<process::CmdOutput> {
        let global = self.is_global(name);
        let mut args = vec![verb, name];
        if global {
            args.push("--global");
            report(progress, "Waiting for administrator approval…", None);
        }
        let out = self.scoop(&args, global, CHANGE_TIMEOUT, Some(progress)).await?;
        if let Some(error) = has_error(&out.stdout).or_else(|| has_error(&out.stderr)) {
            anyhow::bail!("scoop {verb} {name}: {error}");
        }
        anyhow::ensure!(out.success(), "scoop {verb} {name} failed (exit code {:?}): {}", out.code, out.tail(2));
        Ok(out)
    }
}

#[async_trait]
impl PackageSource for Scoop {
    fn kind(&self) -> SourceKind {
        SourceKind::Scoop
    }

    async fn is_available(&self) -> bool {
        cfg!(windows) && self.roots.scoop_ps1().is_some()
    }

    async fn needs_admin(&self, id: &str) -> bool {
        self.is_global(id) && !process::is_elevated()
    }

    async fn list_installed(&self) -> anyhow::Result<Vec<Package>> {
        self.refresh_buckets().await;
        let roots = self.roots.clone();
        let packages = tokio::task::spawn_blocking(move || {
            let buckets = roots.buckets();
            let mut out = Vec::new();
            if let Some(user) = &roots.user {
                out.extend(scan_root(user, false, buckets.as_deref()));
            }
            if let Some(global) = &roots.global {
                out.extend(scan_root(global, true, buckets.as_deref()));
            }
            out
        })
        .await?;
        Ok(packages)
    }

    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>> {
        let buckets = self.roots.buckets();
        let id = id.to_string();
        Ok(tokio::task::spawn_blocking(move || bucket_version(buckets.as_deref()?, None, &id)).await?)
    }

    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        let before = self.installed_version(id);
        let out = self.change("update", id, &progress).await?;
        let after = self.installed_version(id);
        anyhow::ensure!(
            after != before || out.stdout.contains("latest version"),
            "Scoop left {id} at version {}: {}",
            after.unwrap_or_default(),
            out.tail(2)
        );
        Ok(())
    }

    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        self.change("uninstall", id, &progress).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A Scoop root with three apps: one outdated, one held, one current.
    fn fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("am-scoop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = |name: &str, version: &str, install: &str| {
            let current = root.join("apps").join(name).join("current");
            write(
                &current.join("manifest.json"),
                &format!(r#"{{"version": "{version}", "homepage": "https://www.{name}.org/download"}}"#),
            );
            write(&current.join("install.json"), install);
        };
        app("7zip", "24.08", r#"{"bucket": "main", "architecture": "64bit"}"#);
        app("git", "2.40.0", r#"{"bucket": "main", "hold": true}"#);
        app("ripgrep", "14.1.1", r#"{"bucket": "main"}"#);
        // Scoop itself: a git checkout without manifest.json.
        std::fs::create_dir_all(root.join("apps/scoop/current/bin")).unwrap();
        write(&root.join("buckets/main/bucket/7zip.json"), r#"{"version": "25.01"}"#);
        write(&root.join("buckets/main/bucket/git.json"), r#"{"version": "2.47.1"}"#);
        write(&root.join("buckets/main/bucket/ripgrep.json"), "\u{feff}{\"version\": \"14.1.1\"}");
        write(&root.join("buckets/extras/bucket/vscode.json"), r#"{"version": "1.96.0"}"#);
        root
    }

    #[test]
    fn scans_apps_and_bucket_versions() {
        let root = fixture("scan");
        let mut apps = scan_root(&root, false, Some(&root.join("buckets")));
        apps.sort_by(|a, b| a.name.cmp(&b.name));
        let summary: Vec<(&str, &str, Option<&str>)> = apps
            .iter()
            .map(|p| (p.name.as_str(), p.installed_version.as_str(), p.available_version.as_deref()))
            .collect();
        assert_eq!(
            summary,
            [("7zip", "24.08", Some("25.01")), ("git", "2.40.0", None), ("ripgrep", "14.1.1", None)],
            "held apps and current apps have no update; Scoop itself is left out"
        );
        let zip = &apps[0];
        assert_eq!(zip.fingerprint, "scoop:7zip");
        assert_eq!(zip.source, SourceKind::Scoop);
        assert_eq!(zip.source_id, "7zip");
        assert_eq!(zip.publisher, "7zip.org");
        assert_eq!(zip.install_location, Some(root.join("apps/7zip/current")));

        let global = scan_root(&root, true, None);
        assert!(global.iter().all(|p| p.fingerprint.starts_with("scoop:global:") && p.available_version.is_none()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn finds_versions_in_any_bucket() {
        let root = fixture("buckets");
        let buckets = root.join("buckets");
        assert_eq!(bucket_version(&buckets, None, "vscode").as_deref(), Some("1.96.0"));
        assert_eq!(bucket_version(&buckets, Some("main"), "vscode"), None);
        assert_eq!(bucket_version(&buckets, None, "nosuch"), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn global_detection() {
        let user = fixture("user");
        let global = fixture("global");
        std::fs::create_dir_all(global.join("apps/onlyglobal/current")).unwrap();
        let scoop = Scoop::new(Roots { user: Some(user.clone()), global: Some(global.clone()) });
        assert!(!scoop.is_global("7zip"), "installed for the user");
        assert!(scoop.is_global("onlyglobal"));
        assert_eq!(scoop.installed_version("ripgrep").as_deref(), Some("14.1.1"));
        std::fs::remove_dir_all(&user).unwrap();
        std::fs::remove_dir_all(&global).unwrap();
    }

    #[test]
    fn errors_in_output() {
        assert_eq!(has_error("Updating 'x'\nERROR 'x' is still running.").as_deref(), Some("'x' is still running."));
        assert!(has_error("Couldn't find manifest for 'nosuch'.").is_some());
        assert_eq!(has_error("'7zip' (25.01) was installed successfully!"), None);
    }
}
