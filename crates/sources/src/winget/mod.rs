//! WinGet through its command line. The table parser lives in [`table`] so
//! the COM API can replace the CLI later without touching the rest.

pub mod table;

use crate::process::{self, CmdOutput};
use am_core::source::{PackageSource, ProgressFn, report};
use am_core::{Package, SourceKind};
use async_trait::async_trait;
use std::time::Duration;

const LIST_TIMEOUT: Duration = Duration::from_secs(180);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(60 * 30);

#[derive(Clone, Debug)]
pub struct WinGet {
    program: String,
}

impl Default for WinGet {
    fn default() -> Self {
        WinGet { program: "winget".into() }
    }
}

/// Maps a WinGet `ARP\…` or `MSIX\…` id to the fingerprint App Manager uses,
/// so registry entries found by WinGet and by the registry scan agree.
pub fn fingerprint_for_id(id: &str) -> Option<String> {
    if let Some(rest) = id.strip_prefix("ARP\\") {
        let mut parts = rest.splitn(3, '\\');
        let (scope, arch, key) = (parts.next()?, parts.next()?, parts.next()?);
        let scope = match (scope, arch) {
            ("Machine", "X86") => "machine32",
            ("Machine", _) => "machine64",
            _ => "user",
        };
        return Some(format!("arp:{scope}:{key}"));
    }
    if let Some(full) = id.strip_prefix("MSIX\\") {
        return Some(format!("msix:{}", msix_family(full)));
    }
    None
}

/// `Name_Version_Arch_ResourceId_PublisherId` → `Name_PublisherId`, which
/// stays the same across updates.
pub fn msix_family(full_name: &str) -> String {
    let parts: Vec<&str> = full_name.split('_').collect();
    if parts.len() >= 5 { format!("{}_{}", parts[0], parts[parts.len() - 1]) } else { full_name.to_string() }
}

/// Converts the rows of `winget list` into packages. Matched packages get a
/// provisional `winget:<id>` fingerprint; the engine moves them onto the
/// registry entry they belong to.
pub fn packages_from_list(table: &table::Table) -> Vec<Package> {
    let n = table.headers.len();
    if n < 3 {
        return Vec::new();
    }
    // Name, Id, Version, [Available], [Source]
    let (avail_col, source_col) = match n {
        3 => (None, None),
        4 => {
            let last_has_digits = table.rows.iter().any(|r| r[3].chars().any(|c| c.is_ascii_digit()));
            if last_has_digits { (Some(3), None) } else { (None, Some(3)) }
        }
        _ => (Some(3), Some(n - 1)),
    };
    table
        .rows
        .iter()
        .filter(|r| !r[1].is_empty() && !r[1].contains(' '))
        .map(|r| {
            let (name, id, version) = (r[0].clone(), r[1].clone(), r[2].clone());
            let available = avail_col.map(|c| r[c].clone()).filter(|v| !v.is_empty());
            let source = source_col.map(|c| r[c].to_ascii_lowercase()).unwrap_or_default();
            if let Some(fp) = fingerprint_for_id(&id) {
                return Package { fingerprint: fp, name, installed_version: version, ..Default::default() };
            }
            let truncated = id.ends_with('…');
            let kind = match source.as_str() {
                _ if truncated => SourceKind::Local,
                "msstore" => SourceKind::MsStore,
                "" => SourceKind::Local,
                _ => SourceKind::WinGet,
            };
            Package {
                fingerprint: format!("winget:{}", id.trim_end_matches('…')),
                name,
                installed_version: version,
                available_version: if kind == SourceKind::Local { None } else { available },
                source: kind,
                source_id: if kind == SourceKind::Local { String::new() } else { id },
                ..Default::default()
            }
        })
        .collect()
}

impl WinGet {
    async fn run(&self, args: &[&str], timeout: Duration) -> anyhow::Result<CmdOutput> {
        process::run(&self.program, args, timeout).await
    }

    async fn run_with_progress(&self, args: &[&str], what: &str, progress: &ProgressFn) -> anyhow::Result<CmdOutput> {
        let percent = regex::Regex::new(r"(\d{1,3})\s*%").expect("valid regex");
        let size = regex::Regex::new(r"([\d.]+)\s*[KMG]B\s*/\s*([\d.]+)\s*[KMG]B").expect("valid regex");
        let what = what.to_string();
        let progress = progress.clone();
        process::run_streaming(&self.program, args, INSTALL_TIMEOUT, move |line| {
            let fraction =
                percent.captures(line).and_then(|c| c[1].parse::<f32>().ok()).map(|p| p / 100.0).or_else(|| {
                    let c = size.captures(line)?;
                    let (a, b) = (c[1].parse::<f32>().ok()?, c[2].parse::<f32>().ok()?);
                    (b > 0.0).then(|| (a / b).min(1.0))
                });
            let text = line.trim_matches(|c: char| c == '█' || c == '▒' || c.is_whitespace());
            if fraction.is_some() {
                report(&progress, format!("{what}…"), fraction);
            } else if text.len() > 3 && !text.chars().all(|c| "-\\|/".contains(c)) {
                report(&progress, format!("{what}: {text}"), None);
            }
        })
        .await
    }

    /// Adds a blocking pin so `winget upgrade --all` skips the package.
    pub async fn pin(&self, id: &str) -> anyhow::Result<()> {
        let out = self
            .run(
                &[
                    "pin",
                    "add",
                    "--id",
                    id,
                    "--exact",
                    "--blocking",
                    "--force",
                    "--disable-interactivity",
                    "--accept-source-agreements",
                ],
                LIST_TIMEOUT,
            )
            .await?;
        anyhow::ensure!(out.success(), "winget pin failed: {}", out.tail(2));
        Ok(())
    }

    pub async fn unpin(&self, id: &str) -> anyhow::Result<()> {
        let out = self.run(&["pin", "remove", "--id", id, "--exact", "--disable-interactivity"], LIST_TIMEOUT).await?;
        anyhow::ensure!(out.success(), "winget pin remove failed: {}", out.tail(2));
        Ok(())
    }
}

/// WinGet's exit code when the installed package was not found by id.
const NO_APPLICABLE_UPDATE: i32 = 0x8A15002Bu32 as i32;

#[async_trait]
impl PackageSource for WinGet {
    fn kind(&self) -> SourceKind {
        SourceKind::WinGet
    }

    async fn is_available(&self) -> bool {
        matches!(self.run(&["--version"], Duration::from_secs(20)).await, Ok(o) if o.success())
    }

    async fn list_installed(&self) -> anyhow::Result<Vec<Package>> {
        let out = self.run(&["list", "--accept-source-agreements", "--disable-interactivity"], LIST_TIMEOUT).await?;
        let table = table::parse(&out.stdout);
        anyhow::ensure!(!table.headers.is_empty(), "could not read the output of `winget list`: {}", out.tail(2));
        Ok(packages_from_list(&table))
    }

    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>> {
        let out = self
            .run(
                &["search", "--id", id, "--exact", "--accept-source-agreements", "--disable-interactivity"],
                LIST_TIMEOUT,
            )
            .await?;
        let table = table::parse(&out.stdout);
        Ok(table
            .rows
            .iter()
            .find(|r| r.get(1).is_some_and(|i| i.eq_ignore_ascii_case(id)))
            .and_then(|r| r.get(2).cloned())
            .filter(|v| !v.is_empty()))
    }

    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        report(&progress, format!("Updating {id} with WinGet…"), None);
        let args = [
            "upgrade",
            "--id",
            id,
            "--exact",
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
        ];
        let out = self.run_with_progress(&args, "WinGet", &progress).await?;
        tracing::info!("winget upgrade {id}: exit {:?}: {}", out.code, out.tail(3));
        if out.code == Some(NO_APPLICABLE_UPDATE) {
            anyhow::bail!("WinGet found no applicable update for {id}");
        }
        anyhow::ensure!(out.success(), "WinGet upgrade failed (exit code {:?}): {}", out.code, out.tail(2));
        Ok(())
    }

    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        report(&progress, format!("Uninstalling {id} with WinGet…"), None);
        let args =
            ["uninstall", "--id", id, "--exact", "--silent", "--accept-source-agreements", "--disable-interactivity"];
        let out = self.run_with_progress(&args, "WinGet", &progress).await?;
        anyhow::ensure!(out.success(), "WinGet uninstall failed (exit code {:?}): {}", out.code, out.tail(2));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arp_and_msix_fingerprints() {
        assert_eq!(fingerprint_for_id("ARP\\User\\X64\\Magpie").as_deref(), Some("arp:user:Magpie"));
        assert_eq!(fingerprint_for_id("ARP\\Machine\\X86\\IDSN_14_0_3").as_deref(), Some("arp:machine32:IDSN_14_0_3"));
        assert_eq!(fingerprint_for_id("ARP\\Machine\\X64\\{8719}").as_deref(), Some("arp:machine64:{8719}"));
        assert_eq!(
            fingerprint_for_id("MSIX\\Microsoft.Microsoft3DViewer_7.2602.8012.0_x64__8wekyb3d8bbwe").as_deref(),
            Some("msix:Microsoft.Microsoft3DViewer_8wekyb3d8bbwe")
        );
        assert_eq!(fingerprint_for_id("newdee.Magpie"), None);
    }

    #[test]
    fn list_rows_to_packages() {
        let row = |a: &str, b: &str, c: &str, d: &str, e: &str| format!("{a:<11}{b:<34}{c:<10}{d:<10}{e}\n");
        let out = [
            row("Name", "Id", "Version", "Available", "Source"),
            format!("{}\n", "-".repeat(70)),
            row("Magpie", "newdee.Magpie", "0.6.0", "0.6.18", "winget"),
            row("AlbumCraft", "ARP\\Machine\\X64\\{8719}", "1.2.0", "", ""),
            row("Spotify", "9NCBCSZSJRSB", "1.2.3", "", "msstore"),
            row("Long app", "Some.Long.Id…", "1.0", "2.0", "winget"),
        ]
        .concat();
        let pkgs = packages_from_list(&table::parse(&out));
        assert_eq!(pkgs.len(), 4);
        assert_eq!(pkgs[0].fingerprint, "winget:newdee.Magpie");
        assert_eq!(pkgs[0].source, SourceKind::WinGet);
        assert_eq!(pkgs[0].available_version.as_deref(), Some("0.6.18"));
        assert_eq!(pkgs[1].fingerprint, "arp:machine64:{8719}");
        assert_eq!(pkgs[1].source, SourceKind::Local);
        assert_eq!(pkgs[2].source, SourceKind::MsStore);
        assert_eq!(pkgs[3].source, SourceKind::Local, "a truncated id cannot be updated by id");
    }
}
