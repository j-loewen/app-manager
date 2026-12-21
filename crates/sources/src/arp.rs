//! Installed programs from the Windows registry ("Add/Remove Programs").
//! Fingerprints use the same scopes as WinGet's `ARP\…` ids.

use am_core::{Package, SourceKind};
use std::path::PathBuf;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";

/// Removes quotes and a trailing `,<icon index>` from a registry path value.
fn clean_path(value: &str) -> Option<PathBuf> {
    icon_location(value).map(|(path, _)| path)
}

/// `"C:\App\app.exe",-101` → the path and the icon index (0 when absent).
pub fn icon_location(value: &str) -> Option<(PathBuf, i32)> {
    let v = value.trim();
    let (v, index) = match v.rsplit_once(',') {
        Some((path, index))
            if !index.trim().is_empty() && index.trim().trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) =>
        {
            (path, index.trim().parse().unwrap_or(0))
        }
        _ => (v, 0),
    };
    let v = v.trim().trim_matches('"').trim();
    (!v.is_empty()).then(|| (PathBuf::from(v), index))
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
        let icon = s("DisplayIcon").and_then(|v| icon_location(&v)).or_else(|| msi_product_icon(&key_name, scope));
        out.push(Package {
            fingerprint: format!("arp:{scope}:{key_name}"),
            name,
            publisher: s("Publisher").unwrap_or_default(),
            installed_version: s("DisplayVersion").unwrap_or_default(),
            available_version: None,
            source: SourceKind::Local,
            source_id: String::new(),
            install_location: s("InstallLocation").and_then(|v| clean_path(&v)),
            icon_path: icon.as_ref().map(|(path, _)| path.clone()),
            icon_index: icon.map_or(0, |(_, index)| index),
            uninstall_command: s("UninstallString"),
            quiet_uninstall_command: s("QuietUninstallString"),
            owns: Vec::new(),
        });
    }
}

/// Windows Installer's packed form of a product code: each of the first
/// three groups reversed, then each byte's two hex digits swapped.
/// `{8719657C-5C5F-431B-897D-CD40BCA066F0}` → `C7569178F5C5B13498D7DC04CB0A660F`.
pub fn packed_guid(code: &str) -> Option<String> {
    let hex: String = code.trim().trim_start_matches('{').trim_end_matches('}').replace('-', "").to_uppercase();
    if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let rev = |s: &str| s.chars().rev().collect::<String>();
    let mut out = rev(&hex[0..8]) + &rev(&hex[8..12]) + &rev(&hex[12..16]);
    for pair in hex.as_bytes()[16..].chunks(2) {
        out.push(pair[1] as char);
        out.push(pair[0] as char);
    }
    Some(out)
}

/// The icon an MSI product registered (`ProductIcon`), for entries without
/// `DisplayIcon`.
fn msi_product_icon(key_name: &str, scope: &str) -> Option<(PathBuf, i32)> {
    let packed = packed_guid(key_name)?;
    let (hive, path) = if scope == "user" {
        (HKEY_CURRENT_USER, format!(r"Software\Microsoft\Installer\Products\{packed}"))
    } else {
        (HKEY_LOCAL_MACHINE, format!(r"SOFTWARE\Classes\Installer\Products\{packed}"))
    };
    let value: String = RegKey::predef(hive).open_subkey(path).ok()?.get_value("ProductIcon").ok()?;
    icon_location(&value)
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
        assert_eq!(icon_location(r"C:\a,b\x.exe,-101"), Some((PathBuf::from(r"C:\a,b\x.exe"), -101)));
        assert_eq!(icon_location(r#""C:\App\app.exe",2"#), Some((PathBuf::from(r"C:\App\app.exe"), 2)));
        assert_eq!(icon_location(r"C:\App\app.ico"), Some((PathBuf::from(r"C:\App\app.ico"), 0)));
    }

    #[test]
    fn packed_product_codes() {
        assert_eq!(
            packed_guid("{8719657C-5C5F-431B-897D-CD40BCA066F0}").as_deref(),
            Some("C7569178F5C5B13498D7DC04CB0A660F")
        );
        assert_eq!(packed_guid("Magpie"), None);
    }

    #[test]
    fn scan_finds_something() {
        // Every Windows machine has at least one registered program.
        assert!(!scan().is_empty());
    }
}
