//! Which apps a page shows, in which order, and the sidebar counts. Kept
//! free of Slint types so it can be tested.

use am_core::settings::SortMode;
use am_core::{ResolvedApp, SourceKind};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Installed,
    Updates,
    Ignored,
    Other,
}

impl Page {
    pub fn parse(s: &str) -> Page {
        match s {
            "installed" => Page::Installed,
            "updates" => Page::Updates,
            "ignored" => Page::Ignored,
            _ => Page::Other,
        }
    }
}

/// The sources in the filter, in order. GitHub follows them while it is
/// turned on, then the apps without an update source.
pub const FILTER_SOURCES: [SourceKind; 6] = [
    SourceKind::WinGet,
    SourceKind::Scoop,
    SourceKind::Chocolatey,
    SourceKind::Cargo,
    SourceKind::Npm,
    SourceKind::Pip,
];

/// Which apps Installed and Updates show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    /// Sources the user turned off in the filter.
    pub hidden: HashSet<SourceKind>,
    /// Apps without an update source (off by default: nothing to track).
    pub untracked: bool,
}

impl Filter {
    pub fn shows(&self, app: &ResolvedApp) -> bool {
        match filter_kind(app) {
            SourceKind::Local => self.untracked,
            kind => !self.hidden.contains(&kind),
        }
    }

    /// Whether it differs from the default (every source, no untracked).
    pub fn changed(&self) -> bool {
        !self.hidden.is_empty() || self.untracked
    }
}

/// The filter entry an app belongs to: Store apps count as WinGet, apps
/// without an update source as Local.
pub fn filter_kind(app: &ResolvedApp) -> SourceKind {
    match app.target.kind() {
        SourceKind::MsStore => SourceKind::WinGet,
        kind => kind,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Installed and Updates as the filter shows them.
    pub installed: usize,
    pub updates: usize,
    pub ignored: usize,
    /// Apps per filter entry (hidden apps left out), whatever the filter.
    pub sources: HashMap<SourceKind, usize>,
}

/// One entry of the filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceEntry {
    pub kind: SourceKind,
    pub count: usize,
    pub shown: bool,
}

/// The filter's entries: the package managers that are available or still
/// have apps (WinGet always), GitHub while it is on, and the apps without
/// an update source.
pub fn source_entries(
    counts: &Counts,
    available: &HashMap<SourceKind, bool>,
    github: bool,
    filter: &Filter,
) -> Vec<SourceEntry> {
    let count = |kind| counts.sources.get(&kind).copied().unwrap_or(0);
    let mut kinds: Vec<SourceKind> = FILTER_SOURCES
        .into_iter()
        .filter(|&k| k == SourceKind::WinGet || available.get(&k).copied().unwrap_or(false) || count(k) > 0)
        .collect();
    if github || count(SourceKind::GitHub) > 0 {
        kinds.push(SourceKind::GitHub);
    }
    kinds.push(SourceKind::Local);
    kinds
        .into_iter()
        .map(|kind| SourceEntry {
            kind,
            count: count(kind),
            shown: if kind == SourceKind::Local { filter.untracked } else { !filter.hidden.contains(&kind) },
        })
        .collect()
}

fn on_page(app: &ResolvedApp, page: Page, filter: &Filter) -> bool {
    match page {
        Page::Installed | Page::Other => filter.shows(app),
        Page::Updates => app.has_update && filter.shows(app),
        Page::Ignored => app.ignored || app.over.hidden,
    }
}

pub fn counts(apps: &[ResolvedApp], filter: &Filter) -> Counts {
    let mut c = Counts::default();
    for a in apps {
        if a.ignored || a.over.hidden {
            c.ignored += 1;
        }
        if a.over.hidden {
            continue;
        }
        *c.sources.entry(filter_kind(a)).or_default() += 1;
        if filter.shows(a) {
            c.installed += 1;
            c.updates += a.has_update as usize;
        }
    }
    c
}

fn matches_search(app: &ResolvedApp, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    [app.name.as_str(), app.package.publisher.as_str(), app.package.source_id.as_str(), &app.target.id()]
        .iter()
        .any(|h| h.to_lowercase().contains(needle))
}

/// Indices into `apps` for the page, search and sort.
pub fn select(
    apps: &[ResolvedApp],
    page: Page,
    search: &str,
    sort: SortMode,
    show_hidden: bool,
    filter: &Filter,
) -> Vec<usize> {
    let needle = search.trim().to_lowercase();
    let mut idx: Vec<usize> = apps
        .iter()
        .enumerate()
        .filter(|(_, a)| page == Page::Ignored || show_hidden || !a.over.hidden)
        .filter(|(_, a)| on_page(a, page, filter) && matches_search(a, &needle))
        .map(|(i, _)| i)
        .collect();
    let name = |a: &ResolvedApp| a.name.to_lowercase();
    idx.sort_by(|&x, &y| {
        let (a, b) = (&apps[x], &apps[y]);
        let primary = match sort {
            SortMode::UpdatesFirst => b.has_update.cmp(&a.has_update),
            SortMode::Name | SortMode::Version => Ordering::Equal,
            SortMode::Publisher => {
                let (pa, pb) = (a.package.publisher.to_lowercase(), b.package.publisher.to_lowercase());
                // Apps without a publisher go last.
                pa.is_empty().cmp(&pb.is_empty()).then(pa.cmp(&pb))
            }
            SortMode::Source => a.target.kind().label().cmp(b.target.kind().label()),
        };
        primary.then_with(|| name(a).cmp(&name(b)))
    });
    idx
}

pub fn sort_from_index(i: i32) -> SortMode {
    match i {
        1 => SortMode::Name,
        2 => SortMode::Publisher,
        3 => SortMode::Source,
        _ => SortMode::UpdatesFirst,
    }
}

pub fn sort_to_index(s: SortMode) -> i32 {
    match s {
        SortMode::UpdatesFirst | SortMode::Version => 0,
        SortMode::Name => 1,
        SortMode::Publisher => 2,
        SortMode::Source => 3,
    }
}

/// First letter or digit of a name, for the avatar.
pub fn initial(name: &str) -> String {
    name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into())
}

/// A stable colour per app name.
pub fn tint(name: &str) -> (u8, u8, u8) {
    const PALETTE: [(u8, u8, u8); 12] = [
        (0x0F, 0x6C, 0xBD),
        (0x87, 0x64, 0xB8),
        (0xC2, 0x39, 0xB3),
        (0xE3, 0x00, 0x8C),
        (0xCA, 0x50, 0x10),
        (0x49, 0x82, 0x05),
        (0x03, 0x83, 0x87),
        (0x4F, 0x6B, 0xED),
        (0x98, 0x6F, 0x0B),
        (0x00, 0x99, 0xBC),
        (0xB1, 0x46, 0xC2),
        (0xD1, 0x34, 0x38),
    ];
    let h = name.to_lowercase().bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    PALETTE[(h % PALETTE.len() as u32) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::identity::resolve;
    use am_core::{Override, Package, UpdatePolicy};

    fn app(name: &str, source: SourceKind, available: Option<&str>, ov: Override) -> ResolvedApp {
        let p = Package {
            fingerprint: format!("fp:{name}"),
            name: name.into(),
            installed_version: "1.0".into(),
            available_version: available.map(Into::into),
            source,
            source_id: if source == SourceKind::Local { String::new() } else { format!("Vendor.{name}") },
            ..Default::default()
        };
        resolve(&p, &ov, None, None, false)
    }

    fn sample() -> Vec<ResolvedApp> {
        vec![
            app("zeta", SourceKind::WinGet, Some("2.0"), Override::default()),
            app("Alpha", SourceKind::Local, None, Override::default()),
            app("beta", SourceKind::WinGet, None, Override::default()),
            app("Hidden", SourceKind::WinGet, Some("2.0"), Override { hidden: true, ..Default::default() }),
            app("tsc", SourceKind::Npm, None, Override::default()),
            app(
                "Ignored",
                SourceKind::WinGet,
                Some("2.0"),
                Override { policy: UpdatePolicy::Ignore, ..Default::default() },
            ),
        ]
    }

    #[test]
    fn counts_follow_the_filter() {
        let apps = sample();
        let c = counts(&apps, &Filter::default());
        // Alpha has no update source: not shown by default.
        assert_eq!((c.installed, c.updates, c.ignored), (4, 1, 2));
        assert_eq!(c.sources, HashMap::from([(SourceKind::WinGet, 3), (SourceKind::Npm, 1), (SourceKind::Local, 1)]));
        let all = Filter { untracked: true, ..Default::default() };
        assert_eq!(counts(&apps, &all).installed, 5);
        let no_winget = Filter { hidden: HashSet::from([SourceKind::WinGet]), untracked: true };
        let c = counts(&apps, &no_winget);
        assert_eq!((c.installed, c.updates), (2, 0));
    }

    #[test]
    fn filter_entries() {
        let c = counts(&sample(), &Filter::default());
        let available = HashMap::from([(SourceKind::Scoop, true), (SourceKind::Chocolatey, false)]);
        let filter = Filter { hidden: HashSet::from([SourceKind::Npm]), untracked: false };
        let entries = source_entries(&c, &available, true, &filter);
        let shown: Vec<(SourceKind, usize, bool)> = entries.iter().map(|e| (e.kind, e.count, e.shown)).collect();
        // WinGet always; Scoop because it is installed; npm because it has
        // apps; Chocolatey, cargo and pip are neither. GitHub is on.
        assert_eq!(
            shown,
            [
                (SourceKind::WinGet, 3, true),
                (SourceKind::Scoop, 0, true),
                (SourceKind::Npm, 1, false),
                (SourceKind::GitHub, 0, true),
                (SourceKind::Local, 1, false),
            ]
        );
        let entries = source_entries(&c, &available, false, &filter);
        assert!(!entries.iter().any(|e| e.kind == SourceKind::GitHub));
    }

    #[test]
    fn pages_search_and_sort() {
        let apps = sample();
        let names = |idx: Vec<usize>| idx.into_iter().map(|i| apps[i].name.clone()).collect::<Vec<_>>();
        let all = Filter { untracked: true, ..Default::default() };
        let default = Filter::default();
        assert_eq!(
            names(select(&apps, Page::Installed, "", SortMode::UpdatesFirst, false, &all)),
            ["zeta", "Alpha", "beta", "Ignored", "tsc"]
        );
        assert_eq!(
            names(select(&apps, Page::Installed, "", SortMode::Name, false, &default)),
            ["beta", "Ignored", "tsc", "zeta"]
        );
        let only_npm = Filter { hidden: HashSet::from([SourceKind::WinGet]), untracked: false };
        assert_eq!(names(select(&apps, Page::Installed, "", SortMode::Name, false, &only_npm)), ["tsc"]);
        assert_eq!(names(select(&apps, Page::Updates, "", SortMode::Name, false, &default)), ["zeta"]);
        assert!(select(&apps, Page::Updates, "", SortMode::Name, false, &only_npm).is_empty());
        // Ignored & hidden lists everything, whatever the filter.
        assert_eq!(names(select(&apps, Page::Ignored, "", SortMode::Name, false, &only_npm)), ["Hidden", "Ignored"]);
        assert_eq!(names(select(&apps, Page::Installed, "vendor.BE", SortMode::Name, false, &default)), ["beta"]);
        assert_eq!(select(&apps, Page::Installed, "", SortMode::Name, true, &all).len(), 6);
    }

    #[test]
    fn avatar_helpers() {
        assert_eq!(initial("7-Zip"), "7");
        assert_eq!(initial("  (x86) app"), "X");
        assert_eq!(initial("…"), "?");
        assert_eq!(tint("Magpie"), tint("magpie"));
        for i in 0..4 {
            assert_eq!(sort_to_index(sort_from_index(i)), i);
        }
    }
}
