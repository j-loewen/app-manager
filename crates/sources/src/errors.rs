//! Plain sentences for the exit codes of WinGet and of installers, so a
//! failed operation says what happened instead of showing a number.

/// WinGet's own exit codes, worded as `winget error <code>` prints them.
pub fn winget(code: i32) -> Option<&'static str> {
    Some(match code as u32 {
        0x8A150006 => "The installer could not be started.",
        0x8A150008 => "Downloading the installer failed.",
        0x8A150010 => "None of the package's installers fits this PC.",
        0x8A150011 => "The downloaded installer does not match the hash in the manifest.",
        0x8A150014 => "WinGet found no package with this id.",
        0x8A150019 => "This command needs administrator rights.",
        0x8A15002B => "WinGet found no applicable update.",
        0x8A150061 => "A version of this package is already installed.",
        0x8A150101 => "The app is running. Close it, then try again.",
        0x8A150102 => "Another installation is in progress. Try again later.",
        0x8A150103 => "A file of the app is in use. Close the app, then try again.",
        0x8A150104 => "The package needs a dependency that is missing on this PC.",
        0x8A150105 => "The disk is full. Free some space, then try again.",
        0x8A150106 => "There is not enough memory. Close other apps, then try again.",
        0x8A150107 => "The installer needs an internet connection.",
        0x8A150108 => "The installer reported an error. Contact the app's support.",
        0x8A150109 => "Installed. Restart Windows to finish.",
        0x8A15010A => "Installation failed. Restart Windows, then try again.",
        0x8A15010B => "Windows will restart to finish the installation.",
        0x8A15010C => "The installation was cancelled.",
        0x8A15010D => "Another version of this app is already installed.",
        0x8A15010E => "A newer version of this app is already installed.",
        0x8A15010F => "Your organization's policies block this installation.",
        0x8A150110 => "Installing the package's dependencies failed.",
        0x8A150111 => "The app is in use by another app.",
        0x8A150112 => "The installer rejected a parameter.",
        0x8A150113 => "This package does not support this version of Windows.",
        _ => return None,
    })
}

/// Windows Installer codes. EXE installers built on MSI (WiX bundles and
/// others) return them too; small codes mean different things per
/// installer, so they are left out.
pub fn installer(code: i32) -> Option<&'static str> {
    Some(match code {
        740 => "The installer needs administrator rights.",
        1602 => "The installation was cancelled.",
        1603 => "The installer hit a fatal error.",
        1618 => "Another installation is in progress. Try again later.",
        1619 => "The installer package could not be opened.",
        1620 => "The installer package is invalid.",
        1625 => "A system policy blocks this installation.",
        1633 => "This installer does not support this processor.",
        1638 => "Another version of this app is already installed.",
        _ => return None,
    })
}

/// Formats an exit code the way people find it in documentation: hex for
/// WinGet's HRESULT-style codes, decimal otherwise.
pub fn code_text(code: i32) -> String {
    if code < 0 { format!("0x{:08X}", code as u32) } else { code.to_string() }
}

/// "sentence (exit code X)" when the code is known.
pub fn describe(code: i32, known: Option<&str>) -> Option<String> {
    known.map(|text| format!("{text} (exit code {})", code_text(code)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_unknown_codes() {
        assert_eq!(winget(0x8A150101u32 as i32), Some("The app is running. Close it, then try again."));
        assert_eq!(winget(0x8A15002Bu32 as i32), Some("WinGet found no applicable update."));
        assert_eq!(winget(1), None);
        assert_eq!(installer(1618), Some("Another installation is in progress. Try again later."));
        assert_eq!(installer(2), None, "small codes differ between installers");
    }

    #[test]
    fn code_formatting() {
        assert_eq!(code_text(0x8A150010u32 as i32), "0x8A150010");
        assert_eq!(code_text(1603), "1603");
        assert_eq!(
            describe(1602, installer(1602)).as_deref(),
            Some("The installation was cancelled. (exit code 1602)")
        );
        assert_eq!(describe(7, installer(7)), None);
    }
}
