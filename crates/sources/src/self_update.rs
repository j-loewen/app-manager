//! Updates of App Manager itself, from the releases of its GitHub repo.
//!
//! How it updates depends on how it was installed ([`Channel`]): the
//! installer runs the new setup silently, the portable ZIP swaps its files
//! (the running exe is renamed to `.old`, which Windows allows), and the
//! MSIX opens the new package in App Installer. Every download is checked
//! against the release's `SHA256SUMS`.

use crate::github::{Asset, GithubClient, Release, pick_release};
use crate::install;
use am_core::source::ProgressFn;
use anyhow::Context;
use std::path::{Path, PathBuf};

pub const OWNER: &str = "j-loewen";
pub const REPO: &str = "app-manager";

/// How this copy of App Manager was installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// The setup.exe installer; `all_users` installs need administrator
    /// approval to update.
    Installer {
        all_users: bool,
    },
    /// The ZIP, unpacked into a folder App Manager can write to.
    Portable,
    /// The portable ZIP in a folder App Manager cannot write to.
    ReadOnly,
    Msix,
    /// Built from source (`target\debug` or `target\release`), or a platform
    /// without release packages yet.
    Source,
}

impl Channel {
    /// Works out the channel from the exe's location.
    pub fn detect(exe: &Path) -> Channel {
        if !cfg!(windows) {
            return Channel::Source;
        }
        let Some(dir) = exe.parent() else { return Channel::Source };
        let names: Vec<String> = exe.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();
        if names.iter().any(|n| n == "windowsapps") {
            return Channel::Msix;
        }
        let built = dir.file_name().is_some_and(|n| n == "debug" || n == "release")
            && dir.parent().and_then(Path::file_name).is_some_and(|n| n == "target");
        if built {
            return Channel::Source;
        }
        let writable = crate::pip::writable(dir);
        if dir.join("unins000.exe").is_file() {
            Channel::Installer { all_users: !writable }
        } else if writable {
            Channel::Portable
        } else {
            Channel::ReadOnly
        }
    }

    /// The release file this channel installs from, e.g.
    /// `app-manager-0.2.0-setup.exe`.
    pub fn asset_suffix(self) -> Option<&'static str> {
        match self {
            Channel::Installer { .. } => Some("-setup.exe"),
            Channel::Portable => Some("-windows-x64.zip"),
            Channel::Msix => Some("-x64.msix"),
            Channel::ReadOnly | Channel::Source => None,
        }
    }

    /// What updating does, for the confirmation dialog.
    pub fn describe(self, dir: &Path) -> String {
        match self {
            Channel::Installer { all_users: false } => {
                "The new installer runs in the background and App Manager starts again.".into()
            }
            Channel::Installer { all_users: true } => "The new installer runs in the background (it asks for \
                 administrator approval, as App Manager is installed for all users) and App Manager starts again."
                .into(),
            Channel::Portable => {
                format!("The new version replaces the files in {} and App Manager starts again.", dir.display())
            }
            Channel::Msix => "App Installer opens to install the new version.".into(),
            Channel::ReadOnly => format!(
                "App Manager cannot write to {}. Download the new version from the release page.",
                dir.display()
            ),
            Channel::Source => "This copy was built from source: update it with git pull and cargo build.".into(),
        }
    }
}

/// A newer release this copy can update to.
#[derive(Clone, Debug, PartialEq)]
pub struct Available {
    pub version: String,
    /// The release page ("What's new").
    pub url: String,
    /// The file to install; `None` when this channel cannot update itself.
    pub asset: Option<Asset>,
    pub checksums: Option<Asset>,
}

/// The newest release, when it is newer than `current`. Prereleases count
/// only when `current` is one.
pub fn newer_release(releases: &[Release], current: &str, channel: Channel) -> Option<Available> {
    let release = pick_release(releases, current.contains('-'))?;
    let version = release.version();
    if !am_core::version::is_newer(&version, current) {
        return None;
    }
    let asset = channel.asset_suffix().and_then(|suffix| {
        let name = format!("{REPO}-{version}{suffix}");
        release.assets.iter().find(|a| a.name.eq_ignore_ascii_case(&name)).cloned()
    });
    let checksums = release.assets.iter().find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS")).cloned();
    Some(Available { version, url: release.html_url.clone(), asset, checksums })
}

pub async fn check(client: &GithubClient, current: &str, channel: Channel) -> anyhow::Result<Option<Available>> {
    let releases = client.releases(OWNER, REPO).await?;
    Ok(newer_release(&releases, current, channel))
}

/// Downloads the update into `dir` and checks it against `SHA256SUMS`.
pub async fn download(
    client: &GithubClient,
    available: &Available,
    dir: &Path,
    progress: &ProgressFn,
) -> anyhow::Result<PathBuf> {
    let asset = available.asset.as_ref().context("this copy of App Manager cannot update itself")?;
    let sums = available.checksums.as_ref().context("the release has no SHA256SUMS to check the download")?;
    let expected = install::parse_sha256sums(&client.text(&sums.browser_download_url).await?, &asset.name)
        .with_context(|| format!("SHA256SUMS does not list {}", asset.name))?;
    let file = install::download(client.http(), &asset.browser_download_url, dir, &asset.name, progress).await?;
    let actual = install::sha256_file(&file).await?;
    if actual != expected {
        let _ = std::fs::remove_file(&file);
        anyhow::bail!("{} does not match its checksum; it was not installed", asset.name);
    }
    Ok(file)
}

/// The arguments for a silent run of the new installer. `/RELAUNCH=1` makes
/// it start App Manager again when it is done.
pub fn installer_args(all_users: bool) -> Vec<&'static str> {
    vec![
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/RELAUNCH=1",
        if all_users { "/ALLUSERS" } else { "/CURRENTUSER" },
    ]
}

fn old_exe(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    exe.with_file_name(name)
}

/// Replaces the portable copy's files with the ZIP's. The running exe is
/// renamed to `<exe>.old` first (deleted on the next start); if the new
/// one cannot be written, the old one is put back.
pub fn apply_portable(archive: &Path, exe: &Path) -> anyhow::Result<()> {
    let dir = exe.parent().context("the exe has no folder")?;
    let staging = archive.with_extension("unpacked");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let file = std::fs::File::open(archive)?;
    zip::ZipArchive::new(file)
        .context("the download is not a valid ZIP file")?
        .extract(&staging)
        .context("could not extract the update")?;
    let root = install::zip_install::content_root(&staging)?;
    let exe_name = exe.file_name().context("the exe has no name")?;
    let new_exe = root.join(exe_name);
    anyhow::ensure!(new_exe.is_file(), "the update has no {}", exe_name.to_string_lossy());

    let old = old_exe(exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).with_context(|| format!("could not move {} aside", exe.display()))?;
    if let Err(e) = std::fs::copy(&new_exe, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(e).with_context(|| format!("could not write {}", exe.display()));
    }
    let mut files = Vec::new();
    install::zip_install::walk(&root, &root, &mut files)?;
    for rel in files.iter().filter(|r| r.as_os_str() != exe_name) {
        let dest = dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(root.join(rel), &dest).with_context(|| format!("could not write {}", dest.display()))?;
    }
    let _ = std::fs::remove_dir_all(&staging);
    Ok(())
}

/// Removes what a portable update left behind (`<exe>.old`).
pub fn cleanup(exe: &Path) {
    let old = old_exe(exe);
    if old.exists() {
        // The old process may still be exiting.
        for _ in 0..20 {
            if std::fs::remove_file(&old).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn release(tag: &str, prerelease: bool, assets: &[&str]) -> Release {
        Release {
            tag_name: tag.into(),
            name: None,
            prerelease,
            draft: false,
            html_url: format!("https://github.com/j-loewen/app-manager/releases/tag/{tag}"),
            published_at: None,
            assets: assets
                .iter()
                .map(|n| Asset { name: n.to_string(), browser_download_url: format!("https://dl/{n}"), size: 1 })
                .collect(),
        }
    }

    fn assets(version: &str) -> Vec<String> {
        [
            format!("app-manager-{version}-setup.exe"),
            format!("app-manager-{version}-windows-x64.zip"),
            format!("app-manager-{version}-x64.msix"),
            "SHA256SUMS".to_string(),
        ]
        .to_vec()
    }

    #[test]
    fn picks_the_asset_of_the_channel() {
        let names = assets("0.2.0");
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let releases = [release("v0.2.0", false, &names), release("v0.1.0", false, &[])];
        let found = newer_release(&releases, "0.1.0", Channel::Installer { all_users: false }).unwrap();
        assert_eq!(found.version, "0.2.0");
        assert_eq!(found.asset.unwrap().name, "app-manager-0.2.0-setup.exe");
        assert_eq!(found.checksums.unwrap().name, "SHA256SUMS");
        let zip = newer_release(&releases, "0.1.0", Channel::Portable).unwrap();
        assert_eq!(zip.asset.unwrap().name, "app-manager-0.2.0-windows-x64.zip");
        let msix = newer_release(&releases, "0.1.0", Channel::Msix).unwrap();
        assert_eq!(msix.asset.unwrap().name, "app-manager-0.2.0-x64.msix");
        // Built from source: told about it, nothing to install.
        assert_eq!(newer_release(&releases, "0.1.0", Channel::Source).unwrap().asset, None);
        // Up to date, or ahead.
        assert_eq!(newer_release(&releases, "0.2.0", Channel::Portable), None);
        assert_eq!(newer_release(&releases, "0.3.0", Channel::Portable), None);
    }

    #[test]
    fn prereleases_only_for_prerelease_builds() {
        let names = assets("0.3.0-rc.1");
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let releases = [release("v0.3.0-rc.1", true, &names), release("v0.2.0", false, &[])];
        assert_eq!(newer_release(&releases, "0.2.0", Channel::Portable), None);
        let found = newer_release(&releases, "0.3.0-beta.1", Channel::Portable).unwrap();
        assert_eq!(found.version, "0.3.0-rc.1");
    }

    #[test]
    fn installer_arguments() {
        assert!(installer_args(false).contains(&"/CURRENTUSER"));
        assert!(installer_args(true).contains(&"/ALLUSERS"));
        assert!(installer_args(true).contains(&"/RELAUNCH=1"));
    }

    #[cfg(windows)]
    #[test]
    fn channels_from_the_exe_location() {
        let base = std::env::temp_dir().join(format!("am-channel-{}", std::process::id()));
        let built = base.join("target").join("release");
        let installed = base.join("Programs").join("App Manager");
        let portable = base.join("Tools").join("AppManager");
        for dir in [&built, &installed, &portable] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(installed.join("unins000.exe"), b"").unwrap();
        let exe = |dir: &Path| dir.join("app-manager.exe");
        assert_eq!(Channel::detect(&exe(&built)), Channel::Source);
        assert_eq!(Channel::detect(&exe(&installed)), Channel::Installer { all_users: false });
        assert_eq!(Channel::detect(&exe(&portable)), Channel::Portable);
        let msix = Path::new(r"C:\Program Files\WindowsApps\j-loewen.AppManager_0.1.0.0_x64__abc\app-manager.exe");
        assert_eq!(Channel::detect(msix), Channel::Msix);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn portable_update_swaps_the_files() {
        let base = std::env::temp_dir().join(format!("am-self-portable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let app = base.join("app");
        std::fs::create_dir_all(&app).unwrap();
        let exe = app.join("app-manager.exe");
        std::fs::write(&exe, b"old exe").unwrap();
        std::fs::write(app.join("README.md"), b"old readme").unwrap();
        std::fs::write(app.join("notes.txt"), b"mine").unwrap();

        let archive = base.join("update.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            for (name, data) in [("app-manager.exe", "new exe"), ("README.md", "new readme"), ("LICENSE", "license")] {
                zip.start_file(name, options).unwrap();
                zip.write_all(data.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        apply_portable(&archive, &exe).unwrap();
        let read = |name: &str| std::fs::read_to_string(app.join(name)).unwrap();
        assert_eq!(read("app-manager.exe"), "new exe");
        assert_eq!(read("README.md"), "new readme");
        assert_eq!(read("LICENSE"), "license");
        assert_eq!(read("notes.txt"), "mine", "other files stay");
        assert_eq!(read("app-manager.exe.old"), "old exe");
        assert!(!archive.with_extension("unpacked").exists());

        cleanup(&exe);
        assert!(!app.join("app-manager.exe.old").exists());

        // A ZIP without the exe changes nothing.
        let empty = base.join("empty.zip");
        zip::ZipWriter::new(std::fs::File::create(&empty).unwrap()).finish().unwrap();
        assert!(apply_portable(&empty, &exe).is_err());
        assert_eq!(read("app-manager.exe"), "new exe");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
