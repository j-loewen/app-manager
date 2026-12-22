//! Finding the running processes of an app, closing them before an update
//! and starting the app again afterwards.
//!
//! Processes belong to an app when their executable lies in one of the app's
//! folders (install folder, icon folder, uninstaller folder, ZIP target), in
//! its MSIX package folder, or — only when no folder is known — when the
//! executable is named like the app (`ProtonPass.exe` for "Proton Pass").

use am_core::{ResolvedApp, UpdateTarget};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct ProcInfo {
    pub pid: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub exe: Option<PathBuf>,
}

/// An app with the processes it is running.
#[derive(Clone, Debug)]
pub struct RunningApp {
    pub fingerprint: String,
    pub name: String,
    pub processes: Vec<ProcInfo>,
}

impl RunningApp {
    /// Executables of the top-level processes (the ones to start again).
    pub fn main_executables(&self) -> Vec<PathBuf> {
        let pids: HashSet<u32> = self.processes.iter().map(|p| p.pid).collect();
        let mut out: Vec<PathBuf> = Vec::new();
        for p in &self.processes {
            if p.parent.is_some_and(|pp| pids.contains(&pp)) {
                continue;
            }
            if let Some(exe) = &p.exe
                && !out.contains(exe)
            {
                out.push(exe.clone());
            }
        }
        out
    }

    /// "ProtonPass.exe ×4"
    pub fn summary(&self) -> String {
        let mut names: Vec<(String, usize)> = Vec::new();
        for p in &self.processes {
            match names.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(&p.name)) {
                Some((_, c)) => *c += 1,
                None => names.push((p.name.clone(), 1)),
            }
        }
        names.iter().map(|(n, c)| if *c > 1 { format!("{n} ×{c}") } else { n.clone() }).collect::<Vec<_>>().join(", ")
    }
}

/// All processes of the current user with their executables.
pub fn snapshot() -> Vec<ProcInfo> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let Ok(mut sys) = System::new() else { return Vec::new() };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
    );
    let own = std::process::id();
    sys.processes()
        .iter()
        .map(|(pid, p)| ProcInfo {
            pid: pid.as_u32(),
            parent: p.parent().map(|pp| pp.as_u32()),
            name: p.name().to_string_lossy().into_owned(),
            exe: p.exe().map(Path::to_path_buf),
        })
        .filter(|p| p.pid > 4 && p.pid != own)
        .collect()
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn lower_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
    s.trim_end_matches('\\').to_string()
}

/// Folders too general to say anything about an app (`C:\Program Files`,
/// `%LOCALAPPDATA%`, the Windows folder, …).
pub fn is_broad(dir: &Path) -> bool {
    let s = lower_path(dir);
    let parts: Vec<&str> = s.split('\\').filter(|p| !p.is_empty() && !p.ends_with(':')).collect();
    if parts.len() < 2 {
        return true;
    }
    if parts[0] == "windows" {
        return true;
    }
    const BROAD: [&str; 15] = [
        "program files",
        "program files (x86)",
        "programs",
        "programdata",
        "appdata",
        "local",
        "roaming",
        "locallow",
        "temp",
        "bin",
        "users",
        "common files",
        "windowsapps",
        "microsoft",
        "desktop",
    ];
    BROAD.contains(&parts[parts.len() - 1])
}

/// Executable path at the start of a command line (`"C:\x\uninstall.exe" /S`).
fn command_exe(cmd: &str) -> Option<PathBuf> {
    let cmd = cmd.trim();
    let path = if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        let lower = cmd.to_lowercase();
        let end = lower.find(".exe").map(|i| i + 4).unwrap_or(cmd.len());
        &cmd[..end]
    };
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// The folders an app's own executables live in.
pub fn app_dirs(app: &ResolvedApp) -> Vec<PathBuf> {
    let p = &app.package;
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(loc) = &p.install_location {
        dirs.push(loc.clone());
    }
    if let Some(icon) = &p.icon_path
        && let Some(parent) = icon.parent()
    {
        dirs.push(parent.to_path_buf());
    }
    // Apps App Manager registered are uninstalled by App Manager itself.
    let own_uninstaller = crate::arp_register::is_registered(&p.fingerprint);
    for cmd in [&p.quiet_uninstall_command, &p.uninstall_command].into_iter().flatten().filter(|_| !own_uninstaller) {
        if let Some(parent) = command_exe(cmd).as_deref().and_then(Path::parent) {
            dirs.push(parent.to_path_buf());
        }
    }
    if let UpdateTarget::GitHub(b) = &app.target
        && let Some(target_dir) = b.method.target_dir()
    {
        dirs.push(PathBuf::from(target_dir));
    }
    // Scoop's `apps\<name>\current` is a junction to the version folder,
    // and processes report the resolved path.
    let resolved: Vec<PathBuf> = dirs.iter().filter_map(|d| resolve_link(d)).collect();
    dirs.extend(resolved);
    let mut seen = HashSet::new();
    dirs.retain(|d| !is_broad(d) && seen.insert(lower_path(d)));
    dirs
}

/// The target of a folder that is a junction or symbolic link.
fn resolve_link(dir: &Path) -> Option<PathBuf> {
    if !std::fs::symlink_metadata(dir).ok()?.file_type().is_symlink() && !is_junction(dir) {
        return None;
    }
    std::fs::canonicalize(dir).ok().map(strip_verbatim)
}

/// canonicalize gives `\\?\C:\…` on Windows (with long names); processes
/// report `C:\…`.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    match path.to_string_lossy().strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(windows)]
fn is_junction(dir: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_junction(_dir: &Path) -> bool {
    false
}

/// Name hints: the app name and the last part of its package id.
fn name_hints(app: &ResolvedApp) -> Vec<String> {
    let mut hints = vec![norm(&app.package.name), norm(&app.name)];
    if let Some(last) = app.package.source_id.rsplit(['.', '/']).next() {
        hints.push(norm(last));
    }
    hints.retain(|h| h.len() >= 4);
    hints.dedup();
    hints
}

/// The processes in `procs` that belong to `app`.
pub fn matching(app: &ResolvedApp, procs: &[ProcInfo]) -> Vec<ProcInfo> {
    let dirs: Vec<String> = app_dirs(app).iter().map(|d| format!("{}\\", lower_path(d))).collect();
    let hints = name_hints(app);
    let msix_family = app.package.fingerprint.strip_prefix("msix:").map(str::to_lowercase);

    procs
        .iter()
        .filter(|p| {
            let Some(exe) = &p.exe else { return false };
            let path = lower_path(exe);
            if dirs.iter().any(|d| path.starts_with(d.as_str())) {
                return true;
            }
            // MSIX: …\WindowsApps\<Name>_<Version>_<Arch>__<PublisherId>\…
            if let Some(i) = path.find("\\windowsapps\\") {
                let folder = path[i + 13..].split('\\').next().unwrap_or("");
                let name = folder.split('_').next().unwrap_or("");
                return match &msix_family {
                    Some(fam) => {
                        let (fam_name, fam_pub) = fam.split_once('_').unwrap_or((fam.as_str(), ""));
                        name == fam_name && folder.ends_with(fam_pub)
                    }
                    None => hints.contains(&norm(name)),
                };
            }
            // No folder known: fall back to the executable's name.
            if dirs.is_empty() && msix_family.is_none() {
                let stem = exe.file_stem().map(|s| norm(&s.to_string_lossy())).unwrap_or_default();
                return hints.contains(&stem);
            }
            false
        })
        .cloned()
        .collect()
}

fn alive(pids: &HashSet<u32>) -> HashSet<u32> {
    snapshot().into_iter().map(|p| p.pid).filter(|p| pids.contains(p)).collect()
}

#[cfg(windows)]
async fn ask_to_close(pids: &[u32], force: bool) {
    let mut args: Vec<String> = Vec::new();
    if force {
        args.push("/F".into());
    }
    args.push("/T".into());
    for pid in pids {
        args.push("/PID".into());
        args.push(pid.to_string());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let _ = crate::process::run("taskkill.exe", &args, Duration::from_secs(20)).await;
}

#[cfg(not(windows))]
async fn ask_to_close(pids: &[u32], force: bool) {
    use sysinfo::{Pid, ProcessesToUpdate, Signal, System};
    let Ok(mut sys) = System::new() else { return };
    let list: Vec<Pid> = pids.iter().map(|p| Pid::from_u32(*p)).collect();
    sys.refresh_processes(ProcessesToUpdate::Some(&list), true);
    for pid in list {
        if let Some(p) = sys.process(pid) {
            let _ = p.kill_with(if force { Signal::Kill } else { Signal::Term });
        }
    }
}

/// Closes an app: politely first (like clicking the window's close button),
/// then forcefully after `grace`. Fails when processes survive both.
pub async fn close(app: &RunningApp, grace: Duration) -> anyhow::Result<()> {
    let pids: HashSet<u32> = app.processes.iter().map(|p| p.pid).collect();
    let roots: Vec<u32> =
        app.processes.iter().filter(|p| !p.parent.is_some_and(|pp| pids.contains(&pp))).map(|p| p.pid).collect();
    ask_to_close(&roots, false).await;
    let start = Instant::now();
    while start.elapsed() < grace {
        tokio::time::sleep(Duration::from_millis(400)).await;
        if alive(&pids).is_empty() {
            return Ok(());
        }
    }
    let left: Vec<u32> = alive(&pids).into_iter().collect();
    tracing::info!("{} did not close in time, ending {} process(es)", app.name, left.len());
    ask_to_close(&left, true).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let left = alive(&pids);
    anyhow::ensure!(left.is_empty(), "could not close {} (it may run as administrator)", app.name);
    Ok(())
}

/// Starts executables again after an update. MSIX apps are started through
/// their Start menu entry, because their folder changes with every version.
pub async fn reopen(executables: &[PathBuf]) -> Vec<String> {
    let mut errors = Vec::new();
    for exe in executables {
        let path = lower_path(exe);
        let result = if let Some(i) = path.find("\\windowsapps\\") {
            let folder = path[i + 13..].split('\\').next().unwrap_or("").to_string();
            reopen_msix(&folder).await
        } else if exe.exists() {
            let mut cmd = std::process::Command::new(exe);
            if let Some(dir) = exe.parent() {
                cmd.current_dir(dir);
            }
            cmd.spawn().map(drop).map_err(anyhow::Error::from)
        } else {
            Err(anyhow::anyhow!("{} no longer exists", exe.display()))
        };
        if let Err(e) = result {
            errors.push(format!(
                "{}: {e:#}",
                exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            ));
        }
    }
    errors
}

async fn reopen_msix(folder: &str) -> anyhow::Result<()> {
    let parts: Vec<&str> = folder.split('_').collect();
    anyhow::ensure!(parts.len() >= 2, "unexpected package folder {folder}");
    let family = format!("{}_{}", parts[0], parts[parts.len() - 1]);
    let script = format!(
        "(Get-StartApps | Where-Object {{ $_.AppID -like {} }} | Select-Object -First 1).AppID",
        crate::process::ps_quote(&format!("{family}!*"))
    );
    let out = crate::process::run(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        Duration::from_secs(30),
    )
    .await?;
    let aumid = out.stdout.trim();
    anyhow::ensure!(!aumid.is_empty(), "no Start menu entry for {family}");
    crate::process::run("explorer.exe", &[&format!("shell:AppsFolder\\{aumid}")], Duration::from_secs(30)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::identity::resolve;
    use am_core::{GithubBinding, InstallMethod, Override, Package, SourceBinding, SourceKind};

    fn proc(pid: u32, parent: Option<u32>, exe: &str) -> ProcInfo {
        // Split on `\` by hand: these Windows paths are also tested on Linux.
        let name = exe.rsplit('\\').next().unwrap().to_string();
        ProcInfo { pid, parent, name, exe: Some(PathBuf::from(exe)) }
    }

    fn procs() -> Vec<ProcInfo> {
        vec![
            proc(100, Some(1), r"C:\Program Files\WindowsApps\ProtonPass_1.45.0.0_x64__158qdr94jw63p\ProtonPass.exe"),
            proc(101, Some(100), r"C:\Program Files\WindowsApps\ProtonPass_1.45.0.0_x64__158qdr94jw63p\ProtonPass.exe"),
            proc(200, Some(1), r"C:\Users\u\AppData\Local\Magpie\Magpie.exe"),
            proc(300, Some(1), r"C:\Program Files\Git\cmd\git.exe"),
            proc(400, Some(1), r"C:\Windows\explorer.exe"),
            proc(500, Some(1), r"C:\Tools\Portable\tool.exe"),
        ]
    }

    fn app(pkg: Package, ov: Override) -> ResolvedApp {
        resolve(&pkg, &ov, None, None, false)
    }

    #[test]
    fn winget_msix_app_by_name() {
        // Proton Pass: matched by WinGet, no registry entry, runs from WindowsApps.
        let a = app(
            Package {
                fingerprint: "winget:Proton.ProtonPass".into(),
                name: "Proton Pass".into(),
                source: SourceKind::WinGet,
                source_id: "Proton.ProtonPass".into(),
                ..Default::default()
            },
            Override::default(),
        );
        let m = matching(&a, &procs());
        assert_eq!(m.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![100, 101]);
        let running = RunningApp { fingerprint: String::new(), name: "Proton Pass".into(), processes: m };
        assert_eq!(running.summary(), "ProtonPass.exe ×2");
        assert_eq!(running.main_executables().len(), 1, "child processes are not reopened");
    }

    #[test]
    fn registry_app_by_install_folder() {
        let a = app(
            Package {
                fingerprint: "arp:user:Magpie".into(),
                name: "Magpie".into(),
                install_location: Some(r"C:\Users\u\AppData\Local\Magpie".into()),
                uninstall_command: Some(r#""C:\Users\u\AppData\Local\Magpie\uninstall.exe""#.into()),
                ..Default::default()
            },
            Override::default(),
        );
        assert_eq!(matching(&a, &procs()).iter().map(|p| p.pid).collect::<Vec<_>>(), vec![200]);
    }

    #[test]
    fn msix_fingerprint_and_zip_target() {
        let a = app(
            Package {
                fingerprint: "msix:ProtonPass_158qdr94jw63p".into(),
                name: "Something".into(),
                ..Default::default()
            },
            Override::default(),
        );
        assert_eq!(matching(&a, &procs()).len(), 2);

        let ov = Override {
            binding: SourceBinding::GitHub(GithubBinding {
                repo: "a/tool".into(),
                method: InstallMethod::Zip { target_dir: r"C:\Tools\Portable".into(), keep: vec![] },
                ..Default::default()
            }),
            ..Default::default()
        };
        let a = app(Package { fingerprint: "github:a/tool".into(), name: "Tool".into(), ..Default::default() }, ov);
        assert_eq!(matching(&a, &procs()).iter().map(|p| p.pid).collect::<Vec<_>>(), vec![500]);
    }

    #[test]
    fn broad_folders_never_match() {
        // An MSI app whose only hint is msiexec in System32, and a bogus
        // install location of Program Files: nothing may match.
        let a = app(
            Package {
                fingerprint: "arp:machine64:{GUID}".into(),
                name: "Some Driver".into(),
                install_location: Some(r"C:\Program Files".into()),
                uninstall_command: Some(r"MsiExec.exe /X{GUID}".into()),
                ..Default::default()
            },
            Override::default(),
        );
        assert!(app_dirs(&a).is_empty());
        assert!(matching(&a, &procs()).is_empty());
        assert!(is_broad(Path::new(r"C:\Windows\System32")));
        assert!(is_broad(Path::new(r"C:\Users\u\AppData\Local")));
        assert!(!is_broad(Path::new(r"C:\Program Files\Git")));
    }

    #[test]
    fn short_names_do_not_match_by_executable() {
        let a = app(
            Package {
                fingerprint: "winget:Git.Git".into(),
                name: "Git".into(),
                source_id: "Git.Git".into(),
                ..Default::default()
            },
            Override::default(),
        );
        assert!(matching(&a, &procs()).is_empty(), "names under 4 letters are too ambiguous");
    }

    #[test]
    fn command_exe_parsing() {
        assert_eq!(command_exe(r#""C:\A B\un.exe" /S"#), Some(PathBuf::from(r"C:\A B\un.exe")));
        assert_eq!(command_exe(r"C:\x\un.exe /S"), Some(PathBuf::from(r"C:\x\un.exe")));
    }

    /// A Scoop app: its install location is the `current` junction.
    #[cfg(windows)]
    #[test]
    fn junction_targets_count_as_app_folders() {
        let base = std::env::temp_dir().join(format!("am-junction-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let version = base.join("apps").join("tool").join("2.0");
        std::fs::create_dir_all(&version).unwrap();
        let current = base.join("apps").join("tool").join("current");
        let status = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(&current)
            .arg(&version)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let app = resolve(
            &Package {
                fingerprint: "scoop:tool".into(),
                name: "tool".into(),
                install_location: Some(current.clone()),
                ..Default::default()
            },
            &Override::default(),
            None,
            None,
            false,
        );
        let dirs = app_dirs(&app);
        assert_eq!(dirs.len(), 2, "{dirs:?}");
        // Processes report long names; %TEMP% may be a short 8.3 path (CI).
        let version = strip_verbatim(std::fs::canonicalize(&version).unwrap());
        assert!(dirs.iter().any(|d| lower_path(d) == lower_path(&version)), "{dirs:?}");
        let procs = vec![proc(7, None, &version.join("tool.exe").to_string_lossy())];
        assert_eq!(matching(&app, &procs).len(), 1, "a process in the version folder belongs to the app");
        std::fs::remove_dir(&current).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }
}
