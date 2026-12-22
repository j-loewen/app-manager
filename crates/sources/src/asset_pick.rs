//! Choosing what to download from a GitHub release for a new installation:
//! which assets can run on this PC, how each one installs, and a pattern
//! that finds the same asset in later releases.

use crate::github::{Asset, Release, auto_score, is_checksum_file};

/// How an asset installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetKind {
    /// An `.exe` whose name says it is a setup program.
    Installer,
    Msi,
    Msix,
    /// A ZIP archive with a portable app.
    Zip,
    /// Any other `.exe`: on GitHub mostly a program that runs as it is.
    /// The install checks the file and runs it as an installer when it is one.
    PortableExe,
}

impl AssetKind {
    pub fn of(name: &str) -> Option<AssetKind> {
        let n = name.to_ascii_lowercase();
        Some(if n.ends_with(".exe") {
            if (n.contains("setup") || n.contains("install")) && !n.contains("portable") {
                AssetKind::Installer
            } else {
                AssetKind::PortableExe
            }
        } else if n.ends_with(".msi") {
            AssetKind::Msi
        } else if [".msix", ".msixbundle", ".appx", ".appxbundle"].iter().any(|e| n.ends_with(e)) {
            AssetKind::Msix
        } else if n.ends_with(".zip") {
            AssetKind::Zip
        } else {
            return None;
        })
    }

    /// Installers first (they register themselves with Windows), then
    /// packages, then a ready program, then archives (which may hold sources).
    fn preference(self) -> i32 {
        match self {
            AssetKind::Installer => 40,
            AssetKind::Msi => 35,
            AssetKind::Msix => 30,
            AssetKind::PortableExe => 27,
            AssetKind::Zip => 25,
        }
    }
}

/// One asset that can be installed on this PC.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub asset: Asset,
    pub kind: AssetKind,
    pub score: i32,
}

/// Words in asset names that mean another OS, debug files or sources.
const NOT_FOR_WINDOWS: &[&str] = &[
    "linux", "macos", "darwin", "osx", "-mac", "_mac", ".mac", "apple", "android", "ios", "freebsd", "openbsd",
    "netbsd", "symbols", "debug", "pdb", "dbgsym", "-src", "_src", "source",
];

/// Assets of `release` that can run on this PC, best first.
pub fn candidates(release: &Release) -> Vec<Candidate> {
    let arm_pc = cfg!(target_arch = "aarch64");
    let mut out: Vec<Candidate> = release
        .assets
        .iter()
        .filter(|a| !is_checksum_file(&a.name))
        .filter_map(|a| {
            let kind = AssetKind::of(&a.name)?;
            let n = a.name.to_ascii_lowercase();
            if NOT_FOR_WINDOWS.iter().any(|w| n.contains(w)) {
                return None;
            }
            // ARM builds do not run on x64 PCs (x64 runs on ARM, emulated).
            if !arm_pc && (n.contains("arm64") || n.contains("aarch64")) {
                return None;
            }
            let mut score = kind.preference() + auto_score(&a.name);
            // Per-user setups need no administrator approval.
            if n.contains("user") {
                score += 3;
            }
            Some(Candidate { asset: a.clone(), kind, score })
        })
        .collect();
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.asset.name.cmp(&b.asset.name)));
    out
}

/// A glob that matches `name` in later releases: the version becomes `*`.
/// `magpie-0.6.0-setup.exe` (version `0.6.0`) → `magpie-*-setup.exe`.
pub fn pattern_for(name: &str, version: &str) -> String {
    let version = version.trim().trim_start_matches(['v', 'V']);
    if !version.is_empty() {
        let lower = name.to_ascii_lowercase();
        let v = version.to_ascii_lowercase();
        // The version as a whole number: "31" must not match in "31.0.2".
        let bytes = lower.as_bytes();
        let numeric = |i: usize| bytes.get(i).is_some_and(|b| b.is_ascii_digit());
        let found = lower.match_indices(&v).map(|(i, _)| i).find(|&i| {
            let end = i + v.len();
            let before_ok = i == 0 || !(numeric(i - 1) || (bytes[i - 1] == b'.' && i >= 2 && numeric(i - 2)));
            let after_ok = !(numeric(end) || (bytes.get(end) == Some(&b'.') && numeric(end + 1)));
            before_ok && after_ok
        });
        if let Some(start) = found {
            let end = start + v.len();
            // Take a leading "v" along: "app-v1.2.zip" → "app-*.zip".
            let start = if start > 0 && bytes[start - 1] == b'v' { start - 1 } else { start };
            return glob_escape(&name[..start]) + "*" + &glob_escape(&name[end..]);
        }
    }
    // The version in the name differs from the tag (or there is none):
    // replace every dotted number instead.
    let re = regex::Regex::new(r"v?\d+(?:[._]\d+)+").expect("valid regex");
    let mut out = String::new();
    let mut last = 0;
    for m in re.find_iter(name) {
        out += &glob_escape(&name[last..m.start()]);
        out.push('*');
        last = m.end();
    }
    out + &glob_escape(&name[last..])
}

fn glob_escape(s: &str) -> String {
    s.chars()
        .map(|c| if matches!(c, '*' | '?' | '[' | ']' | '{' | '}') { format!("[{c}]") } else { c.to_string() })
        .collect()
}

/// `owner_repo` with characters Windows does not allow in file names
/// replaced, for folder and shortcut names.
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String =
        name.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) || c.is_control() { '_' } else { c }).collect();
    let trimmed = cleaned.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() { "App".to_string() } else { trimmed.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::pattern_matcher;

    fn release(names: &[&str]) -> Release {
        Release {
            tag_name: "v1.4.2".into(),
            name: None,
            prerelease: false,
            draft: false,
            html_url: String::new(),
            published_at: None,
            assets: names
                .iter()
                .map(|n| Asset { name: n.to_string(), browser_download_url: format!("https://x/{n}"), size: 1 })
                .collect(),
        }
    }

    #[test]
    fn windows_assets_only_best_first() {
        let r = release(&[
            "tool-1.4.2-linux-x86_64.tar.gz",
            "tool-1.4.2-macos-arm64.dmg",
            "tool-1.4.2-aarch64.AppImage",
            "tool_1.4.2_amd64.deb",
            "tool-1.4.2-windows-arm64.zip",
            "tool-1.4.2-windows-x64.zip",
            "tool-1.4.2-x64-setup.exe",
            "tool-1.4.2-x64.msi",
            "tool-1.4.2-windows-x64-pdb.zip",
            "SHA256SUMS",
            "tool-1.4.2-x64-setup.exe.sha256",
            "Source code.zip",
        ]);
        let names: Vec<String> = candidates(&r).into_iter().map(|c| c.asset.name).collect();
        if cfg!(target_arch = "aarch64") {
            assert!(names.contains(&"tool-1.4.2-windows-arm64.zip".to_string()));
        } else {
            assert_eq!(names, ["tool-1.4.2-x64-setup.exe", "tool-1.4.2-x64.msi", "tool-1.4.2-windows-x64.zip"]);
        }
    }

    #[test]
    fn asset_kinds() {
        assert_eq!(AssetKind::of("App-Setup.EXE"), Some(AssetKind::Installer));
        assert_eq!(AssetKind::of("app-portable.exe"), Some(AssetKind::PortableExe));
        assert_eq!(AssetKind::of("Tool-Installer-x64.exe"), Some(AssetKind::Installer));
        assert_eq!(AssetKind::of("setup-portable.exe"), Some(AssetKind::PortableExe));
        assert_eq!(AssetKind::of("jq-windows-amd64.exe"), Some(AssetKind::PortableExe));
        assert_eq!(AssetKind::of("app.msixbundle"), Some(AssetKind::Msix));
        assert_eq!(AssetKind::of("app.msi"), Some(AssetKind::Msi));
        assert_eq!(AssetKind::of("app.zip"), Some(AssetKind::Zip));
        assert_eq!(AssetKind::of("app.tar.gz"), None);
    }

    #[test]
    fn user_setups_win_ties() {
        let r = release(&["VSCodeSetup-x64-1.4.2.exe", "VSCodeUserSetup-x64-1.4.2.exe"]);
        assert_eq!(candidates(&r)[0].asset.name, "VSCodeUserSetup-x64-1.4.2.exe");
    }

    #[test]
    fn patterns_follow_later_versions() {
        let cases = [
            ("magpie-0.6.0-setup.exe", "0.6.0", "magpie-*-setup.exe", "magpie-0.7.1-setup.exe"),
            ("app-v1.2.zip", "1.2", "app-*.zip", "app-v1.10.zip"),
            ("Tool_2.3.4_x64.msi", "v2.3.4", "Tool_*_x64.msi", "Tool_2.4.0_x64.msi"),
            // Tag and file name disagree: dotted numbers become wildcards.
            ("obs-31.0.2-windows-x64.zip", "release-31", "obs-*-windows-x64.zip", "obs-32.0.0-windows-x64.zip"),
            ("obs-31.0.2-windows-x64.zip", "31", "obs-*-windows-x64.zip", "obs-32.0.0-windows-x64.zip"),
            ("plain.exe", "1.0", "plain.exe", "plain.exe"),
            ("weird[1].zip", "", "weird[[]1[]].zip", "weird[1].zip"),
        ];
        for (name, version, pattern, later) in cases {
            assert_eq!(pattern_for(name, version), pattern, "{name}");
            let matches = pattern_matcher(pattern).unwrap();
            assert!(matches(name), "{pattern} must match {name}");
            assert!(matches(later), "{pattern} must match {later}");
        }
    }

    #[test]
    fn file_names() {
        assert_eq!(safe_file_name("My: App?"), "My_ App_");
        assert_eq!(safe_file_name("  ...  "), "App");
        assert_eq!(safe_file_name("Tool."), "Tool");
    }
}
