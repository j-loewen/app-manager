//! Merges the registry scan with what WinGet reports. WinGet knows which
//! package id an installed app belongs to, the registry knows the details
//! (publisher, install folder, icon). The merged entry keeps the registry
//! fingerprint, so overrides stay attached when WinGet's match changes.

use am_core::Package;
use std::collections::{HashMap, HashSet};

fn norm(s: &str) -> String {
    s.trim().trim_end_matches('…').to_lowercase()
}

fn name_matches(registry: &str, winget: &str) -> bool {
    let (r, w) = (norm(registry), norm(winget));
    if winget.trim_end().ends_with('…') { r.starts_with(&w) } else { r == w }
}

/// Returns one package per installed app.
pub fn merge(registry: Vec<Package>, winget: Vec<Package>) -> Vec<Package> {
    let index: HashMap<String, usize> = registry.iter().enumerate().map(|(i, p)| (p.fingerprint.clone(), i)).collect();
    let mut used: HashSet<usize> = HashSet::new();
    let mut out: Vec<Package> = Vec::with_capacity(registry.len() + winget.len());

    for w in winget {
        if w.fingerprint.starts_with("arp:") {
            // WinGet reports a registry entry it could not match to a package.
            match index.get(&w.fingerprint) {
                Some(&i) if used.insert(i) => out.push(registry[i].clone()),
                Some(_) => {}
                None => out.push(w),
            }
            continue;
        }
        if w.fingerprint.starts_with("msix:") {
            out.push(w);
            continue;
        }
        // A WinGet/Store match: find the registry entry it belongs to.
        let candidates: Vec<usize> = registry
            .iter()
            .enumerate()
            .filter(|(i, r)| !used.contains(i) && name_matches(&r.name, &w.name))
            .map(|(i, _)| i)
            .collect();
        let pick = candidates
            .iter()
            .copied()
            .find(|&i| registry[i].installed_version == w.installed_version)
            .or_else(|| (candidates.len() == 1).then(|| candidates[0]));
        match pick {
            Some(i) => {
                used.insert(i);
                let r = &registry[i];
                out.push(Package {
                    available_version: w.available_version,
                    source: w.source,
                    source_id: w.source_id,
                    installed_version: if r.installed_version.is_empty() {
                        w.installed_version
                    } else {
                        r.installed_version.clone()
                    },
                    ..r.clone()
                });
            }
            None => out.push(w),
        }
    }
    for (i, r) in registry.into_iter().enumerate() {
        if !used.contains(&i) {
            out.push(r);
        }
    }
    let mut seen = HashSet::new();
    out.retain(|p| seen.insert(p.fingerprint.clone()));
    out
}

/// Folds the packages of another package manager (Chocolatey, Scoop) into
/// the list. A package that installed registry entries takes them over:
/// they keep their fingerprint and details, but update through that manager,
/// which wins over a WinGet match because it installed the app. Packages
/// without registry entries are added as entries of their own.
pub fn attach(mut packages: Vec<Package>, managed: Vec<Package>) -> Vec<Package> {
    let index: HashMap<String, usize> = packages.iter().enumerate().map(|(i, p)| (p.fingerprint.clone(), i)).collect();
    for m in managed {
        let owned: Vec<usize> = m.owns.iter().filter_map(|fp| index.get(fp).copied()).collect();
        if owned.is_empty() {
            packages.push(m);
            continue;
        }
        for i in owned {
            let p = &mut packages[i];
            p.source = m.source;
            p.source_id = m.source_id.clone();
            // The manager compares its own package version, not the registry's.
            p.installed_version = m.installed_version.clone();
            p.available_version = m.available_version.clone();
        }
    }
    let mut seen = HashSet::new();
    packages.retain(|p| seen.insert(p.fingerprint.clone()));
    packages
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::SourceKind;

    fn reg(fp: &str, name: &str, version: &str) -> Package {
        Package {
            fingerprint: fp.into(),
            name: name.into(),
            installed_version: version.into(),
            publisher: "Pub".into(),
            ..Default::default()
        }
    }

    fn wg(id: &str, name: &str, version: &str, available: Option<&str>) -> Package {
        Package {
            fingerprint: format!("winget:{id}"),
            name: name.into(),
            installed_version: version.into(),
            available_version: available.map(Into::into),
            source: SourceKind::WinGet,
            source_id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn winget_match_keeps_registry_fingerprint() {
        let registry = vec![reg("arp:user:Magpie", "Magpie", "0.6.0"), reg("arp:machine64:Other", "Other", "1.0")];
        let winget = vec![
            wg("newdee.Magpie", "Magpie", "0.6.0", Some("0.6.18")),
            Package { fingerprint: "arp:machine64:Other".into(), name: "Other".into(), ..Default::default() },
            Package { fingerprint: "msix:Foo_abc".into(), name: "Foo".into(), ..Default::default() },
        ];
        let merged = merge(registry, winget);
        assert_eq!(merged.len(), 3);
        let magpie = &merged[0];
        assert_eq!(magpie.fingerprint, "arp:user:Magpie");
        assert_eq!(magpie.source_id, "newdee.Magpie");
        assert_eq!(magpie.available_version.as_deref(), Some("0.6.18"));
        assert_eq!(magpie.publisher, "Pub", "registry details are kept");
        assert_eq!(merged[1].publisher, "Pub");
    }

    #[test]
    fn unmatched_entries_on_both_sides_are_kept() {
        let registry = vec![reg("arp:user:A", "A", "1")];
        let winget = vec![wg("X.Y", "Store only", "2", None)];
        let merged = merge(registry, winget);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|p| p.fingerprint == "winget:X.Y"));
        assert!(merged.iter().any(|p| p.fingerprint == "arp:user:A"));
    }

    #[test]
    fn same_name_prefers_same_version_and_truncated_names_match() {
        let registry = vec![reg("arp:machine32:Tool", "Tool", "1.0"), reg("arp:machine64:Tool", "Tool", "2.0")];
        let merged = merge(registry, vec![wg("Vendor.Tool", "Tool", "2.0", Some("2.1"))]);
        let matched = merged.iter().find(|p| p.source_id == "Vendor.Tool").unwrap();
        assert_eq!(matched.fingerprint, "arp:machine64:Tool");

        let registry = vec![reg("arp:user:Long", "A very long application name", "3")];
        let merged = merge(registry, vec![wg("Long.App", "A very long appl…", "3", None)]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].source_id, "Long.App");
    }

    fn choco(id: &str, version: &str, available: Option<&str>, owns: &[&str]) -> Package {
        Package {
            fingerprint: format!("choco:{id}"),
            name: id.into(),
            installed_version: version.into(),
            available_version: available.map(Into::into),
            source: SourceKind::Chocolatey,
            source_id: id.into(),
            owns: owns.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn managed_packages_take_over_their_registry_entries() {
        let registry = vec![
            reg("arp:machine32:{YARN}", "Yarn", "1.22.22"),
            reg("arp:user:{PY}", "Python 3.13.17", "3.13.17150.0"),
        ];
        // WinGet matched Python too; Chocolatey installed it, so it wins.
        let merged = merge(registry, vec![wg("Python.Python.3.13", "Python 3.13.17", "3.13.17150.0", Some("3.13.18"))]);
        let attached = attach(
            merged,
            vec![
                choco("yarn", "1.22.22", Some("1.22.23"), &["arp:machine32:{YARN}"]),
                choco("python313", "3.13.17", None, &["arp:user:{PY}", "arp:machine64:{HIDDEN}"]),
                choco("portable", "2.0", None, &[]),
            ],
        );
        assert_eq!(attached.len(), 3);
        let yarn = attached.iter().find(|p| p.fingerprint == "arp:machine32:{YARN}").unwrap();
        assert_eq!((yarn.source, yarn.source_id.as_str()), (SourceKind::Chocolatey, "yarn"));
        assert_eq!(yarn.available_version.as_deref(), Some("1.22.23"));
        assert_eq!(yarn.publisher, "Pub", "registry details are kept");
        let python = attached.iter().find(|p| p.fingerprint == "arp:user:{PY}").unwrap();
        assert_eq!(python.source_id, "python313");
        assert_eq!(python.installed_version, "3.13.17");
        assert_eq!(python.available_version, None, "WinGet's offer no longer applies");
        assert!(attached.iter().any(|p| p.fingerprint == "choco:portable"));
    }

    #[test]
    fn registry_only_when_winget_missing() {
        let merged = merge(vec![reg("arp:user:A", "A", "1")], vec![]);
        assert_eq!(merged.len(), 1);
    }
}
