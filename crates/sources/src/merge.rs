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

    #[test]
    fn registry_only_when_winget_missing() {
        let merged = merge(vec![reg("arp:user:A", "A", "1")], vec![]);
        assert_eq!(merged.len(), 1);
    }
}
