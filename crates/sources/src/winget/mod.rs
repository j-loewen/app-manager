//! WinGet through its command line. The table parser lives in [`table`] so
//! the COM API can replace the CLI later without touching the rest.

pub mod table;

use crate::process::{self, CmdOutput};
use am_core::source::{InstallOptions, PackageSource, ProgressFn, Scope, SearchHit, report};
use am_core::{Package, SourceKind};
use async_trait::async_trait;
use std::time::Duration;

const LIST_TIMEOUT: Duration = Duration::from_secs(180);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(60 * 30);

#[derive(Clone, Debug)]
pub struct WinGet {
    program: String,
}

impl Default for WinGet {
    fn default() -> Self {
        WinGet { program: "winget".into() }
    }
}

/// Maps a WinGet `ARP\…` or `MSIX\…` id to the fingerprint App Manager uses,
/// so registry entries found by WinGet and by the registry scan agree.
pub fn fingerprint_for_id(id: &str) -> Option<String> {
    if let Some(rest) = id.strip_prefix("ARP\\") {
        let mut parts = rest.splitn(3, '\\');
        let (scope, arch, key) = (parts.next()?, parts.next()?, parts.next()?);
        let scope = match (scope, arch) {
            ("Machine", "X86") => "machine32",
            ("Machine", _) => "machine64",
            _ => "user",
        };
        return Some(format!("arp:{scope}:{key}"));
    }
    if let Some(full) = id.strip_prefix("MSIX\\") {
        return Some(format!("msix:{}", msix_family(full)));
    }
    None
}

/// `Name_Version_Arch_ResourceId_PublisherId` → `Name_PublisherId`, which
/// stays the same across updates.
pub fn msix_family(full_name: &str) -> String {
    let parts: Vec<&str> = full_name.split('_').collect();
    if parts.len() >= 5 { format!("{}_{}", parts[0], parts[parts.len() - 1]) } else { full_name.to_string() }
}

/// Converts the rows of `winget list` into packages. Matched packages get a
/// provisional `winget:<id>` fingerprint; the engine moves them onto the
/// registry entry they belong to.
pub fn packages_from_list(table: &table::Table) -> Vec<Package> {
    let n = table.headers.len();
    if n < 3 {
        return Vec::new();
    }
    // Name, Id, Version, [Available], [Source]
    let (avail_col, source_col) = match n {
        3 => (None, None),
        4 => {
            let last_has_digits = table.rows.iter().any(|r| r[3].chars().any(|c| c.is_ascii_digit()));
            if last_has_digits { (Some(3), None) } else { (None, Some(3)) }
        }
        _ => (Some(3), Some(n - 1)),
    };
    table
        .rows
        .iter()
        .filter(|r| !r[1].is_empty() && !r[1].contains(' '))
        .map(|r| {
            let (name, id, version) = (r[0].clone(), r[1].clone(), r[2].clone());
            let available = avail_col.map(|c| r[c].clone()).filter(|v| !v.is_empty());
            let source = source_col.map(|c| r[c].to_ascii_lowercase()).unwrap_or_default();
            if let Some(fp) = fingerprint_for_id(&id) {
                return Package { fingerprint: fp, name, installed_version: version, ..Default::default() };
            }
            let truncated = id.ends_with('…');
            let kind = match source.as_str() {
                _ if truncated => SourceKind::Local,
                "msstore" => SourceKind::MsStore,
                "" => SourceKind::Local,
                _ => SourceKind::WinGet,
            };
            Package {
                fingerprint: format!("winget:{}", id.trim_end_matches('…')),
                name,
                installed_version: version,
                available_version: if kind == SourceKind::Local { None } else { available },
                source: kind,
                source_id: if kind == SourceKind::Local { String::new() } else { id },
                ..Default::default()
            }
        })
        .collect()
}

impl WinGet {
    async fn run(&self, args: &[&str], timeout: Duration) -> anyhow::Result<CmdOutput> {
        process::run(&self.program, args, timeout).await
    }

    async fn run_with_progress(&self, args: &[&str], what: &str, progress: &ProgressFn) -> anyhow::Result<CmdOutput> {
        let mut steps = Steps::new(what, progress.clone());
        process::run_streaming(&self.program, args, INSTALL_TIMEOUT, move |line| steps.line(line)).await
    }

    /// Updates several packages in one run with administrator rights, so
    /// Windows asks once instead of once per installer. `progress[i]`
    /// follows `ids[i]`. Returns one result per id.
    pub async fn update_elevated(&self, ids: &[String], progress: &[ProgressFn]) -> Vec<anyhow::Result<()>> {
        let log = std::env::temp_dir().join(format!("app-manager-winget-{}.log", std::process::id()));
        let mut steps: Vec<Steps> = progress.iter().map(|p| Steps::new("WinGet", p.clone())).collect();
        for step in &mut steps {
            step.report("Waiting for administrator approval…", None);
        }
        let mut current: Option<usize> = None;
        let on_line = |line: &str| {
            if let Some(id) = line.strip_prefix(BATCH_START) {
                current = ids.iter().position(|i| i == id.trim());
                if let Some(step) = current.and_then(|i| steps.get_mut(i)) {
                    step.report(&format!("Updating {} with WinGet…", id.trim()), None);
                }
            } else if !line.starts_with(BATCH_END)
                && let Some(step) = current.and_then(|i| steps.get_mut(i))
            {
                step.line(line);
            }
        };
        let script = batch_script(&self.program, ids);
        let timeout = INSTALL_TIMEOUT * ids.len().max(1) as u32;
        match process::run_elevated_script(&script, &log, timeout, on_line).await {
            Ok(out) => split_batch(&out.stdout, ids)
                .into_iter()
                .zip(ids)
                .map(|(part, id)| match part {
                    Some(out) => {
                        tracing::info!("winget upgrade {id} (elevated): exit {:?}: {}", out.code, out.tail(3));
                        check(&out, "upgrade")
                    }
                    None => Err(anyhow::anyhow!("WinGet did not get to {id}")),
                })
                .collect(),
            Err(e) => {
                let message = format!("{e:#}");
                ids.iter().map(|_| Err(anyhow::anyhow!(message.clone()))).collect()
            }
        }
    }

    /// Adds a blocking pin so `winget upgrade --all` skips the package.
    pub async fn pin(&self, id: &str) -> anyhow::Result<()> {
        let out = self
            .run(
                &[
                    "pin",
                    "add",
                    "--id",
                    id,
                    "--exact",
                    "--blocking",
                    "--force",
                    "--disable-interactivity",
                    "--accept-source-agreements",
                ],
                LIST_TIMEOUT,
            )
            .await?;
        anyhow::ensure!(out.success(), "winget pin failed: {}", out.tail(2));
        Ok(())
    }

    pub async fn unpin(&self, id: &str) -> anyhow::Result<()> {
        let out = self.run(&["pin", "remove", "--id", id, "--exact", "--disable-interactivity"], LIST_TIMEOUT).await?;
        anyhow::ensure!(out.success(), "winget pin remove failed: {}", out.tail(2));
        Ok(())
    }
}

/// The rows of a `winget search` table, best matches first. WinGet itself
/// sorts by id, so an exact name match can come after dozens of tag matches.
/// Truncated ids (ending in `…`) cannot be installed and are left out.
pub fn search_hits(table: &table::Table, query: &str) -> Vec<SearchHit> {
    let q = query.trim().to_lowercase();
    let mut hits: Vec<(u8, SearchHit)> = table
        .rows
        .iter()
        .filter_map(|row| {
            let id = row.get(1)?.clone();
            if id.is_empty() || id.ends_with('…') {
                return None;
            }
            let name = row.first().cloned().unwrap_or_default();
            // The last column is the source, unless it is the "Match" column
            // ("Tag: editor"), which shows up when only one source answers.
            let source = match row.last() {
                Some(last) if row.len() >= 4 && !last.contains(':') && !last.contains(' ') => last.clone(),
                _ => String::new(),
            };
            let (n, i) = (name.to_lowercase(), id.to_lowercase());
            let rank = if n == q {
                0
            } else if i == q || i.rsplit('.').next() == Some(q.as_str()) {
                1
            } else if n.starts_with(&q) {
                2
            } else if n.contains(&q) {
                3
            } else if i.contains(&q) {
                4
            } else {
                5
            };
            let version = row.get(2).cloned().unwrap_or_default();
            Some((rank, SearchHit { id, name, version, source }))
        })
        .collect();
    // Within a rank, the shorter name is the closer match ("Notepad++"
    // before "Notepad DOT Qt").
    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.name.chars().count().cmp(&b.1.name.chars().count()))
            .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
    });
    hits.into_iter().map(|(_, h)| h).collect()
}

/// The arguments of `winget install` for a new installation.
pub fn install_args(id: &str, options: &InstallOptions) -> Vec<String> {
    let mut args: Vec<String> = [
        "install",
        "--id",
        id,
        "--exact",
        "--silent",
        "--accept-package-agreements",
        "--accept-source-agreements",
        "--disable-interactivity",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match options.scope {
        Some(Scope::User) => args.extend(["--scope".into(), "user".into()]),
        Some(Scope::Machine) => args.extend(["--scope".into(), "machine".into()]),
        None => {}
    }
    if let Some(location) = &options.location {
        args.extend(["--location".into(), location.display().to_string()]);
    }
    args
}

/// WinGet's exit code when a search or id matches nothing.
/// Marks where each package's output starts and ends in a batch log.
const BATCH_START: &str = "@@app-manager start ";
const BATCH_END: &str = "@@app-manager end ";

/// The PowerShell script that upgrades `ids` one after another, marking
/// each package's output and exit code.
fn batch_script(program: &str, ids: &[String]) -> String {
    let list = ids.iter().map(|id| process::ps_quote(id)).collect::<Vec<_>>().join(",");
    format!(
        "foreach ($id in @({list})) {{ Write-Output ('{BATCH_START}' + $id); \
         & {program} upgrade --id $id --exact --silent --accept-package-agreements --accept-source-agreements \
         --disable-interactivity; Write-Output ('{BATCH_END}' + $id + ' ' + $LASTEXITCODE) }}",
        program = process::ps_quote(program)
    )
}

/// Each package's output and exit code from a batch log, in `ids` order;
/// `None` for a package the run did not finish.
fn split_batch(log: &str, ids: &[String]) -> Vec<Option<CmdOutput>> {
    let mut parts: Vec<Option<CmdOutput>> = ids.iter().map(|_| None).collect();
    let mut current: Option<(usize, String)> = None;
    for line in log.lines() {
        let line = line.trim_end();
        if let Some(id) = line.strip_prefix(BATCH_START) {
            current = ids.iter().position(|i| i == id.trim()).map(|i| (i, String::new()));
        } else if let Some(rest) = line.strip_prefix(BATCH_END) {
            let code = rest.rsplit_once(' ').and_then(|(_, c)| c.trim().parse::<i32>().ok());
            if let Some((i, text)) = current.take() {
                parts[i] = Some(CmdOutput { code, stdout: text, stderr: String::new() });
            }
        } else if let Some((_, text)) = current.as_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    parts
}

/// Turns WinGet's output into progress: the step it is at (downloading,
/// verifying, installing) and the download percentage.
struct Steps {
    what: String,
    step: String,
    progress: ProgressFn,
    percent: regex::Regex,
    size: regex::Regex,
}

impl Steps {
    fn new(what: &str, progress: ProgressFn) -> Steps {
        Steps {
            what: what.to_string(),
            step: String::new(),
            progress,
            percent: regex::Regex::new(r"(\d{1,3})\s*%").expect("valid regex"),
            size: regex::Regex::new(r"([\d.]+)\s*[KMG]B\s*/\s*([\d.]+)\s*[KMG]B").expect("valid regex"),
        }
    }

    fn report(&self, message: &str, fraction: Option<f32>) {
        report(&self.progress, message.to_string(), fraction);
    }

    fn line(&mut self, line: &str) {
        let fraction =
            self.percent.captures(line).and_then(|c| c[1].parse::<f32>().ok()).map(|p| p / 100.0).or_else(|| {
                let c = self.size.captures(line)?;
                let (a, b) = (c[1].parse::<f32>().ok()?, c[2].parse::<f32>().ok()?);
                (b > 0.0).then(|| (a / b).min(1.0))
            });
        let text = line.trim_matches(|c: char| c == '█' || c == '▒' || c.is_whitespace());
        if let Some(step) = step_of(text) {
            self.step = step.to_string();
        }
        let label = if self.step.is_empty() { format!("{}…", self.what) } else { self.step.clone() };
        if fraction.is_some() {
            self.report(&label, fraction);
        } else if step_of(text).is_some() {
            self.report(&label, None);
        } else if text.len() > 3 && !text.chars().all(|c| "-\\|/".contains(c)) {
            self.report(&format!("{}: {text}", self.what), None);
        }
    }
}

/// The step a WinGet output line starts.
fn step_of(line: &str) -> Option<&'static str> {
    let lower = line.to_lowercase();
    if lower.starts_with("downloading ") {
        Some("Downloading…")
    } else if lower.contains("verified installer hash") {
        Some("Verifying the download…")
    } else if lower.starts_with("starting package install") {
        Some("Installing…")
    } else if lower.starts_with("starting package uninstall") {
        Some("Uninstalling…")
    } else if lower.starts_with("successfully installed") || lower.starts_with("successfully uninstalled") {
        Some("Finishing…")
    } else {
        None
    }
}

const NO_PACKAGES_FOUND: i32 = 0x8A150014u32 as i32;

/// Turns a failed WinGet run into an error that says what went wrong:
/// the known exit codes as a sentence, others with the last output lines.
fn check(out: &CmdOutput, command: &str) -> anyhow::Result<()> {
    if out.success() {
        return Ok(());
    }
    let code = out.code.unwrap_or(-1);
    match crate::errors::describe(code, crate::errors::winget(code)) {
        Some(text) => anyhow::bail!("{text}"),
        None => {
            anyhow::bail!("WinGet {command} failed (exit code {}): {}", crate::errors::code_text(code), out.tail(2))
        }
    }
}

#[async_trait]
impl PackageSource for WinGet {
    fn kind(&self) -> SourceKind {
        SourceKind::WinGet
    }

    async fn is_available(&self) -> bool {
        matches!(self.run(&["--version"], Duration::from_secs(20)).await, Ok(o) if o.success())
    }

    async fn list_installed(&self) -> anyhow::Result<Vec<Package>> {
        let out = self.run(&["list", "--accept-source-agreements", "--disable-interactivity"], LIST_TIMEOUT).await?;
        let table = table::parse(&out.stdout);
        anyhow::ensure!(!table.headers.is_empty(), "could not read the output of `winget list`: {}", out.tail(2));
        Ok(packages_from_list(&table))
    }

    async fn latest_version(&self, id: &str) -> anyhow::Result<Option<String>> {
        let out = self
            .run(
                &["search", "--id", id, "--exact", "--accept-source-agreements", "--disable-interactivity"],
                LIST_TIMEOUT,
            )
            .await?;
        let table = table::parse(&out.stdout);
        Ok(table
            .rows
            .iter()
            .find(|r| r.get(1).is_some_and(|i| i.eq_ignore_ascii_case(id)))
            .and_then(|r| r.get(2).cloned())
            .filter(|v| !v.is_empty()))
    }

    async fn update(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        report(&progress, format!("Updating {id} with WinGet…"), None);
        let args = [
            "upgrade",
            "--id",
            id,
            "--exact",
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
        ];
        let out = self.run_with_progress(&args, "WinGet", &progress).await?;
        tracing::info!("winget upgrade {id}: exit {:?}: {}", out.code, out.tail(3));
        check(&out, "upgrade")
    }

    async fn install(&self, id: &str, options: &InstallOptions, progress: ProgressFn) -> anyhow::Result<()> {
        report(&progress, format!("Installing {id} with WinGet…"), None);
        let args = install_args(id, options);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.run_with_progress(&args, "WinGet", &progress).await?;
        tracing::info!("winget install {id}: exit {:?}: {}", out.code, out.tail(3));
        check(&out, "install")
    }

    async fn search(&self, query: &str) -> anyhow::Result<Vec<SearchHit>> {
        let query = query.trim();
        anyhow::ensure!(!query.is_empty(), "nothing to search for");
        let out =
            self.run(&["search", query, "--accept-source-agreements", "--disable-interactivity"], LIST_TIMEOUT).await?;
        // "No package found" is an empty result, not an error.
        if !out.success() && out.code != Some(NO_PACKAGES_FOUND) {
            check(&out, "search")?;
        }
        Ok(search_hits(&table::parse(&out.stdout), query))
    }

    async fn uninstall(&self, id: &str, progress: ProgressFn) -> anyhow::Result<()> {
        report(&progress, format!("Uninstalling {id} with WinGet…"), None);
        let args =
            ["uninstall", "--id", id, "--exact", "--silent", "--accept-source-agreements", "--disable-interactivity"];
        let out = self.run_with_progress(&args, "WinGet", &progress).await?;
        check(&out, "uninstall")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_logs_are_split_per_package() {
        let ids = ["A.One".to_string(), "B.Two".to_string(), "C.Three".to_string()];
        let script = batch_script("winget", &ids);
        assert!(script.contains("@('A.One','B.Two','C.Three')"), "{script}");
        let log = "@@app-manager start A.One\nFound A [A.One]\nSuccessfully installed\n@@app-manager end A.One 0\n\
                   @@app-manager start B.Two\nInstaller failed\n@@app-manager end B.Two -1978335215\n\
                   @@app-manager start C.Three\nDownloading https://x\n";
        let parts = split_batch(log, &ids);
        let one = parts[0].as_ref().unwrap();
        assert_eq!(one.code, Some(0));
        assert!(one.stdout.contains("Successfully installed") && !one.stdout.contains("B.Two"));
        assert_eq!(parts[1].as_ref().unwrap().code, Some(-1978335215));
        assert!(parts[2].is_none(), "not finished");
    }

    #[test]
    fn steps_from_winget_output() {
        assert_eq!(step_of("Downloading https://example.com/setup.exe"), Some("Downloading…"));
        assert_eq!(step_of("Successfully verified installer hash"), Some("Verifying the download…"));
        assert_eq!(step_of("Starting package install..."), Some("Installing…"));
        assert_eq!(step_of("Found Git [Git.Git] Version 2.47"), None);
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let progress: ProgressFn = std::sync::Arc::new(move |p| sink.lock().unwrap().push((p.message, p.fraction)));
        let mut steps = Steps::new("WinGet", progress);
        for line in ["Downloading https://x/y.exe", "  ██████▒▒▒▒  2.00 MB / 4.00 MB", "Starting package install..."]
        {
            steps.line(line);
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1], ("Downloading…".to_string(), Some(0.5)));
        assert_eq!(seen[2].0, "Installing…");
    }

    #[test]
    fn arp_and_msix_fingerprints() {
        assert_eq!(fingerprint_for_id("ARP\\User\\X64\\Magpie").as_deref(), Some("arp:user:Magpie"));
        assert_eq!(fingerprint_for_id("ARP\\Machine\\X86\\IDSN_14_0_3").as_deref(), Some("arp:machine32:IDSN_14_0_3"));
        assert_eq!(fingerprint_for_id("ARP\\Machine\\X64\\{8719}").as_deref(), Some("arp:machine64:{8719}"));
        assert_eq!(
            fingerprint_for_id("MSIX\\Microsoft.Microsoft3DViewer_7.2602.8012.0_x64__8wekyb3d8bbwe").as_deref(),
            Some("msix:Microsoft.Microsoft3DViewer_8wekyb3d8bbwe")
        );
        assert_eq!(fingerprint_for_id("newdee.Magpie"), None);
    }

    #[test]
    fn search_rows_ranked() {
        let row = |a: &str, b: &str, c: &str, d: &str, e: &str| format!("{a:<14}{b:<28}{c:<9}{d:<15}{e}\n");
        let out = [
            row("Name", "Id", "Version", "Match", "Source"),
            format!("{}\n", "-".repeat(72)),
            row("AkelPad", "AkelPad.AkelPad", "4.9.9", "Tag: notepad", "winget"),
            row("Notepad Next", "dail8859.NotepadNext", "0.15", "Tag: notepad", "winget"),
            row("Notepad++", "Notepad++.Notepad++", "8.8", "", "winget"),
            row("Cut off", "Some.Very.Long…", "1.0", "", "winget"),
        ]
        .concat();
        let hits = search_hits(&table::parse(&out), "Notepad++");
        let ids: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, ["Notepad++.Notepad++", "AkelPad.AkelPad", "dail8859.NotepadNext"]);
        assert_eq!(hits[0].source, "winget");
        assert_eq!(hits[0].version, "8.8");

        let hits = search_hits(&table::parse(&out), "notepad");
        let names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["Notepad++", "Notepad Next", "AkelPad"], "name prefixes, shorter first, then tags");
    }

    #[test]
    fn search_without_source_column() {
        // German headers, one source: the last column is "Übereinstimmung".
        let row = |a: &str, b: &str, c: &str, d: &str| format!("{a:<10}{b:<20}{c:<9}{d}\n");
        let out = [
            row("Name", "ID", "Version", "Übereinstimmung"),
            format!("{}\n", "-".repeat(55)),
            row("Inkwell", "4Worlds.Inkwell", "1.5.2", "Tag: editor"),
        ]
        .concat();
        let hits = search_hits(&table::parse(&out), "editor");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "");
    }

    #[test]
    fn install_arguments() {
        let opts = InstallOptions { location: Some("D:\\Apps\\Tool".into()), scope: Some(Scope::User) };
        let args = install_args("Some.Tool", &opts);
        assert_eq!(args[..3], ["install", "--id", "Some.Tool"]);
        assert!(args.windows(2).any(|w| w == ["--scope", "user"]));
        assert!(args.windows(2).any(|w| w == ["--location", "D:\\Apps\\Tool"]));
        assert!(!install_args("X", &InstallOptions::default()).contains(&"--scope".to_string()));
    }

    /// Runs the real WinGet: `cargo test -p am-sources -- --ignored winget_live`.
    #[tokio::test]
    #[ignore = "needs WinGet and the network"]
    async fn winget_live() {
        let winget = WinGet::default();
        let hits = winget.search("notepad++").await.unwrap();
        assert_eq!(hits[0].id, "Notepad++.Notepad++", "{hits:?}");
        assert!(winget.search("zzzz-no-such-app-zzzz").await.unwrap().is_empty());

        let progress: ProgressFn = std::sync::Arc::new(|_| {});
        let err =
            winget.install("Zzzz.NoSuchPackage", &InstallOptions::default(), progress).await.unwrap_err().to_string();
        assert_eq!(err, "WinGet found no package with this id. (exit code 0x8A150014)");
    }

    #[test]
    fn list_rows_to_packages() {
        let row = |a: &str, b: &str, c: &str, d: &str, e: &str| format!("{a:<11}{b:<34}{c:<10}{d:<10}{e}\n");
        let out = [
            row("Name", "Id", "Version", "Available", "Source"),
            format!("{}\n", "-".repeat(70)),
            row("Magpie", "newdee.Magpie", "0.6.0", "0.6.18", "winget"),
            row("AlbumCraft", "ARP\\Machine\\X64\\{8719}", "1.2.0", "", ""),
            row("Spotify", "9NCBCSZSJRSB", "1.2.3", "", "msstore"),
            row("Long app", "Some.Long.Id…", "1.0", "2.0", "winget"),
        ]
        .concat();
        let pkgs = packages_from_list(&table::parse(&out));
        assert_eq!(pkgs.len(), 4);
        assert_eq!(pkgs[0].fingerprint, "winget:newdee.Magpie");
        assert_eq!(pkgs[0].source, SourceKind::WinGet);
        assert_eq!(pkgs[0].available_version.as_deref(), Some("0.6.18"));
        assert_eq!(pkgs[1].fingerprint, "arp:machine64:{8719}");
        assert_eq!(pkgs[1].source, SourceKind::Local);
        assert_eq!(pkgs[2].source, SourceKind::MsStore);
        assert_eq!(pkgs[3].source, SourceKind::Local, "a truncated id cannot be updated by id");
    }
}
