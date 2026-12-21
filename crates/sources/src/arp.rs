//! Installed programs from the Windows registry ("Add/Remove Programs").
//! Fingerprints use the same scopes as WinGet's `ARP\…` ids.

use am_core::{Package, SourceKind};
use std::path::PathBuf;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

/// Removes quotes and a trailing `,<icon index>` from a registry path value.
fn clean_path(value: &str) -> Option<PathBuf> {
    let v = value.trim();
    let v = match v.rsplit_once(',') {
        Some((path, index)) if index.trim().trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) => path,
        _ => v,
    };
    let v = v.trim().trim_matches('"').trim();
    (!v.is_empty()).then(|| PathBuf::from(v))
}

fn scan_hive(hive: &RegKey, flags: u32, scope: &str, out: &mut Vec<Package>) {
    let Ok(root) = hive.open_subkey_with_flags(UNINSTALL, KEY_READ | flags) else {
        return;
    };
    for key_name in root.enum_keys().flatten() {
        let Ok(key) = root.open_subkey_with_flags(&key_name, KEY_READ | flags) else {
            continue;
        };
        let s =
            |name: &str| key.get_value::<String, _>(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let Some(name) = s("DisplayName") else { continue };
        // Hidden components, updates and patches are not apps.
        if key.get_value::<u32, _>("SystemComponent").unwrap_or(0) == 1
            || s("ParentKeyName").is_some()
            || matches!(s("ReleaseType").as_deref(), Some("Update" | "Hotfix" | "Security Update"))
        {
            continue;
        }
        out.push(Package {
            fingerprint: format!("arp:{scope}:{key_name}"),
            name,
            publisher: s("Publisher").unwrap_or_default(),
            installed_version: s("DisplayVersion").unwrap_or_default(),
            available_version: None,
            source: SourceKind::Local,
            source_id: String::new(),
            install_location: s("InstallLocation").and_then(|v| clean_path(&v)),
            icon_path: s("DisplayIcon").and_then(|v| clean_path(&v)),
            uninstall_command: s("UninstallString"),
            quiet_uninstall_command: s("QuietUninstallString"),
            owns: Vec::new(),
        });
    }
}

/// All apps listed in the machine (64- and 32-bit views) and user hives.
pub fn scan() -> Vec<Package> {
    let mut out = Vec::new();
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    scan_hive(&hklm, KEY_WOW64_64KEY, "machine64", &mut out);
    scan_hive(&hklm, KEY_WOW64_32KEY, "machine32", &mut out);
    scan_hive(&RegKey::predef(HKEY_CURRENT_USER), 0, "user", &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_paths() {
        assert_eq!(clean_path(r#""C:\App\app.exe",0"#), Some(PathBuf::from(r"C:\App\app.exe")));
        assert_eq!(
            clean_path(r#""C:\Users\x\AppData\Local\Magpie""#),
            Some(PathBuf::from(r"C:\Users\x\AppData\Local\Magpie"))
        );
        assert_eq!(clean_path(r"C:\a,b\x.exe,-101"), Some(PathBuf::from(r"C:\a,b\x.exe")));
        assert_eq!(clean_path("  "), None);
    }

    #[test]
    fn scan_finds_something() {
        // Every Windows machine has at least one registered program.
        assert!(!scan().is_empty());
    }
}
