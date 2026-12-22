//! Registers portable apps App Manager installed under Windows "Installed
//! apps" (the per-user Uninstall key), so they can be found and removed
//! like any other program. The key also gives the app its identity: the
//! registry scan lists it as `arp:user:<key>`, the fingerprint its GitHub
//! binding is stored under.

use std::path::Path;

/// The prefix of the Uninstall keys App Manager writes.
pub const KEY_PREFIX: &str = "AppManager.GitHub.";

/// The Uninstall key name for a GitHub repo.
pub fn key_name(owner: &str, repo: &str) -> String {
    format!("{KEY_PREFIX}{owner}.{repo}")
}

/// The fingerprint the registry scan gives the app registered for a repo.
pub fn fingerprint(owner: &str, repo: &str) -> String {
    format!("arp:user:{}", key_name(owner, repo))
}

/// Whether a fingerprint belongs to an app App Manager registered.
pub fn is_registered(fingerprint: &str) -> bool {
    fingerprint.strip_prefix("arp:user:").is_some_and(|k| k.starts_with(KEY_PREFIX))
}

/// What Windows shows for a registered app.
#[derive(Clone, Debug, Default)]
pub struct Registration {
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub exe: Option<std::path::PathBuf>,
    pub location: std::path::PathBuf,
    pub url: String,
}

/// The command Windows runs to uninstall: App Manager removes the app.
pub fn uninstall_command(app_manager: &Path, fingerprint: &str) -> String {
    format!("\"{}\" --uninstall {fingerprint}", app_manager.display())
}

/// The path of App Manager to put in uninstall commands. An MSIX copy runs
/// from a versioned WindowsApps folder that changes with every update, so
/// it is called through its stable app execution alias instead.
pub fn app_manager_path() -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    if exe.to_string_lossy().to_lowercase().contains("\\windowsapps\\")
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        return Ok(Path::new(&local).join(r"Microsoft\WindowsApps\app-manager.exe"));
    }
    Ok(exe)
}

#[cfg(windows)]
const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

/// Writes (or rewrites) the Uninstall key of `fingerprint`'s app.
#[cfg(windows)]
pub fn register(fingerprint: &str, reg: &Registration) -> anyhow::Result<()> {
    use anyhow::Context;
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let key = fingerprint.strip_prefix("arp:user:").context("not a per-user registry fingerprint")?;
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(format!(r"{UNINSTALL}\{key}"))?;
    k.set_value("DisplayName", &reg.name)?;
    k.set_value("DisplayVersion", &reg.version)?;
    k.set_value("Publisher", &reg.publisher)?;
    k.set_value("InstallLocation", &reg.location.display().to_string())?;
    if let Some(exe) = &reg.exe {
        k.set_value("DisplayIcon", &exe.display().to_string())?;
    }
    if !reg.url.is_empty() {
        k.set_value("URLInfoAbout", &reg.url)?;
    }
    let command = uninstall_command(&app_manager_path()?, fingerprint);
    k.set_value("UninstallString", &command)?;
    k.set_value("QuietUninstallString", &command)?;
    k.set_value("NoModify", &1u32)?;
    k.set_value("NoRepair", &1u32)?;
    k.set_value("InstallDate", &chrono::Local::now().format("%Y%m%d").to_string())?;
    let size_kb = u32::try_from(dir_size(&reg.location) / 1024).unwrap_or(u32::MAX);
    k.set_value("EstimatedSize", &size_kb)?;
    Ok(())
}

/// Records a new version after an update.
#[cfg(windows)]
pub fn set_version(fingerprint: &str, version: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use winreg::{RegKey, enums::*};
    let key = fingerprint.strip_prefix("arp:user:").context("not a per-user registry fingerprint")?;
    let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(format!(r"{UNINSTALL}\{key}"), KEY_SET_VALUE)?;
    k.set_value("DisplayVersion", &version)?;
    Ok(())
}

/// Removes the Uninstall key; a missing key is fine.
#[cfg(windows)]
pub fn unregister(fingerprint: &str) -> anyhow::Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let Some(key) = fingerprint.strip_prefix("arp:user:") else { return Ok(()) };
    match RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(format!(r"{UNINSTALL}\{key}")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => Ok(r?),
    }
}

#[cfg(not(windows))]
pub fn register(_fingerprint: &str, _reg: &Registration) -> anyhow::Result<()> {
    anyhow::bail!("registering apps is only supported on Windows")
}

#[cfg(not(windows))]
pub fn set_version(_fingerprint: &str, _version: &str) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn unregister(_fingerprint: &str) -> anyhow::Result<()> {
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(_) => e.metadata().map(|m| m.len()).unwrap_or(0),
            Err(_) => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_fingerprints() {
        assert_eq!(key_name("j-loewen", "magpie"), "AppManager.GitHub.j-loewen.magpie");
        let fp = fingerprint("j-loewen", "magpie");
        assert_eq!(fp, "arp:user:AppManager.GitHub.j-loewen.magpie");
        assert!(is_registered(&fp));
        assert!(!is_registered("arp:user:Notepad++"));
        assert!(!is_registered("arp:machine64:AppManager.GitHub.x.y"));
        assert_eq!(
            uninstall_command(Path::new(r"C:\Apps\app-manager.exe"), &fp),
            r#""C:\Apps\app-manager.exe" --uninstall arp:user:AppManager.GitHub.j-loewen.magpie"#
        );
    }

    #[cfg(windows)]
    #[test]
    fn register_update_and_remove() {
        let fp = fingerprint("am-test", &format!("register-{}", std::process::id()));
        let dir = std::env::temp_dir();
        let reg = Registration {
            name: "Test".into(),
            version: "1.0".into(),
            publisher: "am-test".into(),
            exe: None,
            location: dir.join("am-register-missing"),
            url: String::new(),
        };
        register(&fp, &reg).unwrap();
        set_version(&fp, "1.1").unwrap();
        let found = crate::arp::scan().into_iter().find(|p| p.fingerprint == fp).expect("the scan lists it");
        assert_eq!(found.installed_version, "1.1");
        assert!(found.uninstall_command.unwrap().contains("--uninstall arp:user:AppManager.GitHub.am-test."));
        unregister(&fp).unwrap();
        unregister(&fp).unwrap();
        assert!(!crate::arp::scan().iter().any(|p| p.fingerprint == fp));
    }
}
