//! Moves an app's override into the Edit entry form and back.

use am_core::{
    GithubBinding, InstallMethod, Override, ResolvedApp, SourceBinding, SourceKind, UpdatePolicy, VersionDetection,
};

/// The rows of the dialog's Source list. GitHub comes last, so the list can
/// leave it out while the GitHub source is off.
pub const SOURCE_AUTO: i32 = 0;
pub const SOURCE_NONE: i32 = 1;
pub const SOURCE_WINGET: i32 = 2;
pub const SOURCE_SCOOP: i32 = 3;
pub const SOURCE_CHOCO: i32 = 4;
pub const SOURCE_GITHUB: i32 = 5;

/// The form's fields, independent of Slint.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Form {
    pub name: String,
    pub source_index: i32,
    /// WinGet id, Scoop app or Chocolatey package, depending on the source.
    pub package_id: String,
    pub repo: String,
    pub asset_pattern: String,
    pub method_index: i32,
    pub installer_args: String,
    pub zip_target: String,
    pub zip_keep: String,
    pub prereleases: bool,
    pub verify: bool,
    pub version_index: i32,
    pub version_path: String,
    pub version_regex: String,
    pub policy_index: i32,
    pub hidden: bool,
    pub pin_winget: bool,
}

pub fn detected_text(app: &ResolvedApp) -> String {
    let p = &app.package;
    let source = match p.source {
        SourceKind::WinGet => format!("WinGet matched it to {}", p.source_id),
        SourceKind::MsStore => format!("Microsoft Store package {}", p.source_id),
        SourceKind::GitHub => "added by you".to_string(),
        SourceKind::Local => "no package manager match".to_string(),
        other => format!("{} package {}", other.label(), p.source_id),
    };
    let available = p.available_version.as_deref().map(|v| format!(" (offers {v})")).unwrap_or_default();
    let version = if p.installed_version.is_empty() {
        "unknown version".to_string()
    } else {
        format!("version {}", p.installed_version)
    };
    format!("Found as \"{}\", {version} — {source}{available}.  Id: {}", p.name, p.fingerprint)
}

pub fn form_from(app: &ResolvedApp) -> Form {
    let ov = &app.over;
    let p = &app.package;
    let mut f = Form {
        name: ov.name.clone().unwrap_or_else(|| p.name.clone()),
        package_id: match p.source {
            SourceKind::WinGet | SourceKind::Scoop | SourceKind::Chocolatey => p.source_id.clone(),
            _ => String::new(),
        },
        installer_args: String::new(),
        verify: true,
        hidden: ov.hidden,
        pin_winget: ov.winget_pin.is_some(),
        ..Default::default()
    };
    match &ov.binding {
        SourceBinding::Auto => f.source_index = SOURCE_AUTO,
        SourceBinding::Unlinked => f.source_index = SOURCE_NONE,
        SourceBinding::WinGet { id } => {
            f.source_index = SOURCE_WINGET;
            f.package_id = id.clone();
        }
        SourceBinding::GitHub(b) => {
            f.source_index = SOURCE_GITHUB;
            fill_github(&mut f, b);
        }
        SourceBinding::Scoop { id } => {
            f.source_index = SOURCE_SCOOP;
            f.package_id = id.clone();
        }
        SourceBinding::Chocolatey { id } => {
            f.source_index = SOURCE_CHOCO;
            f.package_id = id.clone();
        }
    }
    match &ov.version_detection {
        VersionDetection::Auto => f.version_index = 0,
        VersionDetection::LastInstalled => f.version_index = 1,
        VersionDetection::FileVersion { path } => {
            f.version_index = 2;
            f.version_path = path.clone();
        }
        VersionDetection::Command { command, regex } => {
            f.version_index = 3;
            f.version_path = command.clone();
            f.version_regex = regex.clone();
        }
    }
    f.policy_index = match ov.policy {
        UpdatePolicy::Inherit => 0,
        UpdatePolicy::Manual => 1,
        UpdatePolicy::Auto => 2,
        UpdatePolicy::Ignore => 3,
    };
    f
}

fn fill_github(f: &mut Form, b: &GithubBinding) {
    f.repo = b.repo.clone();
    f.asset_pattern = b.asset_pattern.clone();
    f.prereleases = b.include_prereleases;
    f.verify = b.verify_checksums;
    match &b.method {
        InstallMethod::Exe { args } => {
            f.method_index = 0;
            f.installer_args = args.clone();
        }
        InstallMethod::Msi { args } => {
            f.method_index = 1;
            f.installer_args = args.clone();
        }
        InstallMethod::Msix => f.method_index = 2,
        InstallMethod::Zip { target_dir, keep } => {
            f.method_index = 3;
            f.zip_target = target_dir.clone();
            f.zip_keep = keep.join(", ");
        }
        InstallMethod::Portable { target_dir, .. } => {
            f.method_index = 4;
            f.zip_target = target_dir.clone();
        }
    }
}

/// A fresh form for "Add GitHub app".
pub fn new_github_form() -> Form {
    Form { source_index: SOURCE_GITHUB, verify: true, version_index: 1, ..Default::default() }
}

/// Builds the override from the form, keeping what the form does not show
/// (skipped version, last installed version). `original_name` is the
/// scanned name: the same name is not stored as an override.
pub fn override_from(
    form: &Form,
    base: &Override,
    original_name: &str,
    pin_id: Option<&str>,
) -> Result<Override, String> {
    let binding = match form.source_index {
        SOURCE_NONE => SourceBinding::Unlinked,
        SOURCE_WINGET | SOURCE_SCOOP | SOURCE_CHOCO => {
            let id = form.package_id.trim().to_string();
            match (form.source_index, id.is_empty()) {
                (SOURCE_WINGET, true) => return Err("Enter the WinGet package id (for example Git.Git).".into()),
                (SOURCE_SCOOP, true) => return Err("Enter the Scoop app name (for example 7zip).".into()),
                (_, true) => return Err("Enter the Chocolatey package id (for example googlechrome).".into()),
                (SOURCE_WINGET, false) => SourceBinding::WinGet { id },
                (SOURCE_SCOOP, false) => SourceBinding::Scoop { id },
                _ => SourceBinding::Chocolatey { id },
            }
        }
        SOURCE_GITHUB => {
            let method = match form.method_index {
                1 => InstallMethod::Msi { args: form.installer_args.trim().to_string() },
                2 => InstallMethod::Msix,
                3 | 4 if form.zip_target.trim().is_empty() => {
                    return Err("Choose the folder the portable app is installed in.".into());
                }
                4 => InstallMethod::Portable {
                    target_dir: form.zip_target.trim().to_string(),
                    exe: match &base.binding {
                        SourceBinding::GitHub(GithubBinding {
                            method: InstallMethod::Portable { exe, .. }, ..
                        }) => exe.clone(),
                        _ => String::new(),
                    },
                },
                3 => InstallMethod::Zip {
                    target_dir: form.zip_target.trim().to_string(),
                    keep: form
                        .zip_keep
                        .split([',', ';'])
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect(),
                },
                _ => InstallMethod::Exe { args: form.installer_args.trim().to_string() },
            };
            let binding = GithubBinding {
                repo: form.repo.trim().to_string(),
                asset_pattern: form.asset_pattern.trim().to_string(),
                method,
                include_prereleases: form.prereleases,
                verify_checksums: form.verify,
                // Set by the install flow, not shown in this form.
                ..match &base.binding {
                    SourceBinding::GitHub(old) => GithubBinding {
                        install_dir: old.install_dir.clone(),
                        portable: old.portable.clone(),
                        ..Default::default()
                    },
                    _ => GithubBinding::default(),
                }
            };
            let Some((owner, repo)) = binding.owner_repo() else {
                return Err("Enter the repository as owner/repo.".into());
            };
            let binding = GithubBinding { repo: format!("{owner}/{repo}"), ..binding };
            if let Err(e) = am_sources::github::pattern_matcher(&binding.asset_pattern) {
                return Err(format!("The asset pattern is not valid: {e}"));
            }
            SourceBinding::GitHub(binding)
        }
        _ => SourceBinding::Auto,
    };
    let version_detection = match form.version_index {
        1 => VersionDetection::LastInstalled,
        2 if form.version_path.trim().is_empty() => {
            return Err("Choose the executable to read the version from.".into());
        }
        2 => VersionDetection::FileVersion { path: form.version_path.trim().to_string() },
        3 if form.version_path.trim().is_empty() => return Err("Enter the command that prints the version.".into()),
        3 => {
            let regex = form.version_regex.trim().to_string();
            if !regex.is_empty()
                && let Err(e) = regex::Regex::new(&regex)
            {
                return Err(format!("The version regex is not valid: {e}"));
            }
            VersionDetection::Command { command: form.version_path.trim().to_string(), regex }
        }
        _ => VersionDetection::Auto,
    };
    let policy = match form.policy_index {
        1 => UpdatePolicy::Manual,
        2 => UpdatePolicy::Auto,
        3 => UpdatePolicy::Ignore,
        _ => UpdatePolicy::Inherit,
    };
    let name = form.name.trim();
    let pin = (form.pin_winget && binding != SourceBinding::Auto).then(|| pin_id.map(String::from)).flatten();
    Ok(Override {
        name: (!name.is_empty() && name != original_name).then(|| name.to_string()),
        binding,
        version_detection,
        policy,
        skipped_version: base.skipped_version.clone(),
        hidden: form.hidden,
        last_installed_version: base.last_installed_version.clone(),
        winget_pin: pin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::Package;
    use am_core::identity::resolve;

    fn magpie(ov: Override) -> ResolvedApp {
        let p = Package {
            fingerprint: "arp:user:Magpie".into(),
            name: "Magpie".into(),
            installed_version: "0.6.0".into(),
            available_version: Some("0.6.18".into()),
            source: SourceKind::WinGet,
            source_id: "newdee.Magpie".into(),
            ..Default::default()
        };
        resolve(&p, &ov, None, None, false)
    }

    #[test]
    fn magpie_fix_through_the_form() {
        let app = magpie(Override::default());
        let mut form = form_from(&app);
        assert_eq!(form.source_index, 0);
        assert_eq!(form.package_id, "newdee.Magpie");
        assert!(detected_text(&app).contains("newdee.Magpie"));

        form.source_index = SOURCE_GITHUB;
        form.repo = "https://github.com/j-loewen/magpie".into();
        form.asset_pattern = "magpie-*-setup.exe".into();
        form.pin_winget = true;
        let ov = override_from(&form, &app.over, "Magpie", Some("newdee.Magpie")).unwrap();
        let SourceBinding::GitHub(b) = &ov.binding else { panic!("expected GitHub") };
        assert_eq!(b.repo, "j-loewen/magpie");
        assert_eq!(b.method, InstallMethod::Exe { args: String::new() });
        assert_eq!(ov.name, None, "unchanged name is not an override");
        assert_eq!(ov.winget_pin.as_deref(), Some("newdee.Magpie"));

        // And back into the form.
        let again = form_from(&magpie(ov.clone()));
        assert_eq!(again.source_index, SOURCE_GITHUB);
        assert_eq!(again.repo, "j-loewen/magpie");
        assert!(again.pin_winget);
    }

    #[test]
    fn validation() {
        let base = Override::default();
        let mut f = new_github_form();
        assert!(override_from(&f, &base, "", None).is_err(), "repo missing");
        f.repo = "a/b".into();
        f.asset_pattern = "re:(".into();
        assert!(override_from(&f, &base, "", None).is_err(), "bad regex");
        f.asset_pattern = String::new();
        f.method_index = 3;
        assert!(override_from(&f, &base, "", None).is_err(), "zip without folder");
        f.zip_target = "C:/Tools/B".into();
        f.zip_keep = "config/*; *.ini".into();
        let ov = override_from(&f, &base, "", None).unwrap();
        assert_eq!(ov.version_detection, VersionDetection::LastInstalled);
        let SourceBinding::GitHub(b) = ov.binding else { panic!() };
        assert_eq!(
            b.method,
            InstallMethod::Zip { target_dir: "C:/Tools/B".into(), keep: vec!["config/*".into(), "*.ini".into()] }
        );

        let f = Form { source_index: SOURCE_WINGET, ..Default::default() };
        assert!(override_from(&f, &base, "", None).is_err(), "winget id missing");
        let f = Form { version_index: 2, ..Default::default() };
        assert!(override_from(&f, &base, "", None).is_err(), "exe missing");
    }

    #[test]
    fn scoop_and_chocolatey_bindings() {
        let base = Override::default();
        for (index, expected) in [
            (SOURCE_SCOOP, SourceBinding::Scoop { id: "7zip".into() }),
            (SOURCE_CHOCO, SourceBinding::Chocolatey { id: "7zip".into() }),
        ] {
            let f = Form { source_index: index, package_id: " 7zip ".into(), ..Default::default() };
            let ov = override_from(&f, &base, "", None).unwrap();
            assert_eq!(ov.binding, expected);
            let again = form_from(&magpie(ov));
            assert_eq!((again.source_index, again.package_id.as_str()), (index, "7zip"));
            let empty = Form { source_index: index, ..Default::default() };
            assert!(override_from(&empty, &base, "", None).is_err(), "id missing for index {index}");
        }
    }

    #[test]
    fn keeps_hidden_state() {
        let base = Override {
            skipped_version: Some("2".into()),
            last_installed_version: Some("1".into()),
            ..Default::default()
        };
        let f = Form { name: "Renamed".into(), policy_index: 3, ..Default::default() };
        let ov = override_from(&f, &base, "Orig", Some("X.Y")).unwrap();
        assert_eq!(ov.name.as_deref(), Some("Renamed"));
        assert_eq!(ov.policy, UpdatePolicy::Ignore);
        assert_eq!(ov.skipped_version.as_deref(), Some("2"));
        assert_eq!(ov.last_installed_version.as_deref(), Some("1"));
        assert_eq!(ov.winget_pin, None, "no pin for automatic source");
    }
}
