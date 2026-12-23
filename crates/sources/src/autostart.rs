//! What starts with Windows: the registry's Run keys, the Startup folders,
//! Store apps' startup tasks, and scheduled tasks that run at sign-in or
//! when the PC starts.
//!
//! Switching an entry off is what Task Manager does and can be undone: the
//! entry stays, and Windows skips it. Removing deletes the entry. Entries for
//! all users and some tasks need administrator rights for either.
#![cfg_attr(not(windows), allow(dead_code))]

use am_core::ResolvedApp;
use std::path::{Path, PathBuf};

/// Whose Run key an entry is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    User,
    Machine,
    /// The all-users key of 32-bit programs (`WOW6432Node`).
    Machine32,
}

/// Where an entry is configured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Run(Hive),
    /// Runs at the next sign-in only; Windows deletes it then.
    RunOnce(Hive),
    /// Set by a group policy.
    Policy(Hive),
    StartupFolder {
        all_users: bool,
    },
    /// A Store app's startup task.
    Store,
    /// A scheduled task with a sign-in or startup trigger.
    Task,
}

impl Place {
    pub fn label(self) -> &'static str {
        match self {
            Place::Run(Hive::User) => "Registry",
            Place::Run(Hive::Machine) => "Registry, all users",
            Place::Run(Hive::Machine32) => "Registry, all users (32-bit)",
            Place::RunOnce(_) => "Registry, runs once",
            Place::Policy(_) => "Group policy",
            Place::StartupFolder { all_users: false } => "Startup folder",
            Place::StartupFolder { all_users: true } => "Startup folder, all users",
            Place::Store => "Store app",
            Place::Task => "Scheduled task",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Place::Run(Hive::User) => "run-user",
            Place::Run(Hive::Machine) => "run-machine",
            Place::Run(Hive::Machine32) => "run-machine32",
            Place::RunOnce(Hive::User) => "once-user",
            Place::RunOnce(_) => "once-machine",
            Place::Policy(Hive::User) => "policy-user",
            Place::Policy(_) => "policy-machine",
            Place::StartupFolder { all_users: false } => "folder-user",
            Place::StartupFolder { all_users: true } => "folder-machine",
            Place::Store => "store",
            Place::Task => "task",
        }
    }
}

/// One thing that starts with Windows.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub place: Place,
    /// Its name there: the registry value, the file name, `family\task` of a
    /// Store app, or the path of a scheduled task.
    pub key: String,
    /// The app's name, for people.
    pub name: String,
    pub publisher: String,
    /// The command line as configured.
    pub command: String,
    /// The program (or script, or DLL) it starts.
    pub program: Option<PathBuf>,
    pub args: String,
    pub enabled: bool,
    /// Why it cannot be switched, if so.
    pub locked: Option<&'static str>,
    /// Part of Windows itself.
    pub windows: bool,
    /// The program does not exist any more.
    pub missing: bool,
    /// A task that also runs at other times; removing it ends those runs.
    pub other_triggers: bool,
    /// The fingerprint of the installed app it belongs to, if known.
    pub app: Option<String>,
    /// An image file with its icon.
    pub icon: Option<PathBuf>,
}

impl Entry {
    fn new(place: Place, key: &str, command: String) -> Entry {
        let (program, args) = split_command(&command, &|p| p.is_file());
        Entry {
            windows: is_windows(place, key),
            missing: program.as_deref().is_some_and(is_missing),
            place,
            key: key.to_string(),
            name: key.to_string(),
            publisher: String::new(),
            command,
            program,
            args,
            enabled: true,
            locked: match place {
                Place::RunOnce(_) => Some("Runs once"),
                Place::Policy(_) => Some("Set by your administrator"),
                _ => None,
            },
            other_triggers: false,
            app: None,
            icon: None,
        }
    }

    pub fn id(&self) -> String {
        format!("{}:{}", self.place.tag(), self.key)
    }

    pub fn can_switch(&self) -> bool {
        self.locked.is_none()
    }

    /// Windows only lets Store apps be switched off, and parts of Windows
    /// are not removed.
    pub fn can_remove(&self) -> bool {
        self.locked.is_none() && !self.windows && self.place != Place::Store
    }

    /// The package family of a Store app: its own startup task, or an entry
    /// that starts it through `shell:AppsFolder`.
    fn family(&self) -> Option<&str> {
        if self.place == Place::Store {
            return self.key.split('\\').next();
        }
        let (_, id) = self.args.split_once("shell:AppsFolder\\")?;
        id.split('!').next()
    }
}

/// Parts of Windows: its scheduled tasks, its own packages and the Windows
/// Security tray icon.
fn is_windows(place: Place, key: &str) -> bool {
    let key = key.to_lowercase();
    match place {
        Place::Task => key.starts_with("\\microsoft\\"),
        Place::Store => key.starts_with("microsoftwindows."),
        Place::Run(Hive::Machine) => key == "securityhealth",
        _ => false,
    }
}

/// Whether a scheduled task outside `\Microsoft\` runs a program of Windows.
/// Not for programs that run whatever they are told to: those tasks belong
/// to someone else.
fn is_windows_program(program: &Path, windows_dir: &str, company: &str) -> bool {
    const HOSTS: [&str; 14] = [
        "cmd",
        "conhost",
        "cscript",
        "explorer",
        "forfiles",
        "mshta",
        "msiexec",
        "powershell",
        "pwsh",
        "reg",
        "regsvr32",
        "rundll32",
        "schtasks",
        "wscript",
    ];
    let path = program.to_string_lossy().to_lowercase();
    let file = path.rsplit('\\').next().unwrap_or_default();
    let stem = file.strip_suffix(".exe").unwrap_or(file);
    !windows_dir.is_empty()
        && path.starts_with(&format!("{}\\system32\\", windows_dir.to_lowercase()))
        && company.eq_ignore_ascii_case("Microsoft Corporation")
        && !HOSTS.contains(&stem)
}

/// Whether a local file is gone. Network paths are not asked (an absent
/// server takes long to answer), nor are bare names that Windows looks up.
fn is_missing(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let local = text.as_bytes().get(1) == Some(&b':') && !text.contains('%');
    local && matches!(path.try_exists(), Ok(false))
}

/// The program and arguments of a command line. Unquoted paths may contain
/// spaces: like Windows, the shortest prefix that is a file wins.
fn split_command(command: &str, is_file: &dyn Fn(&Path) -> bool) -> (Option<PathBuf>, String) {
    let command = crate::icons::expand_env(command.trim());
    if command.is_empty() {
        return (None, String::new());
    }
    if let Some(rest) = command.strip_prefix('"') {
        let (program, args) = rest.split_once('"').unwrap_or((rest, ""));
        return (Some(PathBuf::from(program)), args.trim().to_string());
    }
    let ends = command.match_indices(' ').map(|(i, _)| i).chain([command.len()]);
    for end in ends {
        let head = &command[..end];
        for path in [PathBuf::from(head), PathBuf::from(format!("{head}.exe"))] {
            if head.contains(['\\', '/']) && is_file(&path) {
                return (Some(path), command[end..].trim().to_string());
            }
        }
    }
    // Not there (any more): up to a program's extension, else the first word.
    let lower = command.to_ascii_lowercase();
    let end = [".exe", ".lnk", ".bat", ".cmd", ".vbs", ".ps1", ".com", ".scr"]
        .iter()
        .flat_map(|ext| lower.match_indices(ext).map(|(i, e)| i + e.len()))
        .filter(|&end| matches!(lower.as_bytes().get(end), None | Some(b' ')))
        .min()
        .or_else(|| command.find(' '))
        .unwrap_or(command.len());
    (Some(PathBuf::from(&command[..end])), command[end..].trim().to_string())
}

/// What an entry is about: the DLL that `rundll32` runs, else the program.
fn subject(entry: &Entry) -> Option<PathBuf> {
    let program = entry.program.clone()?;
    let file = program.file_name()?.to_string_lossy().to_lowercase();
    if file == "rundll32.exe" || file == "rundll32" {
        let dll = entry.args.trim_start_matches('"').split([',', '"']).next().unwrap_or_default().trim();
        if !dll.is_empty() {
            return Some(PathBuf::from(dll));
        }
    }
    Some(program)
}

/// Whether Windows starts an entry, from its `StartupApproved` value: an
/// odd first byte means off; no value means on.
fn approved(value: Option<&[u8]>) -> bool {
    value.and_then(|v| v.first()).is_none_or(|b| b & 1 == 0)
}

/// The `StartupApproved` value that switches an entry, as Task Manager
/// writes it: the state, and when it was switched off (a FILETIME).
fn approved_value(old: Option<&[u8]>, on: bool, now: std::time::SystemTime) -> [u8; 12] {
    let mut out = [0; 12];
    let base = (old.and_then(|v| v.first()).copied().unwrap_or(2) & !1).max(2);
    out[0] = if on { base } else { base | 1 };
    if !on {
        let unix = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let ticks = (unix.as_secs() + 11_644_473_600) * 10_000_000 + u64::from(unix.subsec_nanos() / 100);
        out[4..].copy_from_slice(&ticks.to_le_bytes());
    }
    out
}

/// A Store startup task's `State`: whether it is on, and whether a policy
/// decides that.
fn store_state(state: u32) -> (bool, bool) {
    (matches!(state, 2 | 4), matches!(state, 3 | 4))
}

/// What a scheduled task's XML says about starting with Windows.
#[derive(Debug, Default, PartialEq)]
struct TaskInfo {
    command: String,
    /// It has triggers besides sign-in and startup.
    other_triggers: bool,
}

fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    let text = xml[start..end].trim();
    Some(
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// `None` when no active trigger starts the task for this user at sign-in or
/// when the PC starts. `is_me` tells whether a user id is the current user.
fn task_info(xml: &str, is_me: &dyn Fn(&str) -> bool) -> Option<TaskInfo> {
    let triggers = xml.split_once("<Triggers>")?.1.split_once("</Triggers>")?.0;
    let re = regex::Regex::new(r"(?s)<(\w+Trigger)\b[^>]*?(?:/>|>(.*?)</\w+Trigger>)").expect("valid regex");
    let (mut starts, mut other_triggers) = (false, false);
    for c in re.captures_iter(triggers) {
        let body = c.get(2).map_or("", |m| m.as_str());
        if xml_text(body, "Enabled").is_some_and(|e| e.eq_ignore_ascii_case("false")) {
            continue;
        }
        match &c[1] {
            "LogonTrigger" => starts |= xml_text(body, "UserId").is_none_or(|u| is_me(&u)),
            "BootTrigger" => starts = true,
            _ => other_triggers = true,
        }
    }
    if !starts {
        return None;
    }
    let exec = xml.split_once("<Exec>").and_then(|(_, r)| r.split_once("</Exec>")).map_or("", |(e, _)| e);
    let program = xml_text(exec, "Command").unwrap_or_default();
    let args = xml_text(exec, "Arguments").unwrap_or_default();
    // Quoted here, so the arguments cannot be taken for a part of the path.
    let program = program.trim_matches('"');
    let command = if program.is_empty() { String::new() } else { format!("\"{program}\" {args}").trim().to_string() };
    Some(TaskInfo { command, other_triggers })
}

/// The installed app a program belongs to: the one with the deepest install
/// folder around it. Some apps name their publisher's folder (Adobe Lightroom:
/// `C:\Program Files\Adobe`), which holds other apps too; those do not count.
fn owner<'a>(program: &Path, apps: &'a [ResolvedApp]) -> Option<&'a ResolvedApp> {
    let plain = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let program = plain(program);
    apps.iter()
        .filter_map(|a| {
            let dir = a.package.install_location.as_deref().filter(|d| !crate::running::is_broad(d))?;
            let dir = plain(dir);
            let folder = dir.rsplit('\\').next().unwrap_or_default();
            if a.package.publisher.to_lowercase().starts_with(folder) && a.name.to_lowercase() != folder {
                return None;
            }
            (dir.len() > 3 && program.starts_with(&format!("{dir}\\"))).then_some((dir.len(), a))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, a)| a)
}

/// Something to start with Windows.
#[derive(Clone, Debug)]
pub struct NewEntry {
    pub name: String,
    pub target: crate::launch::Target,
    pub args: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Added {
    New,
    /// It was there, but switched off.
    SwitchedOn(Box<Entry>),
}

#[cfg(windows)]
mod imp;
#[cfg(windows)]
pub use imp::{add, remove, run_value_enabled, scan, set_enabled, set_run_value};

#[cfg(not(windows))]
mod other {
    use super::*;

    pub fn scan(_apps: &[ResolvedApp], _icons: &Path) -> Vec<Entry> {
        Vec::new()
    }

    pub async fn set_enabled(_entry: Entry, _on: bool, _log: PathBuf) -> anyhow::Result<()> {
        anyhow::bail!("autostart is only managed on Windows")
    }

    pub async fn remove(_entry: Entry, _log: PathBuf) -> anyhow::Result<()> {
        anyhow::bail!("autostart is only managed on Windows")
    }

    pub async fn add(_new: NewEntry, _log: PathBuf) -> anyhow::Result<Added> {
        anyhow::bail!("autostart is only managed on Windows")
    }
}
#[cfg(not(windows))]
pub use other::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn split(command: &str, files: &[&str]) -> (String, String) {
        let (p, a) = split_command(command, &|p| files.iter().any(|f| Path::new(f) == p));
        (p.unwrap().display().to_string(), a)
    }

    #[test]
    fn command_lines() {
        let s = |p: &str, a: &str| (p.to_string(), a.to_string());
        assert_eq!(split(r#""C:\A b\x.exe" -silent"#, &[]), s(r"C:\A b\x.exe", "-silent"));
        // Unquoted, with spaces in the path.
        assert_eq!(split(r"C:\A b\x.exe /m /n", &[r"C:\A b\x.exe"]), s(r"C:\A b\x.exe", "/m /n"));
        assert_eq!(split(r"C:\A b\x /m", &[r"C:\A b\x.exe"]), s(r"C:\A b\x.exe", "/m"));
        // The file is gone.
        assert_eq!(split(r"C:\A b\x.exe /m", &[]), s(r"C:\A b\x.exe", "/m"));
        assert_eq!(split(r"C:\A\Cloud PBX 2.0.lnk /minimized", &[]), s(r"C:\A\Cloud PBX 2.0.lnk", "/minimized"));
        assert_eq!(split("notepad", &[]), s("notepad", ""));
        assert_eq!(split_command("  ", &|_| false), (None, String::new()));
    }

    #[test]
    fn approved_values() {
        assert!(approved(None));
        for on in [2, 6, 0] {
            assert!(approved(Some(&[on, 0, 0])));
        }
        for off in [1, 3, 7] {
            assert!(!approved(Some(&[off, 0, 0])));
        }
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
        let off = approved_value(None, false, now);
        assert_eq!(off[0], 3);
        assert_eq!(u64::from_le_bytes(off[4..].try_into().unwrap()), 116_444_736_010_000_000);
        assert_eq!(approved_value(Some(&off), true, now), [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Windows Security uses 6 and 7.
        assert_eq!(approved_value(Some(&[6]), false, now)[0], 7);
        assert_eq!(approved_value(Some(&[7]), true, now)[0], 6);
        assert_eq!(approved_value(Some(&[1]), true, now)[0], 2);
    }

    #[test]
    fn store_states() {
        assert_eq!(
            [0, 1, 2, 3, 4].map(store_state),
            [(false, false), (false, false), (true, false), (false, true), (true, true)]
        );
    }

    #[test]
    fn task_triggers() {
        let task = |triggers: &str| {
            let xml = format!(
                "<Task><Triggers>{triggers}</Triggers><Actions><Exec><Command>\"C:\\A b\\x.exe\"</Command>\
                 <Arguments>/a &amp; /b</Arguments></Exec></Actions></Task>"
            );
            task_info(&xml, &|u| u == "me")
        };
        let found = |other_triggers| Some(TaskInfo { command: r#""C:\A b\x.exe" /a & /b"#.into(), other_triggers });
        assert_eq!(task("<LogonTrigger><Enabled>true</Enabled></LogonTrigger>"), found(false));
        assert_eq!(task("<LogonTrigger />"), found(false));
        assert_eq!(task(r#"<BootTrigger id="a"/>"#), found(false));
        assert_eq!(task("<LogonTrigger><UserId>me</UserId></LogonTrigger>"), found(false));
        assert_eq!(task("<LogonTrigger><UserId>you</UserId></LogonTrigger>"), None);
        assert_eq!(task("<LogonTrigger><Enabled>false</Enabled></LogonTrigger>"), None);
        assert_eq!(task("<TimeTrigger></TimeTrigger>"), None);
        assert_eq!(task("<LogonTrigger/><CalendarTrigger><Enabled>true</Enabled></CalendarTrigger>"), found(true));
        assert_eq!(task_info("<Task><Triggers /></Task>", &|_| true), None);
    }

    #[test]
    fn parts_of_windows() {
        assert!(is_windows(Place::Task, r"\Microsoft\Windows\Shell\X"));
        assert!(!is_windows(Place::Task, r"\Microsoft_MKC_Logon_Task_ipoint.exe"));
        assert!(!is_windows(Place::Task, r"\PowerToys\Autorun for me"));
        assert!(is_windows(Place::Store, r"MicrosoftWindows.CrossDevice_cw5n1h2txyewy\CrossDevice.Start"));
        assert!(!is_windows(Place::Store, r"Microsoft.YourPhone_8wekyb3d8bbwe\YourPhone.Start"));
        assert!(is_windows(Place::Run(Hive::Machine), "SecurityHealth"));
        assert!(!is_windows(Place::Run(Hive::User), "SecurityHealth"));
        let mut e = Entry::new(Place::Task, r"\Microsoft\Windows\X", String::new());
        assert!(e.can_switch() && !e.can_remove());
        e.windows = false;
        assert!(e.can_remove());
        assert!(!Entry::new(Place::Store, r"A_b\c", String::new()).can_remove());
        assert!(!Entry::new(Place::Policy(Hive::User), "x", String::new()).can_switch());
    }

    #[test]
    fn windows_programs() {
        let is = |p: &str, company: &str| is_windows_program(Path::new(p), r"C:\WINDOWS", company);
        assert!(is(r"C:\Windows\System32\AgentActivationRuntimeStarter.exe", "Microsoft Corporation"));
        assert!(!is(r"C:\Windows\System32\rundll32.exe", "Microsoft Corporation"));
        assert!(!is(r"C:\Windows\System32\WindowsPowerShell\v1.0\PowerShell.exe", "Microsoft Corporation"));
        assert!(!is(r"C:\Windows\System32\RtkAudUService64.exe", "Realtek Semiconductor"));
        assert!(!is(r"C:\Program Files\PowerToys\PowerToys.exe", "Microsoft Corporation"));
    }

    #[test]
    #[cfg(windows)] // Elsewhere, `C:\…` is a single path component.
    fn owners() {
        let app = |name: &str, publisher: &str, dir: &str| {
            let package = am_core::Package {
                name: name.into(),
                publisher: publisher.into(),
                install_location: Some(PathBuf::from(dir)),
                ..Default::default()
            };
            am_core::identity::resolve(&package, &Default::default(), None, None, false)
        };
        let apps = [
            app("Adobe Lightroom", "Adobe Inc.", r"C:\Program Files\Adobe"),
            app("Spotify", "Spotify AB", r"C:\Apps\Spotify\"),
            app("Suite", "X", r"C:\Apps\Suite"),
            app("Tool", "X", r"C:\Apps\Suite\Tool"),
        ];
        let name = |p: &str| owner(Path::new(p), &apps).map(|a| a.name.as_str());
        assert_eq!(name(r"C:\Program Files\Adobe\ACC\Creative Cloud.exe"), None);
        assert_eq!(name(r"c:\apps\spotify\Spotify.exe"), Some("Spotify"));
        assert_eq!(name(r"C:\Apps\Suite\Tool\t.exe"), Some("Tool"));
        assert_eq!(name(r"C:\Apps\Suite\Toolbox\t.exe"), Some("Suite"));
    }

    #[test]
    fn rundll32_is_about_its_dll() {
        let e = Entry::new(Place::Run(Hive::Machine), "x", r#""rundll32.exe" C:\W\LogiLDA.dll,LogiFetch"#.into());
        assert_eq!(subject(&e).unwrap(), PathBuf::from(r"C:\W\LogiLDA.dll"));
    }
}
