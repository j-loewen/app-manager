//! Which apps a page shows, in which order, and the sidebar counts. Kept
//! free of Slint types so it can be tested.

use am_core::settings::SortMode;
use am_core::{ResolvedApp, SourceKind, UpdateTarget};
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Installed,
    Updates,
    GitHub,
    Ignored,
    WinGet,
    Scoop,
    Chocolatey,
    Local,
    Other,
}

impl Page {
    pub fn parse(s: &str) -> Page {
        match s {
            "installed" => Page::Installed,
            "updates" => Page::Updates,
            "github" => Page::GitHub,
            "ignored" => Page::Ignored,
            "src-winget" => Page::WinGet,
            "src-scoop" => Page::Scoop,
            "src-choco" => Page::Chocolatey,
            "src-local" => Page::Local,
            _ => Page::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub installed: usize,
    pub updates: usize,
    pub github: usize,
    pub ignored: usize,
    pub winget: usize,
    pub scoop: usize,
    pub choco: usize,
    pub local: usize,
}

fn is_winget(app: &ResolvedApp) -> bool {
    matches!(app.target, UpdateTarget::WinGet { .. } | UpdateTarget::MsStore { .. })
}

fn on_page(app: &ResolvedApp, page: Page) -> bool {
    match page {
        Page::Installed | Page::Other => true,
        Page::Updates => app.has_update,
        Page::GitHub => app.target.kind() == SourceKind::GitHub,
        Page::Ignored => app.ignored || app.over.hidden,
        Page::WinGet => is_winget(app),
        Page::Scoop => app.target.kind() == SourceKind::Scoop,
        Page::Chocolatey => app.target.kind() == SourceKind::Chocolatey,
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
        c.winget += is_winget(a) as usize;
        c.scoop += (a.target.kind() == SourceKind::Scoop) as usize;
        c.choco += (a.target.kind() == SourceKind::Chocolatey) as usize;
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
        assert_eq!(
            c,
            Counts { installed: 4, updates: 1, github: 0, ignored: 2, winget: 3, local: 1, ..Default::default() }
        );
    }

    #[test]
    fn pages_search_and_sort() {
        let apps = sample();
        let names = |idx: Vec<usize>| idx.into_iter().map(|i| apps[i].name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(select(&apps, Page::Installed, "", SortMode::UpdatesFirst, false)),
            ["zeta", "Alpha", "beta", "Ignored"]
        );
        assert_eq!(
            names(select(&apps, Page::Installed, "", SortMode::Name, false)),
            ["Alpha", "beta", "Ignored", "zeta"]
        );
        assert_eq!(names(select(&apps, Page::Updates, "", SortMode::Name, false)), ["zeta"]);
        assert_eq!(names(select(&apps, Page::Ignored, "", SortMode::Name, false)), ["Hidden", "Ignored"]);
        assert_eq!(names(select(&apps, Page::Local, "", SortMode::Name, false)), ["Alpha"]);
        assert_eq!(names(select(&apps, Page::Installed, "vendor.BE", SortMode::Name, false)), ["beta"]);
        assert_eq!(select(&apps, Page::Installed, "", SortMode::Name, true).len(), 5);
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
