//! What a toast after a scheduled check says.

use am_sources::engine::CheckReport;
use std::collections::HashSet;

/// "a, b and c", "a, b, c and 4 more".
pub fn names(list: &[String]) -> String {
    const SHOWN: usize = 3;
    match list.len() {
        0 => String::new(),
        1 => list[0].clone(),
        n if n <= SHOWN => format!("{} and {}", list[..n - 1].join(", "), list[n - 1]),
        n => format!("{} and {} more", list[..SHOWN].join(", "), n - SHOWN),
    }
}

/// Title and text for a toast, or `None` when there is nothing new.
/// `seen` holds the updates already announced (`fingerprint@version`), so
/// each one is announced once.
pub fn summary(report: &CheckReport, seen: &mut HashSet<String>) -> Option<(String, String)> {
    let new: Vec<String> = report
        .available
        .iter()
        .filter(|(fp, _, version)| seen.insert(format!("{fp}@{version}")))
        .map(|(_, name, _)| name.clone())
        .collect();
    let auto = &report.auto;
    let mut lines = Vec::new();
    if !auto.updated.is_empty() {
        lines.push(format!("Updated: {}.", names(&auto.updated)));
    }
    if !auto.pending.is_empty() {
        lines.push(format!("Restart to finish: {}.", names(&auto.pending)));
    }
    if !auto.failed.is_empty() {
        lines.push(format!("Failed: {}.", names(&auto.failed)));
    }
    if !new.is_empty() {
        lines.push(format!("Available: {}.", names(&new)));
    }
    let title = if !auto.failed.is_empty() {
        "Some updates failed".to_string()
    } else if !auto.updated.is_empty() || !auto.pending.is_empty() {
        let n = auto.updated.len() + auto.pending.len();
        if n == 1 { "1 app updated".to_string() } else { format!("{n} apps updated") }
    } else if !new.is_empty() {
        match report.available.len() {
            1 => "1 update available".to_string(),
            n => format!("{n} updates available"),
        }
    } else {
        return None;
    };
    Some((title, lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_sources::engine::UpdateReport;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn available(apps: &[(&str, &str)]) -> Vec<(String, String, String)> {
        apps.iter().map(|(name, v)| (format!("fp:{name}"), name.to_string(), v.to_string())).collect()
    }

    #[test]
    fn name_lists() {
        assert_eq!(names(&s(&["a"])), "a");
        assert_eq!(names(&s(&["a", "b"])), "a and b");
        assert_eq!(names(&s(&["a", "b", "c"])), "a, b and c");
        assert_eq!(names(&s(&["a", "b", "c", "d", "e"])), "a, b, c and 2 more");
    }

    #[test]
    fn new_updates_are_announced_once() {
        let mut seen = HashSet::new();
        let report =
            CheckReport { available: available(&[("Affinity", "3.3"), ("pip", "26.3.1")]), ..Default::default() };
        let (title, text) = summary(&report, &mut seen).unwrap();
        assert_eq!(title, "2 updates available");
        assert_eq!(text, "Available: Affinity and pip.");
        assert_eq!(summary(&report, &mut seen), None, "nothing new on the next check");

        // A newer version of one app is new again; the title counts all.
        let report =
            CheckReport { available: available(&[("Affinity", "3.4"), ("pip", "26.3.1")]), ..Default::default() };
        assert_eq!(summary(&report, &mut seen).unwrap(), ("2 updates available".into(), "Available: Affinity.".into()));
    }

    #[test]
    fn automatic_installs() {
        let mut seen = HashSet::new();
        let report = CheckReport {
            available: available(&[("Android Studio", "2026.2")]),
            auto: UpdateReport { updated: s(&["pip"]), pending: s(&["Proton Pass"]), failed: vec![] },
        };
        let (title, text) = summary(&report, &mut seen).unwrap();
        assert_eq!(title, "2 apps updated");
        assert_eq!(text, "Updated: pip.\nRestart to finish: Proton Pass.\nAvailable: Android Studio.");

        let report =
            CheckReport { auto: UpdateReport { failed: s(&["Magpie"]), ..Default::default() }, ..Default::default() };
        assert_eq!(summary(&report, &mut seen).unwrap(), ("Some updates failed".into(), "Failed: Magpie.".into()));
    }
}
