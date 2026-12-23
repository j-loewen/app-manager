//! Start menu and Desktop shortcuts for portable apps App Manager installs.

use std::path::{Path, PathBuf};

/// Where a shortcut goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The user's Start menu (`…\Start Menu\Programs`).
    StartMenu,
    Desktop,
    /// What starts with Windows, for the user and for all users.
    Startup,
    CommonStartup,
}

/// The `.lnk` file for an app named `name` in `place`.
pub fn link_path(place: Place, name: &str) -> anyhow::Result<PathBuf> {
    Ok(folder(place)?.join(format!("{}.lnk", crate::asset_pick::safe_file_name(name))))
}

#[cfg(windows)]
pub(crate) fn folder(place: Place) -> anyhow::Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_CommonStartup, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_Startup, KF_FLAG_DEFAULT,
        SHGetKnownFolderPath,
    };
    let id = match place {
        Place::StartMenu => &FOLDERID_Programs,
        Place::Desktop => &FOLDERID_Desktop,
        Place::Startup => &FOLDERID_Startup,
        Place::CommonStartup => &FOLDERID_CommonStartup,
    };
    // SAFETY: the returned string is read once and freed with CoTaskMemFree.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0 as *const _));
        Ok(PathBuf::from(text?))
    }
}

#[cfg(not(windows))]
fn folder(_place: Place) -> anyhow::Result<PathBuf> {
    anyhow::bail!("shortcuts are only created on Windows")
}

/// Creates (or replaces) a shortcut at `link` that starts `target` in its
/// own folder. Blocking: call it off the async runtime.
pub fn create(link: &Path, target: &Path, description: &str) -> anyhow::Result<()> {
    create_with(link, target, "", description)
}

/// Where a shortcut leads: its target (empty for Store apps and shell
/// folders) and arguments. Does not search for a moved target.
#[cfg(windows)]
pub fn read(link: &Path) -> anyhow::Result<(PathBuf, String)> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
        STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};
    let text = |buf: &[u16]| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]);
    // SAFETY: as in `create_with`; the buffers' lengths go with them.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> windows::core::Result<(PathBuf, String)> {
            let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell_link.cast::<IPersistFile>()?.Load(&HSTRING::from(link.as_os_str()), STGM_READ)?;
            let (mut path, mut args) = ([0u16; 1024], [0u16; 4096]);
            shell_link.GetPath(&mut path, std::ptr::null_mut(), 0)?;
            shell_link.GetArguments(&mut args)?;
            Ok((PathBuf::from(text(&path)), text(&args)))
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        Ok(result?)
    }
}

/// [`create`] with arguments for the target.
#[cfg(windows)]
pub fn create_with(link: &Path, target: &Path, args: &str, description: &str) -> anyhow::Result<()> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};

    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // SAFETY: COM is initialised for this thread for the duration of the
    // call and released again only if this call initialised it.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> windows::core::Result<()> {
            let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell_link.SetPath(&HSTRING::from(target.as_os_str()))?;
            if let Some(dir) = target.parent() {
                shell_link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
            }
            if !args.is_empty() {
                shell_link.SetArguments(&HSTRING::from(args))?;
            }
            shell_link.SetDescription(&HSTRING::from(description))?;
            shell_link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
            let file: IPersistFile = shell_link.cast()?;
            file.Save(&HSTRING::from(link.as_os_str()), true)
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        result?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn create_with(_link: &Path, _target: &Path, _args: &str, _description: &str) -> anyhow::Result<()> {
    anyhow::bail!("shortcuts are only created on Windows")
}

/// Deletes a shortcut; a missing file is fine.
pub fn remove(link: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(link) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn creates_a_working_shortcut() {
        let dir = std::env::temp_dir().join(format!("am-lnk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("Notepad test.lnk");
        let target = PathBuf::from(r"C:\Windows\System32\notepad.exe");
        create(&link, &target, "test").unwrap();
        // The icon code's own .lnk parser reads the icon (the target) back.
        let (icon, index) = crate::icons::shortcut_icon(&std::fs::read(&link).unwrap()).unwrap();
        // Windows may store it as %SystemRoot%\…, which the icon code expands.
        assert!(icon.to_string_lossy().to_lowercase().ends_with(r"system32\notepad.exe"), "{}", icon.display());
        assert_eq!(index, 0);
        remove(&link).unwrap();
        remove(&link).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn known_folders() {
        let start = link_path(Place::StartMenu, "A/B").unwrap();
        assert!(start.ends_with(r"Start Menu\Programs\A_B.lnk"), "{}", start.display());
        assert!(link_path(Place::Desktop, "X").unwrap().ends_with("X.lnk"));
    }
}
