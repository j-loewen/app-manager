//! Lists of apps: kept in the database, shared as `.applist.json` files,
//! and installed all at once.

use serde::{Deserialize, Serialize};

/// The `format` field of a list file.
pub const FILE_FORMAT: &str = "app-manager-list";
/// The newest file version this App Manager reads and writes.
pub const FILE_VERSION: u32 = 1;
/// Imports larger than this are refused (files and downloads).
pub const MAX_FILE_BYTES: usize = 1 << 20;
const MAX_APPS: usize = 500;
const MAX_NAME: usize = 120;

/// Where an app in a list is installed from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListSource {
    Winget,
    Github,
}

/// One app of a list. GitHub apps may carry how they were installed; what
/// is left empty is chosen automatically when the list is installed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListApp {
    pub source: ListSource,
    /// The WinGet package id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// The GitHub repo, `owner/name`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asset_pattern: String,
    /// `installer`, `msi`, `msix`, `zip` or `portable`; empty: automatic.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install_as: String,
    /// The install folder, with `%LOCALAPPDATA%`-style variables; empty:
    /// the default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    /// Start menu shortcut for portable apps.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub start_menu: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub desktop: bool,
}

fn yes() -> bool {
    true
}

/// `name`, or `name (2)`, `name (3)`, … when a list already has it.
pub fn unique_name(name: &str, taken: &[&str]) -> String {
    let free = |n: &str| !taken.iter().any(|t| t.eq_ignore_ascii_case(n));
    if free(name) {
        return name.to_string();
    }
    (2..).map(|i| format!("{name} ({i})")).find(|n| free(n)).unwrap_or_default()
}

fn is_true(b: &bool) -> bool {
    *b
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl ListApp {
    pub fn winget(id: &str, name: &str) -> ListApp {
        ListApp {
            source: ListSource::Winget,
            id: id.trim().to_string(),
            repo: String::new(),
            name: name.trim().to_string(),
            asset_pattern: String::new(),
            install_as: String::new(),
            folder: String::new(),
            start_menu: true,
            desktop: false,
        }
    }

    pub fn github(repo: &str, name: &str) -> ListApp {
        ListApp {
            source: ListSource::Github,
            id: String::new(),
            repo: repo.trim().to_string(),
            ..ListApp::winget("", name)
        }
    }

    /// `winget:<id>` or `github:<owner/repo>`: one entry per app in a list,
    /// and the key the Explore page uses.
    pub fn key(&self) -> String {
        match self.source {
            ListSource::Winget => format!("winget:{}", self.id),
            ListSource::Github => format!("github:{}", self.repo),
        }
    }

    /// The same key in lower case, to compare apps.
    pub fn key_lower(&self) -> String {
        self.key().to_lowercase()
    }
}

/// A list as App Manager keeps it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppList {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub created: String,
    pub apps: Vec<ListApp>,
}

/// A list as a shared file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListFile {
    pub format: String,
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub apps: Vec<ListApp>,
}

impl ListFile {
    pub fn from_list(list: &AppList) -> ListFile {
        ListFile {
            format: FILE_FORMAT.into(),
            version: FILE_VERSION,
            name: list.name.clone(),
            description: list.description.clone(),
            apps: list.apps.clone(),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a list serializes")
    }

    /// Reads a shared list and checks it. Entries that cannot be used are
    /// dropped and reported in the returned notes; nothing is installed.
    pub fn parse(text: &str) -> anyhow::Result<(ListFile, Vec<String>)> {
        anyhow::ensure!(text.len() <= MAX_FILE_BYTES, "the list is larger than 1 MB");
        let value: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| anyhow::anyhow!("not a list file: {e}"))?;
        anyhow::ensure!(
            value.get("format").and_then(|f| f.as_str()) == Some(FILE_FORMAT),
            "not an App Manager list (format \"{FILE_FORMAT}\" missing)"
        );
        let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
        anyhow::ensure!(
            (1..=FILE_VERSION as u64).contains(&version),
            "the list is version {version}; this App Manager reads version {FILE_VERSION}"
        );
        let mut file: ListFile =
            serde_json::from_value(value).map_err(|e| anyhow::anyhow!("the list is damaged: {e}"))?;
        file.name = clip(file.name.trim(), MAX_NAME);
        anyhow::ensure!(!file.name.is_empty(), "the list has no name");
        file.description = clip(file.description.trim(), 500);
        anyhow::ensure!(file.apps.len() <= MAX_APPS, "the list has more than {MAX_APPS} apps");

        let mut notes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut apps = Vec::new();
        for mut app in std::mem::take(&mut file.apps) {
            app.id = app.id.trim().to_string();
            app.repo = app.repo.trim().trim_end_matches('/').to_string();
            let label = if app.name.trim().is_empty() { app.key() } else { app.name.trim().to_string() };
            let valid = match app.source {
                ListSource::Winget => valid_winget_id(&app.id),
                ListSource::Github => valid_repo(&app.repo),
            };
            if !valid {
                notes.push(format!("Skipped \"{}\": not a valid {} entry.", clip(&label, 60), source_name(app.source)));
                continue;
            }
            if !seen.insert(app.key_lower()) {
                continue;
            }
            app.name = clip(&label, MAX_NAME);
            if app.source == ListSource::Winget {
                app.asset_pattern.clear();
                app.install_as.clear();
                app.folder.clear();
            }
            app.asset_pattern = clip(app.asset_pattern.trim(), 200);
            if !matches!(app.install_as.as_str(), "" | "installer" | "msi" | "msix" | "zip" | "portable") {
                app.install_as.clear();
            }
            if !app.folder.is_empty() && !allowed_folder(&app.folder) {
                notes.push(format!(
                    "\"{}\": the folder {} was dropped; the default folder is used.",
                    app.name, app.folder
                ));
                app.folder.clear();
            }
            apps.push(app);
        }
        file.apps = apps;
        Ok((file, notes))
    }
}

fn source_name(source: ListSource) -> &'static str {
    match source {
        ListSource::Winget => "WinGet",
        ListSource::Github => "GitHub",
    }
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// WinGet ids: `Publisher.App`, also store ids like `9NBLGGH4NNS1`.
pub fn valid_winget_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
}

/// `owner/name` with GitHub's characters.
pub fn valid_repo(repo: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    match repo.split_once('/') {
        Some((owner, name)) => ok(owner) && ok(name) && name != "." && name != "..",
        None => false,
    }
}

/// Folders a shared list may name: below the user's own folders or the
/// program folders, written with their variables. Anything else (a fixed
/// drive path from someone else's PC, a system folder) is dropped.
pub fn allowed_folder(folder: &str) -> bool {
    const ROOTS: &[&str] = &["%LOCALAPPDATA%\\", "%APPDATA%\\", "%USERPROFILE%\\", "%PROGRAMFILES%\\"];
    let upper = folder.to_uppercase();
    ROOTS.iter().any(|r| upper.starts_with(r) && upper.len() > r.len()) && !folder.contains("..")
}

/// Replaces the start of a path with the variable of the user folder it is
/// in, so a list works on another PC (`C:\Users\Ann\AppData\Local\X` →
/// `%LOCALAPPDATA%\X`).
pub fn folder_template(path: &str, vars: &[(&str, String)]) -> String {
    for (name, value) in vars {
        let value = value.trim_end_matches('\\');
        if value.is_empty() {
            continue;
        }
        if path.len() > value.len()
            && path[..value.len()].eq_ignore_ascii_case(value)
            && path[value.len()..].starts_with('\\')
        {
            return format!("%{name}%{}", &path[value.len()..]);
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_roundtrip() {
        let list = AppList {
            id: 3,
            name: "Dev setup".into(),
            description: "Tools for a new PC".into(),
            created: String::new(),
            apps: vec![
                ListApp::winget("Git.Git", "Git"),
                ListApp {
                    folder: r"%LOCALAPPDATA%\Programs\Yazi".into(),
                    install_as: "zip".into(),
                    ..ListApp::github("sxyazi/yazi", "Yazi")
                },
            ],
        };
        let json = ListFile::from_list(&list).to_json();
        assert!(json.contains("\"format\": \"app-manager-list\""));
        assert!(!json.contains("\"repo\": \"\""), "empty fields are left out");
        let (file, notes) = ListFile::parse(&json).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(file.apps, list.apps);
        assert_eq!(file.apps[1].key(), "github:sxyazi/yazi");
    }

    #[test]
    fn bad_files_are_refused() {
        assert!(ListFile::parse("not json").is_err());
        assert!(ListFile::parse(r#"{"format":"other","version":1,"name":"x","apps":[]}"#).is_err());
        let err = ListFile::parse(r#"{"format":"app-manager-list","version":9,"name":"x","apps":[]}"#).unwrap_err();
        assert!(err.to_string().contains("version 9"));
        assert!(ListFile::parse(r#"{"format":"app-manager-list","version":1,"name":"  ","apps":[]}"#).is_err());
        let big = format!(
            r#"{{"format":"app-manager-list","version":1,"name":"x","description":"{}","apps":[]}}"#,
            "a".repeat(MAX_FILE_BYTES)
        );
        assert!(ListFile::parse(&big).is_err());
    }

    #[test]
    fn entries_are_checked() {
        let json = r#"{"format":"app-manager-list","version":1,"name":"Mixed","apps":[
            {"source":"winget","id":"Git.Git","name":"Git","folder":"C:\\x"},
            {"source":"winget","id":"git.git","name":"Git again"},
            {"source":"winget","id":"rm -rf","name":"Bad"},
            {"source":"github","repo":"owner/../x","name":"Bad repo"},
            {"source":"github","repo":"a/b","name":"","folder":"C:\\Windows\\System32","install_as":"script"},
            {"source":"github","repo":"c/d","name":"D","folder":"%LOCALAPPDATA%\\Programs\\D"}
        ]}"#;
        let (file, notes) = ListFile::parse(json).unwrap();
        let keys: Vec<String> = file.apps.iter().map(ListApp::key).collect();
        assert_eq!(keys, ["winget:Git.Git", "github:a/b", "github:c/d"]);
        assert_eq!(file.apps[0].folder, "", "WinGet apps carry no folder");
        assert_eq!(file.apps[1].name, "github:a/b", "a missing name falls back to the key");
        assert_eq!(file.apps[1].folder, "");
        assert_eq!(file.apps[1].install_as, "");
        assert!(file.apps[1].start_menu, "shortcut defaults to on");
        assert_eq!(unique_name("Dev", &["Games"]), "Dev");
        assert_eq!(unique_name("Dev", &["dev", "Dev (2)"]), "Dev (3)");
        assert_eq!(file.apps[2].folder, r"%LOCALAPPDATA%\Programs\D");
        assert_eq!(notes.len(), 3, "{notes:?}");
    }

    #[test]
    fn folder_templates() {
        let vars =
            [("LOCALAPPDATA", r"C:\Users\Ann\AppData\Local".to_string()), ("USERPROFILE", r"C:\Users\Ann".to_string())];
        assert_eq!(folder_template(r"C:\Users\Ann\AppData\Local\Programs\X", &vars), r"%LOCALAPPDATA%\Programs\X");
        assert_eq!(folder_template(r"c:\users\ann\Tools\X", &vars), r"%USERPROFILE%\Tools\X");
        assert_eq!(folder_template(r"D:\Tools\X", &vars), r"D:\Tools\X");
        assert!(allowed_folder(r"%localappdata%\Programs\X"));
        assert!(!allowed_folder(r"%LOCALAPPDATA%\"));
        assert!(!allowed_folder(r"%LOCALAPPDATA%\..\..\Windows"));
        assert!(!allowed_folder(r"D:\Tools\X"));
    }
}
