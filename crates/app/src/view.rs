//! Which apps a page shows, in which order, and the sidebar counts. Kept
//! free of Slint types so it can be tested.

use am_core::settings::SortMode;
use am_core::{ResolvedApp, SourceKind, UpdateTarget};
use std::cmp::Ordering;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Installed,
    Updates,
    GitHub,
    Ignored,
    /// Apps updated through one package manager (see [`NAV_SOURCES`]).
    Source(SourceKind),
    Local,
    Other,
}

/// The package managers in the sidebar's Sources section, in order.
pub const NAV_SOURCES: [SourceKind; 6] = [
    SourceKind::WinGet,
    SourceKind::Scoop,
    SourceKind::Chocolatey,
    SourceKind::Cargo,
    SourceKind::Npm,
    SourceKind::Pip,
];

/// The page id of a source, e.g. `src-chocolatey`.
pub fn source_page(kind: SourceKind) -> String {
    format!("src-{}", kind.label().to_lowercase().replace(' ', "-"))
}

impl Page {
    pub fn parse(s: &str) -> Page {
        match s {
            "installed" => Page::Installed,
            "updates" => Page::Updates,
            "github" => Page::GitHub,
            "ignored" => Page::Ignored,
            "src-local" => Page::Local,
            _ => NAV_SOURCES.into_iter().find(|k| source_page(*k) == s).map(Page::Source).unwrap_or(Page::Other),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub installed: usize,
    pub updates: usize,
    pub github: usize,
    pub ignored: usize,
    pub local: usize,
    /// Apps per package manager.
    pub sources: HashMap<SourceKind, usize>,
}

/// The sidebar source an app belongs to: Store apps count as WinGet.
fn nav_kind(app: &ResolvedApp) -> SourceKind {
    match app.target.kind() {
        SourceKind::MsStore => SourceKind::WinGet,
        kind => kind,
    }
}

/// One entry of the sidebar's Sources section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceNav {
    pub kind: SourceKind,
    pub page: String,
    pub count: usize,
    pub available: bool,
}

/// The Sources section: WinGet always (dimmed when missing), every other
/// package manager when it is installed or still has apps.
pub fn source_nav(counts: &Counts, available: &HashMap<SourceKind, bool>) -> Vec<SourceNav> {
    NAV_SOURCES
        .into_iter()
        .map(|kind| SourceNav {
            kind,
            page: source_page(kind),
            count: counts.sources.get(&kind).copied().unwrap_or(0),
            available: available.get(&kind).copied().unwrap_or(kind == SourceKind::WinGet),
        })
        .filter(|s| s.kind == SourceKind::WinGet || s.available || s.count > 0)
        .collect()
}

fn on_page(app: &ResolvedApp, page: Page) -> bool {
    match page {
        Page::Installed | Page::Other => true,
        Page::Updates => app.has_update,
        Page::GitHub => app.target.kind() == SourceKind::GitHub,
        Page::Ignored => app.ignored || app.over.hidden,
        Page::Source(kind) => nav_kind(app) == kind,
        Page::Local => app.target == UpdateTarget::None,
    }
}

pub fn counts(apps: &[ResolvedApp]) -> Counts {
    let mut c = Counts::default();
    for a in apps {
        if a.ignored || a.over.hidden {
            c.ignored += 1;
        }
        if a.over.hidden {
            continue;
        }
        c.installed += 1;
        c.updates += a.has_update as usize;
        c.github += (a.target.kind() == SourceKind::GitHub) as usize;
        if NAV_SOURCES.contains(&nav_kind(a)) {
            *c.sources.entry(nav_kind(a)).or_default() += 1;
        }
        c.local += (a.target == UpdateTarget::None) as usize;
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
pub fn select(apps: &[ResolvedApp], page: Page, search: &str, sort: SortMode, show_hidden: bool) -> Vec<usize> {
    let needle = search.trim().to_lowercase();
    let mut idx: Vec<usize> = apps
        .iter()
        .enumerate()
        .filter(|(_, a)| page == Page::Ignored || show_hidden || !a.over.hidden)
        .filter(|(_, a)| on_page(a, page) && matches_search(a, &needle))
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
    fn counts_exclude_hidden() {
        let c = counts(&sample());
        assert_eq!((c.installed, c.updates, c.github, c.ignored, c.local), (5, 1, 0, 2, 1));
        assert_eq!(c.sources, HashMap::from([(SourceKind::WinGet, 3), (SourceKind::Npm, 1)]));
    }

    #[test]
    fn source_pages_and_nav() {
        for kind in NAV_SOURCES {
            assert_eq!(Page::parse(&source_page(kind)), Page::Source(kind));
        }
        assert_eq!(source_page(SourceKind::Chocolatey), "src-chocolatey");
        assert_eq!(Page::parse("src-local"), Page::Local);

        let c = counts(&sample());
        let available = HashMap::from([(SourceKind::Scoop, true), (SourceKind::Chocolatey, false)]);
        let nav = source_nav(&c, &available);
        let shown: Vec<(SourceKind, usize, bool)> = nav.iter().map(|s| (s.kind, s.count, s.available)).collect();
        // WinGet always; Scoop because it is installed; npm because it has
        // apps; Chocolatey, cargo and pip are neither.
        assert_eq!(shown, [(SourceKind::WinGet, 3, true), (SourceKind::Scoop, 0, true), (SourceKind::Npm, 1, false)]);
    }

    #[test]
    fn pages_search_and_sort() {
        let apps = sample();
        let names = |idx: Vec<usize>| idx.into_iter().map(|i| apps[i].name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(select(&apps, Page::Installed, "", SortMode::UpdatesFirst, false)),
            ["zeta", "Alpha", "beta", "Ignored", "tsc"]
        );
        assert_eq!(
            names(select(&apps, Page::Installed, "", SortMode::Name, false)),
            ["Alpha", "beta", "Ignored", "tsc", "zeta"]
        );
        assert_eq!(names(select(&apps, Page::Source(SourceKind::Npm), "", SortMode::Name, false)), ["tsc"]);
        assert_eq!(
            names(select(&apps, Page::Source(SourceKind::WinGet), "", SortMode::Name, false)),
            ["beta", "Ignored", "zeta"]
        );
        assert_eq!(names(select(&apps, Page::Updates, "", SortMode::Name, false)), ["zeta"]);
        assert_eq!(names(select(&apps, Page::Ignored, "", SortMode::Name, false)), ["Hidden", "Ignored"]);
        assert_eq!(names(select(&apps, Page::Local, "", SortMode::Name, false)), ["Alpha"]);
        assert_eq!(names(select(&apps, Page::Installed, "vendor.BE", SortMode::Name, false)), ["beta"]);
        assert_eq!(select(&apps, Page::Installed, "", SortMode::Name, true).len(), 6);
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
