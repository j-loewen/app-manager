use crate::SourceKind;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    LargeGrid,
    /// Settings saved with the small tiles view, which is gone, load as this.
    #[serde(alias = "SmallGrid")]
    MediumGrid,
    #[default]
    List,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortMode {
    /// Apps with updates first, then by name.
    #[default]
    UpdatesFirst,
    Name,
    Publisher,
    Source,
    Version,
}

/// Global auto-update behaviour; apps can override it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoUpdate {
    /// Only check when asked.
    Off,
    /// Check on the schedule and show the updates.
    #[default]
    Notify,
    /// Check on the schedule and install updates.
    Install,
}

/// How the apps of one source are updated, unless Edit entry sets
/// something else for an app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceUpdates {
    /// Like the general "Automatic checks" setting.
    #[default]
    General,
    /// Install updates on every scheduled check.
    Automatic,
    /// Only show updates.
    Manual,
}

/// Who a new WinGet install is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallScope {
    /// What the package prefers.
    #[default]
    Any,
    User,
    Machine,
}

/// What a new GitHub app starts with in the install dialog and lists.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GithubDefaults {
    /// Where portable apps get their folder; empty: `%LOCALAPPDATA%\Programs`.
    pub folder: String,
    pub start_menu: bool,
    pub desktop: bool,
    pub include_prereleases: bool,
    pub verify_checksums: bool,
}

impl Default for GithubDefaults {
    fn default() -> Self {
        GithubDefaults {
            folder: String::new(),
            start_menu: true,
            desktop: false,
            include_prereleases: false,
            verify_checksums: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub view_mode: ViewMode,
    pub sort: SortMode,
    pub sort_descending: bool,
    pub check_interval_hours: u32,
    pub auto_update: AutoUpdate,
    /// Optional personal access token: raises the GitHub API limit from 60
    /// to 5000 requests per hour.
    pub github_token: String,
    pub winget_enabled: bool,
    pub scoop_enabled: bool,
    pub chocolatey_enabled: bool,
    pub cargo_enabled: bool,
    pub npm_enabled: bool,
    pub pip_enabled: bool,
    /// GitHub as a source: apps linked to a repo, "Add GitHub app" and
    /// GitHub on the Explore page. Off, the links are kept but not used.
    pub github_enabled: bool,
    /// Show Microsoft Store / MSIX packages (many are part of Windows).
    pub show_msix: bool,
    pub sidebar_collapsed: bool,
    /// Sources turned off in the app filter (Installed and Updates).
    pub hidden_sources: Vec<SourceKind>,
    /// The filter shows apps without an update source.
    pub show_untracked: bool,
    /// The close button hides the window to the tray, so scheduled checks
    /// keep running.
    pub close_to_tray: bool,
    /// Toasts for new updates and automatic installs while the window is
    /// hidden or minimized.
    pub notifications: bool,
    /// The "still running in the tray" toast was shown once.
    pub tray_hint_shown: bool,
    /// Look for new versions of App Manager itself.
    pub self_update_check: bool,
    /// Per source: how its apps are updated (missing: like the general setting).
    pub source_updates: HashMap<SourceKind, SourceUpdates>,
    /// Who new WinGet installs are for.
    pub winget_scope: InstallScope,
    /// Run `scoop update` (Scoop and its buckets) before checking, at most hourly.
    pub scoop_update_buckets: bool,
    /// Chocolatey: offer pre-release versions (`--pre`).
    pub chocolatey_prereleases: bool,
    pub github_defaults: GithubDefaults,
    /// The Autostart page shows what is part of Windows too.
    pub autostart_show_system: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: Theme::System,
            view_mode: ViewMode::List,
            sort: SortMode::UpdatesFirst,
            sort_descending: false,
            check_interval_hours: 6,
            auto_update: AutoUpdate::Notify,
            github_token: String::new(),
            winget_enabled: true,
            scoop_enabled: true,
            chocolatey_enabled: true,
            cargo_enabled: true,
            npm_enabled: true,
            pip_enabled: true,
            github_enabled: true,
            show_msix: false,
            sidebar_collapsed: false,
            hidden_sources: Vec::new(),
            show_untracked: false,
            close_to_tray: true,
            notifications: true,
            tray_hint_shown: false,
            self_update_check: true,
            source_updates: HashMap::new(),
            winget_scope: InstallScope::Any,
            scoop_update_buckets: true,
            chocolatey_prereleases: false,
            github_defaults: GithubDefaults::default(),
            autostart_show_system: false,
        }
    }
}

impl Settings {
    /// How apps of this source are updated; Store apps follow WinGet.
    pub fn source_updates(&self, kind: SourceKind) -> SourceUpdates {
        let kind = if kind == SourceKind::MsStore { SourceKind::WinGet } else { kind };
        self.source_updates.get(&kind).copied().unwrap_or_default()
    }

    /// Whether apps of this source that follow the defaults install their
    /// updates on scheduled checks.
    pub fn auto_install(&self, kind: SourceKind) -> bool {
        match self.source_updates(kind) {
            SourceUpdates::Automatic => true,
            SourceUpdates::Manual => false,
            SourceUpdates::General => self.auto_update == AutoUpdate::Install,
        }
    }

    /// Loads settings; a missing or broken file gives the defaults (a broken
    /// file is kept next to it as `.bak`).
    pub fn load(path: &Path) -> Settings {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Settings::default();
        };
        match toml::from_str(&text) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("settings file is invalid, using defaults: {e}");
                let _ = std::fs::copy(path, path.with_extension("toml.bak"));
                Settings::default()
            }
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_partial_file() {
        let dir = std::env::temp_dir().join(format!("am-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.toml");
        let s = Settings { theme: Theme::Dark, view_mode: ViewMode::MediumGrid, ..Settings::default() };
        s.save(&file).unwrap();
        assert_eq!(Settings::load(&file), s);

        std::fs::write(&file, "theme = \"Light\"\n").unwrap();
        let partial = Settings::load(&file);
        assert_eq!(partial.theme, Theme::Light);
        assert_eq!(partial.check_interval_hours, 6);

        // The removed small tiles view becomes medium tiles, keeping the rest.
        std::fs::write(&file, "theme = \"Dark\"\nview_mode = \"SmallGrid\"\n").unwrap();
        let old = Settings::load(&file);
        assert_eq!((old.theme, old.view_mode), (Theme::Dark, ViewMode::MediumGrid));

        // Per-source options round-trip, and Store apps follow WinGet.
        let mut s = Settings { auto_update: AutoUpdate::Install, ..Settings::default() };
        s.source_updates.insert(SourceKind::Chocolatey, SourceUpdates::Manual);
        s.source_updates.insert(SourceKind::WinGet, SourceUpdates::Automatic);
        s.winget_scope = InstallScope::User;
        s.github_defaults.desktop = true;
        s.hidden_sources = vec![SourceKind::Npm];
        s.save(&file).unwrap();
        let back = Settings::load(&file);
        assert_eq!(back, s);
        assert!(!back.auto_install(SourceKind::Chocolatey));
        assert!(back.auto_install(SourceKind::Pip), "general setting");
        s.auto_update = AutoUpdate::Notify;
        assert!(s.auto_install(SourceKind::MsStore) && !s.auto_install(SourceKind::Pip));

        std::fs::write(&file, "theme = 42").unwrap();
        assert_eq!(Settings::load(&file), Settings::default());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
