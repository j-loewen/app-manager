//! Python packages of the default interpreter, through `python -m pip`.
//! Only top-level packages are listed (`--not-required`): the ones somebody
//! installed, not their dependencies. On Windows the `py` launcher picks the
//! interpreter, which also avoids the Microsoft Store `python.exe` stub.
//!
//! Changes run with administrator rights when pip could not write a
//! package's folders otherwise: an interpreter installed for all users, such
//! as Chocolatey's `C:\Python315`, with no `Scripts` folder the user can
//! create. Packages in the user site get `--user` instead.

use crate::process;
use am_core::source::{PackageSource, ProgressFn, report};
use am_core::{Package, SourceKind};
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const QUERY_TIMEOUT: Duration = Duration::from_secs(300);
const CHANGE_TIMEOUT: Duration = Duration::from_secs(60 * 20);

#[derive(Debug, Default)]
pub struct Pip {
    python: OnceLock<Option<String>>,
}

/// PEP 503 name: lowercase, runs of `-`, `_` and `.` become `-`.
pub fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// `pip list --format json`: `[{"name", "version", "latest_version"?}]`.
pub fn parse_list(text: &str) -> Vec<(String, String, Option<String>)> {
    let json: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or_default();
    json.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|p| {
                    Some((
                        p["name"].as_str()?.to_string(),
                        p["version"].as_str()?.to_string(),
                        p["latest_version"].as_str().map(String::from),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `pip index versions <name>` starts with `name (1.2.3)`.
pub fn parse_index_versions(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let start = line.find('(')? + 1;
    let end = line[start..].find(')')? + start;
    Some(line[start..end].trim().to_string()).filter(|v| !v.is_empty())
}

/// Asks the interpreter where a package's files go (`sys.argv[1]` is the
/// package): `{"exe", "user", "dirs"}`.
const LAYOUT_SCRIPT: &str = r#"import json, os, site, sys, sysconfig
from importlib import metadata
def norm(p):
    return os.path.normcase(os.path.realpath(p))
try:
    where = norm(str(metadata.distribution(sys.argv[1]).locate_file("")))
except Exception:
    where = ""
user = site.ENABLE_USER_SITE and where == norm(site.getusersitepackages())
if user:
    dirs = []
else:
    paths = sysconfig.get_paths()
    dirs = [paths["purelib"], paths["platlib"], paths["scripts"]]
print(json.dumps({"exe": sys.executable, "user": bool(user), "dirs": dirs}))
"#;

/// Where pip writes when it changes one package.
#[derive(Debug, Default, PartialEq, serde::Deserialize)]
pub struct Layout {
    /// The interpreter's full path, so an elevated run uses the same one.
    pub exe: String,
    /// The package is in the user site: changes need `--user`.
    pub user: bool,
    /// site-packages and the scripts folder; empty for the user site.
    pub dirs: Vec<PathBuf>,
    /// pip cannot write `dirs` without administrator rights.
    #[serde(skip)]
    pub admin: bool,
}

pub fn parse_layout(text: &str) -> Option<Layout> {
    serde_json::from_str(text.lines().rev().find(|l| l.trim_start().starts_with('{'))?).ok()
}

/// Whether this process can write to `dir`, or create it when it is missing.
/// Tried for real: ACLs decide on Windows, not the read-only flag.
pub fn writable(dir: &Path) -> bool {
    let Some(existing) = dir.ancestors().find(|d| d.is_dir()) else { return false };
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let probe = existing.join(format!(".app-manager-probe-{}-{nanos}", std::process::id()));
    if existing == dir {
        let created = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
        let _ = std::fs::remove_file(&probe);
        created
    } else {
        // pip has to create the missing folder.
        let created = std::fs::create_dir(&probe).is_ok();
        let _ = std::fs::remove_dir(&probe);
        created
    }
}

impl Pip {
    /// The interpreter to run pip with, once found.
    async fn python(&self) -> Option<String> {
        if let Some(found) = self.python.get() {
            return found.clone();
        }
        let candidates: &[&str] = if cfg!(windows) { &["py", "python"] } else { &["python3", "python"] };
        let mut found = None;
        for candidate in candidates {
            let ok =
                process::run(candidate, &["-m", "pip", "--version"], QUERY_TIMEOUT).await.is_ok_and(|o| o.success());
            if ok {
                found = Some(candidate.to_string());
                break;
            }
        }
        self.python.get_or_init(|| found).clone()
    }

    async fn pip(&self, args: &[&str]) -> anyhow::Result<process::CmdOutput> {
        let python = self.python().await.ok_or_else(|| anyhow::anyhow!("pip was not found"))?;
        let mut all = vec!["-m", "pip"];
        all.extend_from_slice(args);
        all.push("--disable-pip-version-check");
        process::run(&python, &all, QUERY_TIMEOUT).await
    }

    /// Where pip writes for `id`, and whether that needs administrator rights.
    async fn layout(&self, id: &str) -> anyhow::Result<Layout> {
        let python = self.python().await.ok_or_else(|| anyhow::anyhow!("pip was not found"))?;
        let out = process::run(&python, &["-c", LAYOUT_SCRIPT, id], QUERY_TIMEOUT).await?;
        let mut layout = match parse_layout(&out.stdout) {
            Some(layout) if out.success() && !layout.exe.is_empty() => layout,
            // Unknown: run pip as before and let it report any problem.
            _ => {
                tracing::warn!("could not ask {python} where pip installs: {}", out.tail(2));
                Layout { exe: python, ..Default::default() }
            }
        };
        layout.admin = cfg!(windows)
            && !process::is_elevated()
            && tokio::task::spawn_blocking({
                let dirs = layout.dirs.clone();
                move || dirs.iter().any(|d| !writable(d))
            })
            .await
            .unwrap_or(false);
        Ok(layout)
    }

    /// Runs `python -m pip <args>` for packages that share `layout`.
    async fn change(&self, layout: &Layout, args: &[&str], progress: &ProgressFn) -> anyhow::Result<()> {
        let mut all: Vec<String> = ["-m", "pip"].iter().chain(args).map(|a| a.to_string()).collect();
        all.extend(["--disable-pip-version-check".into(), "--no-input".into()]);
        if layout.admin {
            report(progress, "pip needs administrator approval for this Python", None);
        }
        let on_line = {
            let progress = progress.clone();
            move |line: &str| {
                if line.len() > 3 {
                    report(&progress, line.to_string(), None);
                }
            }
        };
        let out = if layout.admin {
            let log = std::env::temp_dir().join(format!("app-manager-pip-{}.log", std::process::id()));
            process::run_elevated(&layout.exe, &all, &log, CHANGE_TIMEOUT, on_line).await?
        } else {
            let refs: Vec<&str> = all.iter().map(String::as_str).collect();
            process::run_streaming_all(&layout.exe, &refs, CHANGE_TIMEOUT, on_line).await?
        };
        anyhow::ensure!(out.success(), "pip {} failed: {}", args[0], out.tail(2));
        Ok(())
    }

    async fn upgrade(&self, layout: &Layout, ids: &[&str], progress: &ProgressFn) -> anyhow::Result<()> {
        let mut args = vec!["install", "--upgrade"];
        if layout.user {
            args.push("--user");
        }
        args.extend_from_slice(ids);
        self.change(layout, &args, progress).await
    }
}

#[async_trait]
impl PackageSource for Pip {
    fn kind(&self) -> SourceKind {
        SourceKind::Pip
    }

    async fn is_available(&self) -> bool {
        self.python().await.is_some()
    }

    async fn list_installed(&self) -> anyhow::Result<Vec<Package>> {
        let out = self.pip(&["list", "--not-required", "--format", "json"]).await?;
        anyhow::ensure!(out.success(), "pip list failed: {}", out.tail(2));
        let installed = parse_list(&out.stdout);
        // `--outdated` asks PyPI; without it the list still shows.
        let latest: HashMap<String, String> =
            match self.pip(&["list", "--outdated", "--not-required", "--format", "json"]).await {
                Ok(o) if o.success() => parse_list(&o.stdout)
                    .into_iter()
                    .filter_map(|(name, _, latest)| Some((normalize(&name), latest?)))
                    .collect(),
                Ok(o) => {
                    tracing::warn!("pip list --outdated failed: {}", o.tail(2));
                    HashMap::new()
                }
                Err(e) => {
                    tracing::warn!("pip list --outdated: {e:#}");
                    HashMap::new()
                }
            };
        Ok(installed
            .into_iter()
            .map(|(name, version, _)| {
                let key = normalize(&name);
                Package {
                    fingerprint: format!("pip:{key}"),
                    available_version: latest.get(&key).filter(|l| am_core::version::is_newer(l, &version)).cloned(),
                    name: name.clone(),
                    publisher: "PyPI".into(),
                    installed_version: version,
                    source: SourceKind::Pip,
                    source_id: name,
                    ..Default::default()
                }
            })
            .collect())
    }

    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>> {
        let out = self.pip(&["index", "versions", id]).await?;
        Ok(if out.success() { parse_index_versions(&out.stdout) } else { None })
    }

    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        let layout = self.layout(id).await?;
        self.upgrade(&layout, &[id], &progress).await
    }

    /// Packages that need administrator rights share one prompt.
    async fn update_many(&self, ids: &[String], progress: ProgressFn) -> Vec<anyhow::Result<()>> {
        let mut results: Vec<Option<anyhow::Result<()>>> = ids.iter().map(|_| None).collect();
        let mut admin: Vec<(usize, Layout)> = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            match self.layout(id).await {
                Ok(layout) if layout.admin => admin.push((i, layout)),
                Ok(layout) => results[i] = Some(self.upgrade(&layout, &[id], &progress).await),
                Err(e) => results[i] = Some(Err(e)),
            }
        }
        if let Some((_, layout)) = admin.first() {
            let names: Vec<&str> = admin.iter().map(|(i, _)| ids[*i].as_str()).collect();
            // pip installs all of them or none.
            let outcome = self.upgrade(layout, &names, &progress).await.map_err(|e| format!("{e:#}"));
            for (i, _) in &admin {
                results[*i] = Some(outcome.clone().map_err(anyhow::Error::msg));
            }
        }
        results.into_iter().map(|r| r.unwrap_or_else(|| Err(anyhow::anyhow!("not updated")))).collect()
    }

    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        let layout = self.layout(id).await?;
        self.change(&layout, &["uninstall", "-y", id], &progress).await
    }

    async fn needs_admin(&self, id: &str) -> bool {
        self.layout(id).await.is_ok_and(|l| l.admin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(normalize("Django"), "django");
        assert_eq!(normalize("ruamel.yaml"), "ruamel-yaml");
        assert_eq!(normalize("typing__extensions"), "typing-extensions");
    }

    #[test]
    fn lists() {
        let installed = r#"[{"name": "pip", "version": "26.3"}, {"name": "black", "version": "25.1.0"}]"#;
        assert_eq!(
            parse_list(installed),
            [("pip".into(), "26.3".into(), None), ("black".into(), "25.1.0".into(), None)]
        );
        let outdated =
            r#"[{"name": "pip", "version": "26.3", "latest_version": "26.3.1", "latest_filetype": "wheel"}]"#;
        assert_eq!(parse_list(outdated)[0].2.as_deref(), Some("26.3.1"));
        assert!(parse_list("").is_empty());
    }

    #[test]
    fn layouts() {
        let system = r#"{"exe": "C:\\Python315\\python.exe", "user": false, "dirs": ["C:\\Python315\\Lib\\site-packages", "C:\\Python315\\Lib\\site-packages", "C:\\Python315\\Scripts"]}"#;
        let layout = parse_layout(system).unwrap();
        assert_eq!(layout.exe, r"C:\Python315\python.exe");
        assert!(!layout.user && !layout.admin);
        assert_eq!(layout.dirs.last().unwrap(), Path::new(r"C:\Python315\Scripts"));
        let user =
            parse_layout("some warning\n{\"exe\": \"/usr/bin/python3\", \"user\": true, \"dirs\": []}\n").unwrap();
        assert!(user.user && user.dirs.is_empty());
        assert_eq!(parse_layout("Traceback (most recent call last):"), None);
    }

    #[test]
    fn writable_folders() {
        let dir = std::env::temp_dir().join(format!("am-pip-writable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(writable(&dir));
        // Missing folders count when they can be created.
        assert!(writable(&dir.join("Scripts").join("deeper")));
        assert!(!dir.join("Scripts").exists(), "the check leaves nothing behind");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn index_versions() {
        let text = "pip (26.3.1)\nAvailable versions: 26.3.1, 26.3, 26.2\n  INSTALLED: 26.3\n  LATEST:    26.3.1\n";
        assert_eq!(parse_index_versions(text).as_deref(), Some("26.3.1"));
        assert_eq!(parse_index_versions("ERROR: No matching distribution found"), None);
    }
}
