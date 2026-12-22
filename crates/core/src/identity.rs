//! Identity and overrides: what the user corrected about an app wins over
//! what the scanners detected. Overrides are keyed by the package
//! fingerprint, so they survive rescans and updates.

use crate::model::{Package, SourceKind};
use crate::version;
use serde::{Deserialize, Serialize};

/// Where updates for an app come from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum SourceBinding {
    /// Use what the scanners detected.
    #[default]
    Auto,
    /// Never check this app for updates (wrong match that has no replacement).
    Unlinked,
    WinGet {
        id: String,
    },
    GitHub(GithubBinding),
    /// A Scoop app by name.
    Scoop {
        id: String,
    },
    /// A Chocolatey package by id.
    Chocolatey {
        id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GithubBinding {
    /// `owner/repo`
    pub repo: String,
    /// Glob (`magpie-*-setup.exe`) or `re:` + regex matched against asset names.
    pub asset_pattern: String,
    pub method: InstallMethod,
    pub include_prereleases: bool,
    /// Verify the download against a `SHA256SUMS` / `<asset>.sha256` asset when present.
    pub verify_checksums: bool,
    /// Folder an EXE or MSI installer installs to, when it can be told
    /// (Inno Setup, NSIS, MSI); empty for the installer's default.
    pub install_dir: String,
    /// What App Manager set up for a portable app it installed.
    pub portable: PortableSetup,
}

impl Default for GithubBinding {
    fn default() -> Self {
        GithubBinding {
            repo: String::new(),
            asset_pattern: String::new(),
            method: InstallMethod::default(),
            include_prereleases: false,
            verify_checksums: true,
            install_dir: String::new(),
            portable: PortableSetup::default(),
        }
    }
}

/// Shortcuts and registration of a portable app installed by App Manager.
/// Apps the user added by hand (pointing at a folder they manage) keep
/// `managed` false, so uninstalling never deletes their files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortableSetup {
    /// App Manager created the install folder; uninstalling deletes it.
    pub managed: bool,
    pub start_menu: bool,
    pub desktop: bool,
    /// Listed in Windows "Installed apps" through a per-user uninstall entry.
    pub register: bool,
    /// The program, relative to the install folder (`app.exe`).
    pub exe: String,
    /// The shortcut files that were created, removed on uninstall.
    pub links: Vec<String>,
}

impl GithubBinding {
    pub fn owner_repo(&self) -> Option<(&str, &str)> {
        let repo = self.repo.trim().trim_end_matches('/');
        let repo =
            repo.strip_prefix("https://github.com/").or_else(|| repo.strip_prefix("github.com/")).unwrap_or(repo);
        let (owner, name) = repo.split_once('/')?;
        let name = name.split('/').next().unwrap_or(name).trim_end_matches(".git");
        (!owner.is_empty() && !name.is_empty()).then_some((owner, name))
    }
}

/// How a downloaded release asset is installed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum InstallMethod {
    /// Run the installer with these arguments (NSIS `/S`, Inno `/VERYSILENT /NORESTART`, …).
    Exe { args: String },
    /// `msiexec /i <file> <args>`
    Msi { args: String },
    /// Install an `.msix` / `.msixbundle` package.
    Msix,
    /// Extract into `target_dir`, replacing everything except the `keep` globs.
    Zip { target_dir: String, keep: Vec<String> },
    /// A program that is a single `.exe`: copied into `target_dir` as `exe`
    /// (empty: `<repo>.exe`), so shortcuts to it keep working.
    Portable { target_dir: String, exe: String },
}

impl InstallMethod {
    /// The folder a portable app (ZIP or single exe) lives in.
    pub fn target_dir(&self) -> Option<&str> {
        match self {
            InstallMethod::Zip { target_dir, .. } | InstallMethod::Portable { target_dir, .. } => {
                Some(target_dir.trim()).filter(|d| !d.is_empty())
            }
            _ => None,
        }
    }

    pub fn is_portable(&self) -> bool {
        matches!(self, InstallMethod::Zip { .. } | InstallMethod::Portable { .. })
    }
}

impl Default for InstallMethod {
    fn default() -> Self {
        // Empty arguments: detect the installer and use its silent switches.
        InstallMethod::Exe { args: String::new() }
    }
}

/// How the installed version of an app is determined.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum VersionDetection {
    /// What the scanner reports (registry DisplayVersion, package manager).
    #[default]
    Auto,
    /// The version App Manager installed last.
    LastInstalled,
    /// File version resource of an executable.
    FileVersion { path: String },
    /// Run a command and take the first regex capture group (or the whole match).
    Command { command: String, regex: String },
}

/// Per-app update policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdatePolicy {
    /// Follow the global auto-update setting.
    #[default]
    Inherit,
    Manual,
    Auto,
    /// Never show updates for this app.
    Ignore,
}

/// Everything the user corrected about one app.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Override {
    pub name: Option<String>,
    pub binding: SourceBinding,
    pub version_detection: VersionDetection,
    pub policy: UpdatePolicy,
    /// An update to exactly this version is not shown.
    pub skipped_version: Option<String>,
    pub hidden: bool,
    /// Set by App Manager after it installed a GitHub release.
    pub last_installed_version: Option<String>,
    /// Also add a `winget pin` for the wrongly matched WinGet id, so a plain
    /// `winget upgrade --all` leaves the app alone too.
    pub winget_pin: Option<String>,
}

impl Override {
    /// True when nothing differs from the automatic behaviour.
    pub fn is_default(&self) -> bool {
        *self == Override { last_installed_version: self.last_installed_version.clone(), ..Override::default() }
    }
}

/// The source an app is actually updated from, after overrides.
#[derive(Clone, Debug, PartialEq)]
pub enum UpdateTarget {
    None,
    /// `detected` is true when WinGet itself matched this id to the app, so
    /// WinGet's `Available` column applies.
    WinGet {
        id: String,
        detected: bool,
    },
    MsStore {
        id: String,
    },
    GitHub(GithubBinding),
    /// Other package managers (Scoop, Chocolatey, …), updated by id.
    Other {
        kind: SourceKind,
        id: String,
    },
}

impl UpdateTarget {
    pub fn kind(&self) -> SourceKind {
        match self {
            UpdateTarget::None => SourceKind::Local,
            UpdateTarget::WinGet { .. } => SourceKind::WinGet,
            UpdateTarget::MsStore { .. } => SourceKind::MsStore,
            UpdateTarget::GitHub(_) => SourceKind::GitHub,
            UpdateTarget::Other { kind, .. } => *kind,
        }
    }

    pub fn id(&self) -> String {
        match self {
            UpdateTarget::None => String::new(),
            UpdateTarget::WinGet { id, .. } | UpdateTarget::MsStore { id } | UpdateTarget::Other { id, .. } => {
                id.clone()
            }
            UpdateTarget::GitHub(b) => b.repo.clone(),
        }
    }

    /// Whether the scanner's own `available_version` applies to this target.
    pub fn uses_detected_availability(&self, pkg: &Package) -> bool {
        match self {
            UpdateTarget::WinGet { detected, .. } => *detected,
            UpdateTarget::MsStore { .. } => pkg.source == SourceKind::MsStore,
            UpdateTarget::Other { kind, id } => *kind == pkg.source && id.eq_ignore_ascii_case(&pkg.source_id),
            _ => false,
        }
    }
}

/// Picks the update source for a package, honouring the user's binding.
pub fn target_for(pkg: &Package, ov: &Override) -> UpdateTarget {
    match &ov.binding {
        SourceBinding::Unlinked => UpdateTarget::None,
        SourceBinding::GitHub(b) => UpdateTarget::GitHub(b.clone()),
        SourceBinding::WinGet { id } => UpdateTarget::WinGet {
            id: id.clone(),
            detected: pkg.source == SourceKind::WinGet && pkg.source_id.eq_ignore_ascii_case(id),
        },
        SourceBinding::Scoop { id } => UpdateTarget::Other { kind: SourceKind::Scoop, id: id.clone() },
        SourceBinding::Chocolatey { id } => UpdateTarget::Other { kind: SourceKind::Chocolatey, id: id.clone() },
        SourceBinding::Auto => match pkg.source {
            SourceKind::Local | SourceKind::GitHub => UpdateTarget::None,
            SourceKind::WinGet => UpdateTarget::WinGet { id: pkg.source_id.clone(), detected: true },
            SourceKind::MsStore => UpdateTarget::MsStore { id: pkg.source_id.clone() },
            kind => UpdateTarget::Other { kind, id: pkg.source_id.clone() },
        },
    }
}

/// An app as shown to the user: scanner data with overrides applied.
#[derive(Clone, Debug)]
pub struct ResolvedApp {
    pub package: Package,
    pub over: Override,
    pub name: String,
    pub installed_version: String,
    pub available_version: Option<String>,
    pub has_update: bool,
    pub target: UpdateTarget,
    /// Effective policy: updates install automatically.
    pub auto_update: bool,
    pub ignored: bool,
    pub overridden: bool,
    /// Why the update check failed (GitHub unreachable, no matching asset, …).
    pub check_error: Option<String>,
    /// Status worth showing, e.g. an installed update that waits for a restart.
    pub note: Option<String>,
}

impl ResolvedApp {
    pub fn fingerprint(&self) -> &str {
        &self.package.fingerprint
    }
}

/// Applies an override to a scanned package.
///
/// * `installed_version` — the version after `VersionDetection` ran (the
///   caller does the I/O); `None` keeps the scanner's version.
/// * `target_available` — latest version the target source reported, for
///   targets whose availability the scanner could not know (GitHub, rebound
///   WinGet ids).
/// * `global_auto` — the global auto-update setting is on.
pub fn resolve(
    pkg: &Package,
    ov: &Override,
    installed_version: Option<String>,
    target_available: Option<String>,
    global_auto: bool,
) -> ResolvedApp {
    let target = target_for(pkg, ov);
    let installed = installed_version.unwrap_or_else(|| pkg.installed_version.clone());
    let detected = target.uses_detected_availability(pkg);
    let available = match target {
        UpdateTarget::None => None,
        _ if detected => pkg.available_version.clone(),
        _ => target_available,
    }
    .filter(|v| !v.trim().is_empty());

    let ignored = ov.policy == UpdatePolicy::Ignore;
    let has_update = match &available {
        None => false,
        Some(_) if ignored => false,
        Some(a) if ov.skipped_version.as_deref() == Some(a.as_str()) => false,
        // WinGet only lists an Available version when it is newer; trust it
        // even for installed versions like "< 1.2" or "Unknown".
        Some(a) if detected && !version::is_comparable(&installed) => !a.is_empty(),
        Some(a) => version::is_newer(a, &installed),
    };
    let auto_update = match ov.policy {
        UpdatePolicy::Auto => true,
        UpdatePolicy::Inherit => global_auto,
        UpdatePolicy::Manual | UpdatePolicy::Ignore => false,
    };

    ResolvedApp {
        name: ov.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| pkg.name.clone()),
        installed_version: installed,
        available_version: available,
        has_update,
        target,
        auto_update: auto_update && !ignored,
        ignored,
        overridden: !ov.is_default(),
        check_error: None,
        note: None,
        over: ov.clone(),
        package: pkg.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real-world case: WinGet matches the user's own Magpie
    /// (github.com/j-loewen/magpie) to the unrelated `newdee.Magpie`.
    fn magpie() -> Package {
        Package {
            fingerprint: "arp:user:Magpie".into(),
            name: "Magpie".into(),
            publisher: "Magpie".into(),
            installed_version: "0.6.0".into(),
            available_version: Some("0.6.18".into()),
            source: SourceKind::WinGet,
            source_id: "newdee.Magpie".into(),
            ..Default::default()
        }
    }

    #[test]
    fn package_manager_targets() {
        let choco = Package {
            fingerprint: "arp:machine32:{YARN}".into(),
            name: "Yarn".into(),
            installed_version: "1.22.22".into(),
            available_version: Some("1.22.23".into()),
            source: SourceKind::Chocolatey,
            source_id: "yarn".into(),
            ..Default::default()
        };
        // Detected: Chocolatey's own outdated check applies.
        let app = resolve(&choco, &Override::default(), None, None, false);
        assert_eq!(app.target, UpdateTarget::Other { kind: SourceKind::Chocolatey, id: "yarn".into() });
        assert!(app.target.uses_detected_availability(&choco));
        assert!(app.has_update);

        // Rebound to a Scoop app: only the looked-up version counts.
        let ov = Override { binding: SourceBinding::Scoop { id: "yarn".into() }, ..Default::default() };
        let app = resolve(&choco, &ov, None, Some("1.22.22".into()), false);
        assert_eq!(app.target, UpdateTarget::Other { kind: SourceKind::Scoop, id: "yarn".into() });
        assert!(!app.target.uses_detected_availability(&choco));
        assert!(!app.has_update);

        let ov = Override { binding: SourceBinding::Chocolatey { id: "YARN".into() }, ..Default::default() };
        assert!(target_for(&choco, &ov).uses_detected_availability(&choco), "ids compare case-insensitively");
    }

    #[test]
    fn auto_trusts_winget_match() {
        let app = resolve(&magpie(), &Override::default(), None, None, false);
        assert_eq!(app.target, UpdateTarget::WinGet { id: "newdee.Magpie".into(), detected: true });
        assert!(app.has_update);
        assert!(!app.overridden);
    }

    #[test]
    fn github_binding_replaces_wrong_winget_match() {
        let ov = Override {
            binding: SourceBinding::GitHub(GithubBinding {
                repo: "j-loewen/magpie".into(),
                asset_pattern: "magpie-*-setup.exe".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        // Latest GitHub release equals the installed version: no update.
        let app = resolve(&magpie(), &ov, None, Some("0.6.0".into()), false);
        assert!(matches!(app.target, UpdateTarget::GitHub(_)));
        assert_eq!(app.available_version.as_deref(), Some("0.6.0"));
        assert!(!app.has_update, "the fake WinGet 0.6.18 update must be gone");
        assert!(app.overridden);

        let app = resolve(&magpie(), &ov, None, Some("0.7.0".into()), false);
        assert!(app.has_update);
    }

    #[test]
    fn unlinked_never_updates() {
        let ov = Override { binding: SourceBinding::Unlinked, ..Default::default() };
        let app = resolve(&magpie(), &ov, None, Some("9.9".into()), true);
        assert_eq!(app.target, UpdateTarget::None);
        assert!(!app.has_update);
    }

    #[test]
    fn rebound_winget_id_uses_looked_up_version() {
        let ov = Override { binding: SourceBinding::WinGet { id: "Other.Magpie".into() }, ..Default::default() };
        let app = resolve(&magpie(), &ov, None, Some("0.6.0".into()), false);
        assert_eq!(app.target, UpdateTarget::WinGet { id: "Other.Magpie".into(), detected: false });
        assert!(!app.has_update);
    }

    #[test]
    fn skip_ignore_and_policy() {
        let skip = Override { skipped_version: Some("0.6.18".into()), ..Default::default() };
        assert!(!resolve(&magpie(), &skip, None, None, false).has_update);

        let ignore = Override { policy: UpdatePolicy::Ignore, ..Default::default() };
        let app = resolve(&magpie(), &ignore, None, None, true);
        assert!(!app.has_update && app.ignored && !app.auto_update);

        assert!(resolve(&magpie(), &Override::default(), None, None, true).auto_update);
        let manual = Override { policy: UpdatePolicy::Manual, ..Default::default() };
        assert!(!resolve(&magpie(), &manual, None, None, true).auto_update);
    }

    #[test]
    fn name_and_version_overrides() {
        let ov = Override { name: Some("Magpie (mine)".into()), ..Default::default() };
        let app = resolve(&magpie(), &ov, Some("0.7.0".into()), None, false);
        assert_eq!(app.name, "Magpie (mine)");
        assert_eq!(app.installed_version, "0.7.0");
        assert!(!app.has_update);
    }

    #[test]
    fn last_installed_alone_is_not_an_override() {
        let ov = Override { last_installed_version: Some("1.0".into()), ..Default::default() };
        assert!(ov.is_default());
    }

    #[test]
    fn owner_repo_parsing() {
        let mut b = GithubBinding { repo: "https://github.com/j-loewen/magpie.git".into(), ..Default::default() };
        assert_eq!(b.owner_repo(), Some(("j-loewen", "magpie")));
        b.repo = "j-loewen/magpie/releases".into();
        assert_eq!(b.owner_repo(), Some(("j-loewen", "magpie")));
        b.repo = "nope".into();
        assert_eq!(b.owner_repo(), None);
    }

    #[test]
    fn bindings_without_new_fields_still_load() {
        let json = r#"{"repo":"a/b","asset_pattern":"b-*.zip","method":{"kind":"Zip","target_dir":"C:/b","keep":[]}}"#;
        let b: GithubBinding = serde_json::from_str(json).unwrap();
        assert_eq!(b.install_dir, "");
        assert_eq!(b.portable, PortableSetup::default());
        assert!(b.verify_checksums, "defaults apply to missing fields");
    }

    #[test]
    fn override_json_roundtrip() {
        let ov = Override {
            binding: SourceBinding::GitHub(GithubBinding {
                repo: "a/b".into(),
                method: InstallMethod::Zip { target_dir: "C:/Tools/b".into(), keep: vec!["config/*".into()] },
                ..Default::default()
            }),
            version_detection: VersionDetection::FileVersion { path: "C:/Tools/b/b.exe".into() },
            ..Default::default()
        };
        let json = serde_json::to_string(&ov).unwrap();
        let back: Override = serde_json::from_str(&json).unwrap();
        assert_eq!(ov, back);
        // Unknown/missing fields fall back to defaults.
        let partial: Override = serde_json::from_str(r#"{"hidden":true}"#).unwrap();
        assert!(partial.hidden);
    }
}
