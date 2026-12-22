//! What importing a fixes file (Settings → Import) would change: new and
//! changed corrections, compared with the ones already stored.

use crate::db::{CustomEntry, Export};
use crate::identity::{Override, SourceBinding, UpdatePolicy, VersionDetection};
use std::collections::{HashMap, HashSet};

/// The largest fixes file that is read.
pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    New,
    Changed,
    Same,
}

/// One app in the file and what importing it would do.
#[derive(Clone, Debug, PartialEq)]
pub struct FixChange {
    pub fingerprint: String,
    pub name: String,
    pub change: Change,
    /// "Source: GitHub owner/repo (was WinGet Some.Id)", one per field.
    pub details: Vec<String>,
    /// Set when importing it makes App Manager run a command (version
    /// detection by command). Such entries are not chosen by default.
    pub warning: Option<String>,
}

fn binding_text(b: &SourceBinding) -> String {
    match b {
        SourceBinding::Auto => "as detected".into(),
        SourceBinding::Unlinked => "none".into(),
        SourceBinding::WinGet { id } => format!("WinGet {id}"),
        SourceBinding::GitHub(g) => {
            let repo = g.owner_repo().map(|(o, r)| format!("{o}/{r}")).unwrap_or_else(|| g.repo.clone());
            format!("GitHub {repo}")
        }
        SourceBinding::Scoop { id } => format!("Scoop {id}"),
        SourceBinding::Chocolatey { id } => format!("Chocolatey {id}"),
    }
}

fn version_text(v: &VersionDetection) -> String {
    match v {
        VersionDetection::Auto => "as detected".into(),
        VersionDetection::LastInstalled => "last installed by App Manager".into(),
        VersionDetection::FileVersion { path } => format!("file version of {path}"),
        VersionDetection::Command { command, .. } => format!("output of {command}"),
    }
}

fn policy_text(p: UpdatePolicy) -> &'static str {
    match p {
        UpdatePolicy::Inherit => "default",
        UpdatePolicy::Manual => "manual",
        UpdatePolicy::Auto => "automatic",
        UpdatePolicy::Ignore => "ignored",
    }
}

/// The fields of a correction that the user sees, as (label, value).
/// `last_installed_version` is left out: it belongs to the PC.
fn fields(ov: &Override) -> Vec<(&'static str, String)> {
    let none = || "—".to_string();
    vec![
        ("Name", ov.name.clone().unwrap_or_else(none)),
        ("Source", binding_text(&ov.binding)),
        ("Version", version_text(&ov.version_detection)),
        ("Updates", policy_text(ov.policy).to_string()),
        ("Skipped version", ov.skipped_version.clone().unwrap_or_else(none)),
        ("Hidden", if ov.hidden { "yes" } else { "no" }.to_string()),
        ("WinGet pin", ov.winget_pin.clone().unwrap_or_else(none)),
    ]
}

/// What a new correction sets: the fields that differ from the default.
fn describe_new(ov: &Override) -> Vec<String> {
    fields(ov)
        .into_iter()
        .zip(fields(&Override::default()))
        .filter(|(new, default)| new.1 != default.1)
        .map(|((label, value), _)| format!("{label}: {value}"))
        .collect()
}

/// What changes between two corrections of the same app.
fn describe_change(old: &Override, new: &Override) -> Vec<String> {
    let mut out: Vec<String> = fields(new)
        .into_iter()
        .zip(fields(old))
        .filter(|(n, o)| n.1 != o.1)
        .map(|((label, value), (_, was))| format!("{label}: {value} (was {was})"))
        .collect();
    if out.is_empty() && old.binding != new.binding {
        out.push(format!("Source: {} (download settings differ)", binding_text(&new.binding)));
    }
    out
}

fn same(a: &Override, b: &Override) -> bool {
    Override { last_installed_version: None, ..a.clone() } == Override { last_installed_version: None, ..b.clone() }
}

/// Compares a fixes file with the stored corrections. `name_of` gives the
/// name of an installed app by fingerprint. New and changed apps come first.
pub fn plan(
    current_overrides: &HashMap<String, Override>,
    current_custom: &[CustomEntry],
    incoming: &Export,
    name_of: impl Fn(&str) -> Option<String>,
) -> Vec<FixChange> {
    let custom: HashMap<&str, &str> =
        current_custom.iter().map(|e| (e.fingerprint.as_str(), e.name.as_str())).collect();
    let incoming_custom: HashMap<&str, &str> =
        incoming.custom_entries.iter().map(|e| (e.fingerprint.as_str(), e.name.as_str())).collect();
    let mut fingerprints: Vec<&str> = incoming.overrides.keys().map(String::as_str).collect();
    fingerprints.extend(incoming_custom.keys().copied().filter(|fp| !incoming.overrides.contains_key(*fp)));
    fingerprints.sort_unstable();

    let mut out: Vec<FixChange> = fingerprints
        .into_iter()
        .map(|fp| {
            let new = incoming.overrides.get(fp);
            let old = current_overrides.get(fp);
            let mut details = Vec::new();
            let mut change = Change::Same;
            if let Some(name) = incoming_custom.get(fp) {
                match custom.get(fp) {
                    None => {
                        change = Change::New;
                        details.push("Added app (not found by the scan)".to_string());
                    }
                    Some(old_name) if old_name != name => {
                        change = Change::Changed;
                        details.push(format!("Added app name: {name} (was {old_name})"));
                    }
                    Some(_) => {}
                }
            }
            match (new, old) {
                (Some(new), None) if !new.is_default() => {
                    change =
                        if change == Change::Same && custom.contains_key(fp) { Change::Changed } else { Change::New };
                    details.extend(describe_new(new));
                }
                (Some(new), Some(old)) if !same(new, old) => {
                    if change == Change::Same {
                        change = Change::Changed;
                    }
                    details.extend(describe_change(old, new));
                }
                _ => {}
            }
            let name = new
                .and_then(|o| o.name.clone())
                .or_else(|| incoming_custom.get(fp).map(|n| n.to_string()))
                .or_else(|| name_of(fp))
                .unwrap_or_else(|| fp.to_string());
            let warning = match new.map(|o| &o.version_detection) {
                Some(VersionDetection::Command { command, .. }) if change != Change::Same => {
                    Some(format!("Runs this command to read the version: {command}"))
                }
                _ => None,
            };
            FixChange { fingerprint: fp.to_string(), name, change, details, warning }
        })
        .collect();
    out.sort_by_key(|c| (c.change == Change::Same, c.name.to_lowercase()));
    out
}

/// The part of a fixes file for the chosen apps. Corrections that exist
/// already keep this PC's `last_installed_version`.
pub fn select(incoming: &Export, chosen: &HashSet<String>, current: &HashMap<String, Override>) -> Export {
    Export {
        format: incoming.format,
        overrides: incoming
            .overrides
            .iter()
            .filter(|(fp, _)| chosen.contains(*fp))
            .map(|(fp, ov)| {
                let mut ov = ov.clone();
                if let Some(old) = current.get(fp) {
                    ov.last_installed_version = old.last_installed_version.clone();
                }
                (fp.clone(), ov)
            })
            .collect(),
        custom_entries: incoming.custom_entries.iter().filter(|e| chosen.contains(&e.fingerprint)).cloned().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::GithubBinding;

    fn github(repo: &str) -> Override {
        Override {
            binding: SourceBinding::GitHub(GithubBinding { repo: repo.into(), ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn plans_new_changed_and_same() {
        let mut current = HashMap::new();
        current.insert(
            "arp:user:Magpie".to_string(),
            Override { last_installed_version: Some("0.6".into()), ..github("j-loewen/magpie") },
        );
        current.insert(
            "arp:machine:7zip".to_string(),
            Override { binding: SourceBinding::WinGet { id: "7zip.7zip".into() }, ..Default::default() },
        );
        let custom = vec![CustomEntry { fingerprint: "github:o/tool".into(), name: "Tool".into() }];

        let mut incoming = Export { format: 1, ..Default::default() };
        // Same apart from this PC's last installed version.
        incoming.overrides.insert("arp:user:Magpie".into(), github("j-loewen/magpie"));
        incoming.overrides.insert(
            "arp:machine:7zip".into(),
            Override { policy: UpdatePolicy::Ignore, ..current["arp:machine:7zip"].clone() },
        );
        incoming.overrides.insert("arp:user:New".into(), Override { hidden: true, ..Default::default() });
        incoming.custom_entries.push(CustomEntry { fingerprint: "github:o/tool".into(), name: "Tool".into() });
        incoming.custom_entries.push(CustomEntry { fingerprint: "github:a/b".into(), name: "B".into() });
        incoming.overrides.insert("github:a/b".into(), github("a/b"));

        incoming.overrides.insert(
            "arp:user:Cmd".into(),
            Override {
                version_detection: VersionDetection::Command { command: "calc.exe".into(), regex: String::new() },
                ..Default::default()
            },
        );
        let names = |fp: &str| (fp == "arp:machine:7zip").then(|| "7-Zip".to_string());
        let plan = plan(&current, &custom, &incoming, names);
        let find = |fp: &str| plan.iter().find(|c| c.fingerprint == fp).unwrap();

        let zip = find("arp:machine:7zip");
        assert_eq!((zip.change, zip.name.as_str()), (Change::Changed, "7-Zip"));
        assert_eq!(zip.details, ["Updates: ignored (was default)"]);
        let new = find("arp:user:New");
        assert_eq!(new.change, Change::New);
        assert_eq!(new.details, ["Hidden: yes"]);
        assert_eq!(new.warning, None);
        let b = find("github:a/b");
        assert_eq!((b.change, b.name.as_str()), (Change::New, "B"));
        assert_eq!(b.details, ["Added app (not found by the scan)", "Source: GitHub a/b"]);
        assert!(find("arp:user:Cmd").warning.as_deref().is_some_and(|w| w.contains("calc.exe")));
        assert_eq!(find("arp:user:Magpie").change, Change::Same);
        assert_eq!(find("github:o/tool").change, Change::Same);
        assert!(plan.iter().take(3).all(|c| c.change != Change::Same), "new and changed first");

        // Importing a choice keeps this PC's last installed version.
        let chosen: HashSet<String> = ["arp:user:Magpie".to_string(), "github:a/b".to_string()].into();
        let part = select(&incoming, &chosen, &current);
        assert_eq!(part.overrides.len(), 2);
        assert_eq!(part.overrides["arp:user:Magpie"].last_installed_version.as_deref(), Some("0.6"));
        assert_eq!(part.custom_entries.len(), 1);
    }
}
