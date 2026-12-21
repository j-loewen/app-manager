use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Where a package was found or where its updates come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SourceKind {
    /// Found on the system (registry / MSIX) without any update source.
    #[default]
    Local,
    WinGet,
    MsStore,
    GitHub,
    Scoop,
    Chocolatey,
    Cargo,
    Npm,
    Pip,
    Apt,
    Dnf,
    Pacman,
    Flatpak,
}

impl SourceKind {
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Local => "Local",
            SourceKind::WinGet => "WinGet",
            SourceKind::MsStore => "MS Store",
            SourceKind::GitHub => "GitHub",
            SourceKind::Scoop => "Scoop",
            SourceKind::Chocolatey => "Chocolatey",
            SourceKind::Cargo => "Cargo",
            SourceKind::Npm => "npm",
            SourceKind::Pip => "pip",
            SourceKind::Apt => "apt",
            SourceKind::Dnf => "dnf",
            SourceKind::Pacman => "pacman",
            SourceKind::Flatpak => "Flatpak",
        }
    }
}

/// One installed (or tracked) app as reported by the scanners, before the
/// user's overrides are applied.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Package {
    /// Stable identity that survives rescans and updates, e.g.
    /// `arp:user:Magpie`, `msix:Microsoft.WindowsTerminal_…`, `winget:Foo.Bar`,
    /// `github:owner/repo`.
    pub fingerprint: String,
    pub name: String,
    pub publisher: String,
    pub installed_version: String,
    /// Newer version offered by the auto-detected source, if any.
    pub available_version: Option<String>,
    /// The auto-detected update source.
    pub source: SourceKind,
    /// Id inside that source (WinGet id, `owner/repo`, …). Empty for `Local`.
    pub source_id: String,
    pub install_location: Option<PathBuf>,
    pub icon_path: Option<PathBuf>,
    /// Which icon in `icon_path` (an exe or dll can hold several): an index,
    /// or a negative resource id, as in `DisplayIcon` values like `app.exe,-101`.
    #[serde(default)]
    pub icon_index: i32,
    pub uninstall_command: Option<String>,
    pub quiet_uninstall_command: Option<String>,
    /// Fingerprints of registry entries this package installed (Chocolatey
    /// records them). The merge folds those entries into this package.
    #[serde(default)]
    pub owns: Vec<String>,
}
