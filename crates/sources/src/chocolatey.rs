//! Chocolatey. Installed packages are read from its `lib` folder (fast, no
//! `choco` start-up), the registry entries each package created from
//! `.chocolatey\<id>.<version>\.registry`, and updates from `choco outdated`.
//! Changes need administrator rights; [`Chocolatey::update_many`] upgrades
//! all packages of one run in one elevated call, so Windows asks only once.

use crate::process;
use am_core::source::{PackageSource, ProgressFn, report};
use am_core::{Package, SourceKind};
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const QUERY_TIMEOUT: Duration = Duration::from_secs(300);
const CHANGE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug)]
pub struct Chocolatey {
    root: Option<PathBuf>,
    /// Settings: offer pre-release versions (`--pre`).
    prereleases: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Default for Chocolatey {
    fn default() -> Self {
        Chocolatey { root: default_root(), prereleases: Default::default() }
    }
}

/// `%ChocolateyInstall%`, or `%ProgramData%\chocolatey`.
fn default_root() -> Option<PathBuf> {
    let root = std::env::var_os("ChocolateyInstall")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("ProgramData").map(|p| PathBuf::from(p).join("chocolatey")))?;
    root.join("lib").is_dir().then_some(root)
}

/// What App Manager needs from a package's `.nuspec`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Nuspec {
    pub id: String,
    pub version: String,
    pub title: String,
    pub authors: String,
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn tag(text: &str, name: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(r"(?s)<{name}>\s*(?:<!\[CDATA\[)?(.*?)(?:\]\]>)?\s*</{name}>")).ok()?;
    re.captures(text).map(|c| unescape(c[1].trim())).filter(|v| !v.is_empty())
}

pub fn parse_nuspec(text: &str) -> Option<Nuspec> {
    let metadata = text.split("</metadata>").next()?;
    Some(Nuspec {
        id: tag(metadata, "id")?,
        version: tag(metadata, "version")?,
        title: tag(metadata, "title").unwrap_or_default(),
        authors: tag(metadata, "authors").unwrap_or_default(),
    })
}

/// Registry fingerprints (`arp:<scope>:<key>`, as in [`crate::arp`]) of the
/// uninstall entries listed in a `.registry` snapshot.
pub fn registry_fingerprints(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for block in text.split("<key ").skip(1) {
        let Some(path) = tag(block, "KeyPath") else { continue };
        let view = tag(block, "RegistryView").unwrap_or_default();
        let upper = path.to_ascii_uppercase();
        let scope = if upper.starts_with("HKEY_LOCAL_MACHINE") {
            if view == "Registry32" || upper.contains(r"\WOW6432NODE\") { "machine32" } else { "machine64" }
        } else if upper.starts_with("HKEY_CURRENT_USER") || upper.starts_with("HKEY_USERS") {
            "user"
        } else {
            continue;
        };
        if let Some(key) = path.rsplit('\\').next().filter(|k| !k.is_empty()) {
            let fp = format!("arp:{scope}:{key}");
            if !out.contains(&fp) {
                out.push(fp);
            }
        }
    }
    out
}

/// `choco outdated -r` lines `id|installed|available|pinned`, by lowercase id:
/// the available version and whether the package is pinned.
pub fn parse_outdated(text: &str) -> HashMap<String, (String, bool)> {
    let re = regex::Regex::new(r"^([^|\s]+)\|([^|]*)\|([^|]+)\|(true|false)$").expect("valid regex");
    text.lines()
        .filter_map(|l| re.captures(l.trim()))
        .map(|c| (c[1].to_lowercase(), (c[3].trim().to_string(), &c[4] == "true")))
        .collect()
}

/// `choco search -r` lines `id|version`: the version of exactly `id`.
pub fn parse_search(text: &str, id: &str) -> Option<String> {
    text.lines().map(str::trim).find_map(|l| {
        let (name, version) = l.split_once('|')?;
        (name.eq_ignore_ascii_case(id) && !version.trim().is_empty()).then(|| version.trim().to_string())
    })
}

/// Packages that failed, from the "Failures" summary of `choco upgrade`:
/// ` - foo (exited 1) - Error while running …` → `foo` → the message.
pub fn parse_failures(text: &str) -> HashMap<String, String> {
    let re = regex::Regex::new(r"^\s*-\s+(\S+)(?:\s+\(exited (-?\d+)\))?\s+-\s+(.+)$").expect("valid regex");
    let mut out = HashMap::new();
    let mut in_failures = false;
    for line in text.lines() {
        if line.trim() == "Failures" {
            in_failures = true;
        } else if in_failures {
            if let Some(c) = re.captures(line) {
                out.insert(c[1].to_lowercase(), c[3].trim().to_string());
            } else if !line.trim().is_empty() {
                in_failures = false;
            }
        }
    }
    out
}

fn read_nuspec(lib_dir: &Path) -> Option<Nuspec> {
    let dir_name = lib_dir.file_name()?.to_string_lossy().to_string();
    let file = lib_dir.join(format!("{dir_name}.nuspec"));
    let file = if file.is_file() {
        file
    } else {
        std::fs::read_dir(lib_dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("nuspec")))?
    };
    parse_nuspec(&std::fs::read_to_string(file).ok()?)
}

/// Installed packages under a Chocolatey root, without update information.
/// Extensions (`*.extension`) are part of Chocolatey itself and left out.
pub fn scan(root: &Path) -> Vec<Package> {
    let Ok(entries) = std::fs::read_dir(root.join("lib")) else { return Vec::new() };
    let mut out = Vec::new();
    for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let Some(spec) = read_nuspec(&dir) else { continue };
        if spec.id.to_lowercase().ends_with(".extension") {
            continue;
        }
        let registry = root.join(".chocolatey").join(format!("{}.{}", spec.id, spec.version)).join(".registry");
        let owns = std::fs::read_to_string(registry).map(|t| registry_fingerprints(&t)).unwrap_or_default();
        out.push(Package {
            fingerprint: format!("choco:{}", spec.id.to_lowercase()),
            name: if spec.title.is_empty() { spec.id.clone() } else { spec.title },
            publisher: spec.authors,
            installed_version: spec.version,
            source: SourceKind::Chocolatey,
            source_id: spec.id,
            // Portable packages live in their lib folder; installers report
            // their own folder through the registry entry they are merged into.
            install_location: owns.is_empty().then(|| dir.clone()),
            owns,
            ..Default::default()
        });
    }
    out
}

impl Chocolatey {
    pub fn set_prereleases(&self, on: bool) {
        self.prereleases.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// `--pre` when pre-releases are wanted.
    fn pre(&self) -> Option<&'static str> {
        self.prereleases.load(std::sync::atomic::Ordering::Relaxed).then_some("--pre")
    }

    fn root(&self) -> anyhow::Result<&Path> {
        self.root.as_deref().ok_or_else(|| anyhow::anyhow!("Chocolatey is not installed"))
    }

    fn exe(&self) -> anyhow::Result<PathBuf> {
        let root = self.root()?;
        let exe = root.join("choco.exe");
        Ok(if exe.is_file() { exe } else { root.join("bin").join("choco.exe") })
    }

    fn installed_version(&self, id: &str) -> Option<String> {
        read_nuspec(&self.root.as_ref()?.join("lib").join(id)).map(|s| s.version)
    }

    async fn query(&self, args: &[&str]) -> anyhow::Result<String> {
        let exe = self.exe()?;
        let out = process::run(&exe.display().to_string(), args, QUERY_TIMEOUT).await?;
        // With enhanced exit codes, 2 means "there is something to report".
        anyhow::ensure!(matches!(out.code, Some(0 | 2)), "choco {} failed: {}", args[0], out.tail(2));
        Ok(out.stdout)
    }

    /// Runs `choco <args>` with administrator rights, reporting its output.
    async fn change(&self, args: Vec<String>, progress: &ProgressFn) -> anyhow::Result<process::CmdOutput> {
        let exe = self.exe()?;
        let log = std::env::temp_dir().join(format!("app-manager-choco-{}.log", std::process::id()));
        let progress = progress.clone();
        process::run_elevated(&exe.display().to_string(), &args, &log, CHANGE_TIMEOUT, move |line| {
            if line.len() > 3 {
                report(&progress, line.to_string(), None);
            }
        })
        .await
    }
}

fn is_success(code: Option<i32>) -> bool {
    // 1641 and 3010: success, a restart is needed.
    matches!(code, Some(0 | 1641 | 3010))
}

#[async_trait]
impl PackageSource for Chocolatey {
    fn kind(&self) -> SourceKind {
        SourceKind::Chocolatey
    }

    async fn is_available(&self) -> bool {
        cfg!(windows) && self.exe().is_ok_and(|e| e.is_file())
    }

    async fn needs_admin(&self, _id: &str) -> bool {
        !process::is_elevated()
    }

    async fn list_installed(&self) -> anyhow::Result<Vec<Package>> {
        let root = self.root()?.to_path_buf();
        let mut packages = tokio::task::spawn_blocking(move || scan(&root)).await?;
        // `outdated` asks the package feeds; without it the list still shows.
        let mut outdated_args = vec!["outdated", "-r", "--ignore-unfound"];
        outdated_args.extend(self.pre());
        match self.query(&outdated_args).await {
            Ok(text) => {
                let outdated = parse_outdated(&text);
                for p in &mut packages {
                    if let Some((available, pinned)) = outdated.get(&p.source_id.to_lowercase())
                        && !pinned
                    {
                        p.available_version = Some(available.clone());
                    }
                }
            }
            Err(e) => tracing::warn!("{e:#}"),
        }
        Ok(packages)
    }

    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>> {
        let mut args = vec!["search", id, "--exact", "-r"];
        args.extend(self.pre());
        let text = self.query(&args).await?;
        Ok(parse_search(&text, id))
    }

    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        self.update_many(&[id.to_string()], progress).await.pop().unwrap_or(Ok(()))
    }

    async fn update_many(&self, ids: &[String], progress: ProgressFn) -> Vec<anyhow::Result<()>> {
        let before: Vec<Option<String>> = ids.iter().map(|id| self.installed_version(id)).collect();
        report(&progress, "Waiting for administrator approval…", None);
        let mut args = vec!["upgrade".to_string()];
        args.extend(ids.iter().cloned());
        args.extend(["-y", "--no-progress"].map(String::from));
        args.extend(self.pre().map(String::from));
        let out = match self.change(args, &progress).await {
            Ok(out) => out,
            Err(e) => {
                let message = format!("{e:#}");
                return ids.iter().map(|_| Err(anyhow::anyhow!("{message}"))).collect();
            }
        };
        let failures = parse_failures(&out.stdout);
        ids.iter()
            .zip(before)
            .map(|(id, before)| {
                if let Some(message) = failures.get(&id.to_lowercase()) {
                    anyhow::bail!("{message}");
                }
                let changed = self.installed_version(id) != before;
                anyhow::ensure!(
                    changed || is_success(out.code),
                    "choco upgrade failed (exit code {:?}): {}",
                    out.code,
                    out.tail(2)
                );
                Ok(())
            })
            .collect()
    }

    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        report(&progress, "Waiting for administrator approval…", None);
        let args = ["uninstall", id, "-y"].map(String::from).to_vec();
        let out = self.change(args, &progress).await?;
        anyhow::ensure!(is_success(out.code), "choco uninstall failed (exit code {:?}): {}", out.code, out.tail(2));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NUSPEC: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd">
  <metadata>
    <id>python313</id>
    <version>3.13.17</version>
    <title>Python 3.13</title>
    <authors>Python Software Foundation</authors>
    <description>Python &amp; friends</description>
    <dependencies>
      <dependency id="vcredist2015" version="14.0.24215.20170201" />
    </dependencies>
  </metadata>
</package>"#;

    const REGISTRY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<registrySnapshot>
  <keys>
    <key installerType="Msi" displayName="Yarn" displayVersion="1.22.22">
      <RegistryView>Registry32</RegistryView>
      <KeyPath>HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{9C4264B2-06A3-4D5E-99B8-6EC942052E5D}</KeyPath>
      <UninstallString><![CDATA[MsiExec.exe /X{9C4264B2-06A3-4D5E-99B8-6EC942052E5D}]]></UninstallString>
    </key>
    <key installerType="Custom" displayName="Python 3.13.17 (64-bit)">
      <RegistryView>Registry64</RegistryView>
      <KeyPath>HKEY_CURRENT_USER\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{9b3415f5-afcc-46ea-9954-a8000df10f86}</KeyPath>
    </key>
    <key installerType="Msi" displayName="Python Core">
      <RegistryView>Registry64</RegistryView>
      <KeyPath>HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{A785CE7C-D7B0-441D-9E02-26364E96B27C}</KeyPath>
    </key>
  </keys>
</registrySnapshot>"#;

    #[test]
    fn nuspec() {
        let spec = parse_nuspec(NUSPEC).unwrap();
        assert_eq!(spec.id, "python313");
        assert_eq!(spec.version, "3.13.17");
        assert_eq!(spec.title, "Python 3.13");
        assert_eq!(spec.authors, "Python Software Foundation");
        assert_eq!(parse_nuspec("<package/>"), None);
    }

    #[test]
    fn registry_scopes() {
        assert_eq!(
            registry_fingerprints(REGISTRY),
            vec![
                "arp:machine32:{9C4264B2-06A3-4D5E-99B8-6EC942052E5D}",
                "arp:user:{9b3415f5-afcc-46ea-9954-a8000df10f86}",
                "arp:machine64:{A785CE7C-D7B0-441D-9E02-26364E96B27C}",
            ]
        );
        let wow = r#"<key installerType="Msi"><KeyPath>HKEY_LOCAL_MACHINE\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\7-Zip</KeyPath></key>"#;
        assert_eq!(registry_fingerprints(wow), vec!["arp:machine32:7-Zip"]);
        assert!(registry_fingerprints("<registrySnapshot><keys /></registrySnapshot>").is_empty());
    }

    #[test]
    fn outdated() {
        let text =
            "Chocolatey v2.8.0\r\nyarn|1.22.22|1.22.23|false\r\npython313|3.13.17|3.13.18|true\r\nnoise | text\r\n";
        let map = parse_outdated(text);
        assert_eq!(map.get("yarn"), Some(&("1.22.23".to_string(), false)));
        assert_eq!(map.get("python313"), Some(&("3.13.18".to_string(), true)));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn search() {
        assert_eq!(parse_search("yarn|1.22.23\r\nyarnpkg|2.0\r\n", "Yarn").as_deref(), Some("1.22.23"));
        assert_eq!(parse_search("other|1.0", "yarn"), None);
    }

    #[test]
    fn failures() {
        let text = "Chocolatey upgraded 1/3 packages. 2 packages failed.\n See the log for details.\n\nFailures\n \
                    - python313 (exited 1) - Error while running 'chocolateyInstall.ps1'.\n \
                    - nosuch - nosuch not installed. The package was not found with the source(s) listed.\n";
        let f = parse_failures(text);
        assert_eq!(f.get("python313").map(String::as_str), Some("Error while running 'chocolateyInstall.ps1'."));
        assert!(f.get("nosuch").unwrap().starts_with("nosuch not installed"));
        assert_eq!(f.len(), 2);
        assert!(parse_failures("Chocolatey upgraded 1/1 packages.").is_empty());
    }

    #[test]
    fn scans_a_lib_folder() {
        let root = std::env::temp_dir().join(format!("am-choco-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (id, version) in [("python313", "3.13.17"), ("chocolatey-core.extension", "1.4.0"), ("portable", "2.0")] {
            let dir = root.join("lib").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let spec = NUSPEC.replace("python313", id).replace("3.13.17", version);
            std::fs::write(dir.join(format!("{id}.nuspec")), spec).unwrap();
        }
        let meta = root.join(".chocolatey").join("python313.3.13.17");
        std::fs::create_dir_all(&meta).unwrap();
        std::fs::write(meta.join(".registry"), REGISTRY).unwrap();

        let mut found = scan(&root);
        found.sort_by(|a, b| a.source_id.cmp(&b.source_id));
        let ids: Vec<&str> = found.iter().map(|p| p.source_id.as_str()).collect();
        assert_eq!(ids, ["portable", "python313"], "extensions are left out");
        let python = &found[1];
        assert_eq!(python.fingerprint, "choco:python313");
        assert_eq!(python.installed_version, "3.13.17");
        assert_eq!(python.source, SourceKind::Chocolatey);
        assert_eq!(python.owns.len(), 3);
        assert_eq!(python.install_location, None);
        assert_eq!(found[0].install_location, Some(root.join("lib").join("portable")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
