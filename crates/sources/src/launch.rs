//! Starting apps from their entry. A Store (MSIX) app starts by its app ID,
//! like the Start menu does; other apps through their Start menu shortcut,
//! else their program. Programs must be windowed: command-line tools
//! (cargo, npm, pip, most Scoop apps) are not started.

use crate::icons::{self, Msix, Shortcuts};
use am_core::{Package, SourceKind};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// What starts an app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A packaged app by its app ID, `Family!AppId`.
    Packaged(String),
    /// A Start menu shortcut.
    Shortcut(PathBuf),
    /// A windowed program.
    Program(PathBuf),
}

/// The start targets of `packages`, by fingerprint; apps without one are
/// left out.
pub fn targets(packages: &[Package], msix: &Msix, shortcuts: &Shortcuts) -> HashMap<String, Target> {
    packages.iter().filter_map(|p| Some((p.fingerprint.clone(), target_for(p, msix, shortcuts)?))).collect()
}

/// What starts the app, if anything.
pub fn target_for(pkg: &Package, msix: &Msix, shortcuts: &Shortcuts) -> Option<Target> {
    // Command-line tools only.
    if matches!(pkg.source, SourceKind::Cargo | SourceKind::Npm | SourceKind::Pip) {
        return None;
    }
    if let Some((family, root)) = msix.package_for(pkg)
        && let Some(id) = std::fs::read_to_string(root.join("AppxManifest.xml")).ok().and_then(|m| app_id(&m))
    {
        return Some(Target::Packaged(format!("{family}!{id}")));
    }
    if let Some(lnk) = shortcuts.for_app(&pkg.name) {
        return Some(Target::Shortcut(lnk.clone()));
    }
    program(pkg).map(Target::Program)
}

/// The first app of an MSIX manifest that shows in the Start menu.
fn app_id(manifest: &str) -> Option<String> {
    let id = regex::Regex::new(r#"\bId="([^"]+)""#).ok()?;
    let mut rest = manifest;
    while let Some(start) = rest.find("<Application ") {
        let app = &rest[start..];
        let end = app.find("</Application>").unwrap_or(app.len());
        let (block, after) = app.split_at(end);
        let head = &block[..block.find('>').unwrap_or(block.len())];
        if !block.contains(r#"AppListEntry="none""#)
            && let Some(c) = id.captures(head)
        {
            return Some(c[1].to_string());
        }
        rest = after;
    }
    None
}

/// The app's program: the one its registry icon names, inside its install
/// folder when that is known; else the program in the install folder.
fn program(pkg: &Package) -> Option<PathBuf> {
    let expand = |p: &PathBuf| PathBuf::from(icons::expand_env(&p.to_string_lossy()));
    let dir = pkg.install_location.as_ref().map(expand).filter(|d| d.is_dir());
    let inside = |p: &Path| dir.as_ref().is_none_or(|d| lower(p).starts_with(&lower(d)));
    let from_icon = pkg
        .icon_path
        .as_ref()
        .map(expand)
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && p.is_file())
        .filter(|p| inside(p) && starts_app(p));
    from_icon.or_else(|| icons::guess_exe(dir.as_ref()?, &pkg.name).filter(|p| starts_app(p)))
}

fn lower(p: &Path) -> String {
    p.to_string_lossy().to_lowercase().replace('/', "\\")
}

/// A windowed program that is the app itself: not a setup, uninstaller or
/// redistributable, nor part of Windows or an installer cache.
fn starts_app(exe: &Path) -> bool {
    let stem = exe.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    if icons::is_helper(&stem) || ["setup", "install", "redist", "unins"].iter().any(|w| stem.contains(w)) {
        return false;
    }
    let path = lower(exe);
    if ["\\package cache\\", "\\windows\\installer\\"].iter().any(|w| path.contains(w)) {
        return false;
    }
    if let Some(windir) = std::env::var_os("WINDIR").map(|w| lower(Path::new(&w)) + "\\")
        && path.starts_with(&windir)
    {
        return false;
    }
    let mut head = vec![0; 4096];
    let n = std::fs::File::open(exe).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
    is_windowed(&head[..n])
}

/// Whether a program's header (its first bytes) marks it as windowed
/// (`IMAGE_SUBSYSTEM_WINDOWS_GUI`) rather than a console program.
pub fn is_windowed(head: &[u8]) -> bool {
    if head.get(..2) != Some(b"MZ") {
        return false;
    }
    let Some(pe) = head.get(0x3C..0x40).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) else {
        return false;
    };
    if head.get(pe..pe + 4) != Some(b"PE\0\0") {
        return false;
    }
    // The optional header follows the 20-byte file header; its subsystem
    // field sits at offset 68 in both PE32 and PE32+.
    let at = pe + 4 + 20 + 68;
    head.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]])) == Some(2)
}

/// Starts the app, as a double-click in Explorer or the Start menu would.
#[cfg(windows)]
pub fn start(target: &Target) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (file, params, dir) = match target {
        Target::Packaged(id) => {
            (wide("explorer.exe".as_ref()), Some(wide(format!("shell:AppsFolder\\{id}").as_ref())), None)
        }
        Target::Shortcut(lnk) => (wide(lnk.as_os_str()), None, None),
        Target::Program(exe) => (wide(exe.as_os_str()), None, exe.parent().map(|d| wide(d.as_os_str()))),
    };
    let _com = icons::com::Apartment::enter();
    let open = wide("open".as_ref());
    let ptr = |w: &Option<Vec<u16>>| w.as_ref().map_or(std::ptr::null(), |w| w.as_ptr());
    // SAFETY: every string is NUL-terminated and outlives the call.
    let result = unsafe {
        ShellExecuteW(std::ptr::null_mut(), open.as_ptr(), file.as_ptr(), ptr(&params), ptr(&dir), SW_SHOWNORMAL)
    };
    // Values above 32 mean success.
    if result as isize > 32 { Ok(()) } else { Err(std::io::Error::last_os_error().into()) }
}

#[cfg(not(windows))]
pub fn start(target: &Target) -> anyhow::Result<()> {
    match target {
        Target::Program(exe) => {
            std::process::Command::new(exe).spawn()?;
            Ok(())
        }
        _ => anyhow::bail!("only programs can be started here"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("am-launch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A minimal program header with the given subsystem.
    fn exe_header(subsystem: u16) -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        let at = 0x80 + 4 + 20 + 68;
        b[at..at + 2].copy_from_slice(&subsystem.to_le_bytes());
        b
    }

    fn pkg(name: &str, source: SourceKind, dir: Option<&Path>) -> Package {
        Package {
            fingerprint: format!("arp:{name}"),
            name: name.into(),
            source,
            install_location: dir.map(Path::to_path_buf),
            ..Default::default()
        }
    }

    #[test]
    fn windowed_and_console_programs() {
        assert!(is_windowed(&exe_header(2)));
        assert!(!is_windowed(&exe_header(3)), "console");
        assert!(!is_windowed(b"MZ"), "too short");
        assert!(!is_windowed(&[0u8; 0x200]), "not a program");
    }

    #[test]
    fn store_app_ids() {
        let manifest = r#"<Package><Applications>
            <Application Id="Helper" Executable="h.exe"><uap:VisualElements AppListEntry="none" /></Application>
            <Application Id="App" Executable="app.exe"><uap:VisualElements DisplayName="X" /></Application>
        </Applications></Package>"#;
        assert_eq!(app_id(manifest).as_deref(), Some("App"));
        assert_eq!(app_id("<Package><Applications></Applications></Package>"), None, "frameworks have none");

        let root = temp_dir("msix");
        std::fs::write(root.join("AppxManifest.xml"), manifest).unwrap();
        let mut msix = Msix::default();
        msix.add("Vendor.Tool_1.2.3.0_x64__abc123", root, None);
        let store =
            Package { fingerprint: "msix:Vendor.Tool_abc123".into(), name: "Tool".into(), ..Default::default() };
        assert_eq!(
            target_for(&store, &msix, &Shortcuts::default()),
            Some(Target::Packaged("Vendor.Tool_abc123!App".into()))
        );
    }

    #[test]
    fn shortcuts_then_windowed_programs() {
        let dir = temp_dir("programs");
        std::fs::write(dir.join("Tool.exe"), exe_header(2)).unwrap();
        std::fs::write(dir.join("unins000.exe"), exe_header(2)).unwrap();
        let (msix, none) = (Msix::default(), Shortcuts::default());
        let app = pkg("Tool", SourceKind::WinGet, Some(&dir));
        assert_eq!(target_for(&app, &msix, &none), Some(Target::Program(dir.join("Tool.exe"))));

        // The registry icon names an uninstaller: the folder's program instead.
        let with_icon = Package { icon_path: Some(dir.join("unins000.exe")), ..app.clone() };
        assert_eq!(target_for(&with_icon, &msix, &none), Some(Target::Program(dir.join("Tool.exe"))));

        // A Start menu shortcut comes first.
        let menu = temp_dir("menu");
        std::fs::write(menu.join("Tool.lnk"), b"").unwrap();
        let shortcuts = Shortcuts::scan(std::slice::from_ref(&menu));
        assert_eq!(target_for(&app, &msix, &shortcuts), Some(Target::Shortcut(menu.join("Tool.lnk"))));

        // Console tools and command-line sources start nothing.
        let cli = temp_dir("cli");
        std::fs::write(cli.join("fd.exe"), exe_header(3)).unwrap();
        assert_eq!(target_for(&pkg("fd", SourceKind::Scoop, Some(&cli)), &msix, &none), None);
        assert_eq!(target_for(&pkg("Tool", SourceKind::Npm, Some(&dir)), &msix, &shortcuts), None);
    }
}
