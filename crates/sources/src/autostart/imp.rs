//! The Windows side: registry, Startup folders and Task Scheduler.

use super::*;
use crate::icons::{self, com::Apartment};
use crate::launch::Target;
use crate::shortcut;
use anyhow::Context;
use std::collections::{HashMap, HashSet};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_BINARY};
use winreg::{HKEY, RegKey, RegValue};

const CURRENT: &str = r"Software\Microsoft\Windows\CurrentVersion";
const CURRENT32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion";
const APP_MODEL: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel";

/// Where to look. Tests use a throwaway registry key and folder.
struct Roots {
    user: (HKEY, String),
    machine: (HKEY, String),
    user_folder: Option<PathBuf>,
    common_folder: Option<PathBuf>,
    /// Look at Store apps and scheduled tasks too.
    system: bool,
}

impl Roots {
    fn real() -> Roots {
        Roots {
            user: (HKEY_CURRENT_USER, String::new()),
            machine: (HKEY_LOCAL_MACHINE, String::new()),
            user_folder: shortcut::folder(shortcut::Place::Startup).ok(),
            common_folder: shortcut::folder(shortcut::Place::CommonStartup).ok(),
            system: true,
        }
    }

    fn root(&self, hive: Hive) -> &(HKEY, String) {
        if hive == Hive::User { &self.user } else { &self.machine }
    }

    fn open(&self, hive: Hive, path: &str, access: u32) -> std::io::Result<RegKey> {
        let (root, prefix) = self.root(hive);
        RegKey::predef(*root).open_subkey_with_flags(format!("{prefix}{path}"), access)
    }

    fn create(&self, hive: Hive, path: &str) -> std::io::Result<RegKey> {
        let (root, prefix) = self.root(hive);
        Ok(RegKey::predef(*root).create_subkey_with_flags(format!("{prefix}{path}"), KEY_READ | KEY_SET_VALUE)?.0)
    }

    fn folder(&self, all_users: bool) -> Option<&PathBuf> {
        if all_users { self.common_folder.as_ref() } else { self.user_folder.as_ref() }
    }

    fn approved_bytes(&self, place: Place, key: &str) -> Option<Vec<u8>> {
        let (hive, path) = approved_key(place)?;
        let value = self.open(hive, &path, KEY_READ).ok()?.get_raw_value(key).ok()?;
        Some(value.bytes.to_vec())
    }
}

/// The Run key of a hive.
fn run_key(hive: Hive) -> String {
    format!(r"{}\Run", if hive == Hive::Machine32 { CURRENT32 } else { CURRENT })
}

/// Where Windows keeps whether an entry is switched on.
fn approved_key(place: Place) -> Option<(Hive, String)> {
    let (hive, name) = match place {
        Place::Run(Hive::User) => (Hive::User, "Run"),
        Place::Run(Hive::Machine) => (Hive::Machine, "Run"),
        Place::Run(Hive::Machine32) => (Hive::Machine, "Run32"),
        Place::StartupFolder { all_users: false } => (Hive::User, "StartupFolder"),
        Place::StartupFolder { all_users: true } => (Hive::Machine, "StartupFolder"),
        _ => return None,
    };
    Some((hive, format!(r"{CURRENT}\Explorer\StartupApproved\{name}")))
}

// --- Scanning -----------------------------------------------------------

/// Everything that starts with Windows, with names and icons, by name.
/// Blocking: call it off the async runtime.
pub fn scan(apps: &[ResolvedApp], icon_dir: &Path) -> Vec<Entry> {
    let started = std::time::Instant::now();
    let _com = Apartment::enter();
    let packages = store_packages();
    let mut entries = entries(&Roots::real(), &packages);
    let _ = std::fs::create_dir_all(icon_dir);
    let mut used = HashSet::new();
    for e in &mut entries {
        describe(e, apps, &packages);
        e.icon = icon(e, &packages, icon_dir, &mut used);
    }
    icons::prune(icon_dir, &used);
    entries.sort_by_cached_key(|e| (e.name.to_lowercase(), e.id()));
    tracing::info!("{} autostart entries in {} ms", entries.len(), started.elapsed().as_millis());
    entries
}

/// An installed Store package.
struct StorePackage {
    root: PathBuf,
    name: Option<String>,
}

fn store_packages() -> HashMap<String, StorePackage> {
    let mut out = HashMap::new();
    let path = format!(r"{APP_MODEL}\Repository\Packages");
    let Ok(root) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(path) else { return out };
    for full_name in root.enum_keys().flatten() {
        let Ok(key) = root.open_subkey(&full_name) else { continue };
        let Ok(folder) = key.get_value::<String, _>("PackageRootFolder") else { continue };
        let name = key.get_value::<String, _>("DisplayName").ok().and_then(|n| display_name(&n, &full_name));
        out.insert(
            crate::winget::msix_family(&full_name).to_lowercase(),
            StorePackage { root: PathBuf::from(folder), name },
        );
    }
    out
}

/// Entries as configured, without names and icons.
fn entries(roots: &Roots, packages: &HashMap<String, StorePackage>) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut values = |hive: Hive, path: &str, place: Place| {
        let Ok(key) = roots.open(hive, path, KEY_READ) else { return };
        for name in key.enum_values().flatten().map(|(name, _)| name).filter(|n| !n.is_empty()) {
            let Ok(command) = key.get_value::<String, _>(&name) else { continue };
            if command.trim().is_empty() {
                continue;
            }
            let mut e = Entry::new(place, &name, command);
            follow_shortcut(&mut e);
            e.enabled = approved(roots.approved_bytes(place, &name).as_deref());
            out.push(e);
        }
    };
    for hive in [Hive::User, Hive::Machine, Hive::Machine32] {
        values(hive, &run_key(hive), Place::Run(hive));
    }
    for hive in [Hive::User, Hive::Machine] {
        values(hive, &format!(r"{CURRENT}\RunOnce"), Place::RunOnce(hive));
        values(hive, &format!(r"{CURRENT}\Policies\Explorer\Run"), Place::Policy(hive));
    }
    for all_users in [false, true] {
        let Some(files) = roots.folder(all_users).and_then(|d| std::fs::read_dir(d).ok()) else { continue };
        for path in files.flatten().map(|f| f.path()).filter(|p| p.is_file()) {
            let Some(file) = path.file_name().and_then(|f| f.to_str()) else { continue };
            if file.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            let place = Place::StartupFolder { all_users };
            let mut e = Entry::new(place, file, format!("\"{}\"", path.display()));
            follow_shortcut(&mut e);
            e.name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            e.enabled = approved(roots.approved_bytes(place, file).as_deref());
            out.push(e);
        }
    }
    if roots.system {
        store_entries(packages, &mut out);
        if let Err(e) = tasks(&mut out) {
            tracing::warn!("could not read the scheduled tasks: {e:#}");
        }
    }
    out
}

/// An entry that runs a shortcut is about the shortcut's target.
fn follow_shortcut(e: &mut Entry) {
    let Some(link) = e.program.as_ref().filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))) else {
        return;
    };
    let Ok((target, args)) = shortcut::read(link) else { return };
    if target.as_os_str().is_empty() {
        return; // A shortcut to a Store app or a shell folder.
    }
    e.missing = is_missing(&target);
    e.command = format!("\"{}\" {args} {}", target.display(), e.args).trim().to_string();
    e.args = format!("{args} {}", e.args).trim().to_string();
    e.program = Some(target);
}

fn store_entries(packages: &HashMap<String, StorePackage>, out: &mut Vec<Entry>) {
    let Ok(root) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(format!(r"{APP_MODEL}\SystemAppData")) else {
        return;
    };
    for family in root.enum_keys().flatten() {
        // Data of removed packages stays behind.
        let Some(package) = packages.get(&family.to_lowercase()) else { continue };
        let Ok(key) = root.open_subkey(&family) else { continue };
        let mut manifest: Option<Option<String>> = None;
        for task in key.enum_keys().flatten() {
            let Ok(state) = key.open_subkey(&task).and_then(|t| t.get_value::<u32, _>("State")) else { continue };
            // So do startup tasks an app does not have any more.
            let manifest =
                manifest.get_or_insert_with(|| std::fs::read_to_string(package.root.join("AppxManifest.xml")).ok());
            if manifest.as_ref().is_some_and(|m| !m.contains(&format!("TaskId=\"{task}\""))) {
                continue;
            }
            let (enabled, policy) = store_state(state);
            let mut e = Entry::new(Place::Store, &format!(r"{family}\{task}"), String::new());
            e.enabled = enabled;
            e.locked = policy.then_some("Set by your administrator");
            out.push(e);
        }
    }
}

/// Names people know: the app's, or what the program says about itself.
fn describe(e: &mut Entry, apps: &[ResolvedApp], packages: &HashMap<String, StorePackage>) {
    if let Some(family) = e.family().map(str::to_lowercase) {
        let app = apps.iter().find(|a| a.package.fingerprint.to_lowercase() == format!("msix:{family}"));
        if let Some(app) = app {
            e.publisher = app.package.publisher.clone();
            e.app = Some(app.package.fingerprint.clone());
        }
        if e.place == Place::Store {
            let name = packages.get(&family).and_then(|p| p.name.clone()).or_else(|| app.map(|a| a.name.clone()));
            e.name = name.unwrap_or_else(|| family.split('_').next().unwrap_or(&family).to_string());
        }
        return;
    }
    if e.place == Place::Task && e.windows {
        // Many of these run the same few programs; the task's name says more.
        e.name = e.key.rsplit('\\').next().unwrap_or(&e.key).to_string();
        e.publisher = "Microsoft Windows".into();
        return;
    }
    let Some(program) = subject(e) else { return };
    let app = owner(&program, apps);
    e.app = app.map(|a| a.package.fingerprint.clone());
    let (description, company) = version_strings(&program).unwrap_or_default();
    if e.place == Place::Task {
        let windows_dir = std::env::var("SystemRoot").unwrap_or_default();
        e.windows = is_windows_program(&program, &windows_dir, company.as_deref().unwrap_or_default());
    }
    e.publisher = app.map(|a| a.package.publisher.clone()).filter(|p| !p.is_empty()).or(company).unwrap_or_default();
    if matches!(e.place, Place::StartupFolder { .. }) {
        return; // The file is named for people already.
    }
    if let Some(name) = app.map(|a| a.name.clone()).or(description) {
        e.name = name;
    } else if e.place == Place::Task {
        e.name = e.key.rsplit('\\').next().unwrap_or(&e.key).to_string();
    }
}

fn icon(
    e: &Entry,
    packages: &HashMap<String, StorePackage>,
    dir: &Path,
    used: &mut HashSet<PathBuf>,
) -> Option<PathBuf> {
    if let Some(family) = e.family() {
        return icons::msix_logo(&packages.get(&family.to_lowercase())?.root);
    }
    let file = subject(e)?;
    let resource = file.extension().is_some_and(|x| ["exe", "dll", "ico"].iter().any(|r| x.eq_ignore_ascii_case(r)));
    // Not over the network.
    if file.to_string_lossy().starts_with("\\\\") {
        return None;
    }
    let file = in_system_folder(&file);
    if !file.is_file() {
        return None;
    }
    let source = if resource { icons::Source::Resource { file, index: 0 } } else { icons::Source::Shortcut(file) };
    icons::cached(&source, dir, used)
}

/// Bare names such as `explorer.exe` are found in the Windows folders.
fn in_system_folder(file: &Path) -> PathBuf {
    if file.components().count() == 1
        && let Some(windows) = std::env::var_os("SystemRoot").map(PathBuf::from)
    {
        for dir in [windows.join("System32"), windows] {
            if dir.join(file).is_file() {
                return dir.join(file);
            }
        }
    }
    file.to_path_buf()
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain([0]).collect()
}

/// A package's display name, which may be a resource in the package:
/// `ms-resource:AppName` stands for `ms-resource://<package>/Resources/AppName`.
fn display_name(text: &str, full_name: &str) -> Option<String> {
    use windows_sys::Win32::UI::Shell::SHLoadIndirectString;
    let Some(resource) = text.strip_prefix("ms-resource:") else {
        return (!text.trim().is_empty() && !text.starts_with('@')).then(|| text.to_string());
    };
    let uri = if resource.starts_with("//") {
        text.to_string()
    } else {
        let package = full_name.split('_').next()?;
        let path = resource.trim_start_matches('/');
        let path = if path.contains('/') { path.to_string() } else { format!("Resources/{path}") };
        format!("ms-resource://{package}/{path}")
    };
    let text = format!("@{{{full_name}?{uri}}}");
    let source = wide(text.as_ref());
    let mut buf = [0u16; 512];
    // SAFETY: the source is NUL-terminated and the buffer's length is passed.
    let hr = unsafe { SHLoadIndirectString(source.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, std::ptr::null_mut()) };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (hr >= 0 && len > 0).then(|| String::from_utf16_lossy(&buf[..len]))
}

/// The description and company in a program's version information.
fn version_strings(file: &Path) -> Option<(Option<String>, Option<String>)> {
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    if file.to_string_lossy().starts_with("\\\\") {
        return None;
    }
    let path = wide(in_system_folder(file).as_os_str());
    // SAFETY: the path is NUL-terminated and the buffer has the size asked for.
    let data = unsafe {
        let size = GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut());
        if size == 0 {
            return None;
        }
        // u32s, so the block is aligned.
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        data
    };
    let query = |block: &str| -> Option<Vec<u16>> {
        let name = wide(block.as_ref());
        let (mut value, mut len) = (std::ptr::null_mut(), 0u32);
        // SAFETY: on success `value` points to `len` UTF-16 units (bytes for
        // the translation table, hence the bound below) inside `data`.
        unsafe {
            if VerQueryValueW(data.as_ptr().cast(), name.as_ptr(), &mut value, &mut len) == 0 || value.is_null() {
                return None;
            }
            let len = if block.starts_with("\\Var") { len / 2 } else { len };
            Some(std::slice::from_raw_parts(value.cast::<u16>(), len as usize).to_vec())
        }
    };
    let table = query(r"\VarFileInfo\Translation")?;
    let (lang, page) = (*table.first()?, *table.get(1)?);
    let text = |name: &str| {
        let value = query(&format!(r"\StringFileInfo\{lang:04x}{page:04x}\{name}"))?;
        let text = String::from_utf16_lossy(&value).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
        (!text.is_empty()).then_some(text)
    };
    Some((text("FileDescription"), text("CompanyName")))
}

// --- Scheduled tasks ----------------------------------------------------

use windows::Win32::System::TaskScheduler as ts;
use windows::Win32::System::Variant::VARIANT;
use windows::core::BSTR;

fn scheduler() -> anyhow::Result<ts::ITaskService> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    // SAFETY: the callers have initialised COM on this thread.
    unsafe {
        let service: ts::ITaskService = CoCreateInstance(&ts::TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        service.Connect(&empty, &empty, &empty, &empty)?;
        Ok(service)
    }
}

/// Whether a user id in a trigger (a SID, `PC\name` or `name`) is this user.
fn is_me(user: &str) -> bool {
    static ME: std::sync::OnceLock<(Option<String>, String)> = std::sync::OnceLock::new();
    let (sid, name) = ME.get_or_init(|| {
        let profile = std::env::var("USERPROFILE").unwrap_or_default();
        let list =
            RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList");
        let sid = list.ok().and_then(|list| {
            list.enum_keys().flatten().find(|sid| {
                list.open_subkey(sid)
                    .and_then(|k| k.get_value::<String, _>("ProfileImagePath"))
                    .is_ok_and(|p| icons::expand_env(&p).eq_ignore_ascii_case(&profile))
            })
        });
        (sid, std::env::var("USERNAME").unwrap_or_default())
    });
    if user.to_uppercase().starts_with("S-1-") {
        return sid.as_ref().is_none_or(|s| s.eq_ignore_ascii_case(user));
    }
    user.rsplit('\\').next().is_some_and(|u| u.eq_ignore_ascii_case(name))
}

fn tasks(out: &mut Vec<Entry>) -> anyhow::Result<()> {
    let service = scheduler()?;
    // SAFETY: plain COM calls on interfaces that live as long as the calls.
    let mut folders = vec![unsafe { service.GetFolder(&BSTR::from("\\"))? }];
    while let Some(folder) = folders.pop() {
        unsafe {
            if let Ok(children) = folder.GetFolders(0) {
                for i in 1..=children.Count().unwrap_or(0) {
                    folders.extend(children.get_Item(&VARIANT::from(i)));
                }
            }
            let Ok(list) = folder.GetTasks(ts::TASK_ENUM_HIDDEN.0) else { continue };
            for i in 1..=list.Count().unwrap_or(0) {
                let Ok(task) = list.get_Item(&VARIANT::from(i)) else { continue };
                let (Ok(path), Ok(xml)) = (task.Path(), task.Xml()) else { continue };
                let Some(info) = task_info(&xml.to_string(), &is_me) else { continue };
                let mut e = Entry::new(Place::Task, &path.to_string(), info.command);
                e.enabled = task.Enabled().is_ok_and(|on| on.as_bool());
                e.other_triggers = info.other_triggers;
                out.push(e);
            }
        }
    }
    Ok(())
}

/// A task's folder and name.
fn task_path(key: &str) -> (&str, &str) {
    match key.rsplit_once('\\') {
        Some(("", name)) => ("\\", name),
        Some(parts) => parts,
        None => ("\\", key),
    }
}

// --- Changing -----------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    Switch(bool),
    Remove,
}

/// Whether Windows refused a change for lack of administrator rights.
fn is_denied(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
            || c.downcast_ref::<windows::core::Error>().is_some_and(|e| e.code().0 as u32 == 0x8007_0005)
    })
}

fn delete_value(key: std::io::Result<RegKey>, name: &str) -> std::io::Result<()> {
    match key.and_then(|k| k.delete_value(name)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn write_approved(roots: &Roots, place: Place, key: &str, on: bool) -> anyhow::Result<()> {
    let (hive, path) = approved_key(place).context("this entry cannot be switched")?;
    let old = roots.approved_bytes(place, key);
    let value = approved_value(old.as_deref(), on, std::time::SystemTime::now());
    roots.create(hive, &path)?.set_raw_value(key, &RegValue { bytes: value.to_vec().into(), vtype: REG_BINARY })?;
    Ok(())
}

/// Makes the change with this process's rights.
fn apply(roots: &Roots, e: &Entry, change: Change) -> anyhow::Result<()> {
    match (e.place, change) {
        (Place::Run(_) | Place::StartupFolder { .. }, Change::Switch(on)) => write_approved(roots, e.place, &e.key, on),
        (Place::Run(hive), Change::Remove) => {
            roots.open(hive, &run_key(hive), KEY_SET_VALUE)?.delete_value(&e.key)?;
            forget(roots, e);
            Ok(())
        }
        (Place::StartupFolder { all_users }, Change::Remove) => {
            recycle(&roots.folder(all_users).context("no Startup folder")?.join(&e.key))?;
            forget(roots, e);
            Ok(())
        }
        (Place::Store, Change::Switch(on)) => {
            let path = format!(r"{APP_MODEL}\SystemAppData\{}", e.key);
            let key = roots.open(Hive::User, &path, KEY_SET_VALUE)?;
            key.set_value("State", &if on { 2u32 } else { 1 })?;
            if on {
                key.set_value("UserEnabledStartupOnce", &1u32)?;
            }
            Ok(())
        }
        (Place::Task, change) => {
            let service = scheduler()?;
            let (folder, name) = task_path(&e.key);
            // SAFETY: plain COM calls.
            unsafe {
                let folder = service.GetFolder(&BSTR::from(folder))?;
                match change {
                    Change::Switch(on) => folder.GetTask(&BSTR::from(name))?.SetEnabled(on.into())?,
                    Change::Remove => folder.DeleteTask(&BSTR::from(name), 0)?,
                }
            }
            Ok(())
        }
        _ => anyhow::bail!("this entry cannot be changed"),
    }
}

/// Drops a removed entry's on/off state; a leftover does no harm.
fn forget(roots: &Roots, e: &Entry) {
    if let Some((hive, path)) = approved_key(e.place) {
        let _ = delete_value(roots.open(hive, &path, KEY_SET_VALUE), &e.key);
    }
}

/// Moves a file to the Recycle Bin.
fn recycle(file: &Path) -> anyhow::Result<()> {
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    let mut from = wide(file.as_os_str());
    from.push(0); // The list of files ends with a second NUL.
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16;
    // SAFETY: `from` is double-NUL-terminated and outlives the call.
    match unsafe { SHFileOperationW(&mut op) } {
        0 if op.fAnyOperationsAborted == 0 => Ok(()),
        // DE_ACCESSDENIEDSRC and ERROR_ACCESS_DENIED
        0x78 | 5 => Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()),
        code => anyhow::bail!("could not delete {} (error {code:#x})", file.display()),
    }
}

/// A PowerShell expression for `text`. Names come from other programs and
/// the script runs as administrator, so they are never part of its source.
fn ps_text(text: &str) -> String {
    format!(
        "[Text.Encoding]::Unicode.GetString([Convert]::FromBase64String('{}'))",
        crate::process::encode_command(text)
    )
}

/// The same change as a script for an administrator.
fn admin_script(roots: &Roots, e: &Entry, change: Change) -> anyhow::Result<String> {
    let key = ps_text(&e.key);
    let approved = |body: &str| -> anyhow::Result<String> {
        let (_, path) = approved_key(e.place).context("this entry cannot be switched")?;
        Ok(format!("$k=[Microsoft.Win32.Registry]::LocalMachine.CreateSubKey('{path}'); {body}; $k.Close()"))
    };
    let body = match (e.place, change) {
        (Place::Run(Hive::User) | Place::Store | Place::RunOnce(_) | Place::Policy(_), _) => {
            anyhow::bail!("Windows did not allow the change")
        }
        (Place::Run(_) | Place::StartupFolder { .. }, Change::Switch(on)) => {
            let old = roots.approved_bytes(e.place, &e.key);
            let bytes = approved_value(old.as_deref(), on, std::time::SystemTime::now()).map(|b| b.to_string());
            approved(&format!("$k.SetValue($n,[byte[]]({}),'Binary')", bytes.join(",")))?
        }
        (Place::Run(hive), Change::Remove) => format!(
            "$r=[Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('{}',$true); $r.DeleteValue($n); $r.Close(); {}",
            run_key(hive),
            approved("$k.DeleteValue($n,$false)")?
        ),
        (Place::StartupFolder { all_users }, Change::Remove) => {
            let file = roots.folder(all_users).context("no Startup folder")?.join(&e.key);
            format!(
                "Add-Type -AssemblyName Microsoft.VisualBasic; \
                 [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile({},'OnlyErrorDialogs','SendToRecycleBin'); {}",
                ps_text(&file.display().to_string()),
                approved("$k.DeleteValue($n,$false)")?
            )
        }
        (Place::Task, change) => {
            let (folder, name) = task_path(&e.key);
            let action = match change {
                Change::Switch(on) => format!("$f.GetTask($t).Enabled=${on}"),
                Change::Remove => "$f.DeleteTask($t,0)".to_string(),
            };
            format!(
                "$s=New-Object -ComObject Schedule.Service; $s.Connect(); $f=$s.GetFolder({}); $t={}; {action}",
                ps_text(folder),
                ps_text(name)
            )
        }
    };
    Ok(format!(
        "$ErrorActionPreference='Stop'; $n={key}; try {{ {body}; $global:LASTEXITCODE=0 }} \
         catch {{ $_.Exception.Message; $global:LASTEXITCODE=1 }}"
    ))
}

/// The entry as it is now. Reads the slower places only for their entries.
fn current(entry: &Entry) -> Option<Entry> {
    let roots = Roots { system: matches!(entry.place, Place::Store | Place::Task), ..Roots::real() };
    let packages = if entry.place == Place::Store { store_packages() } else { HashMap::new() };
    entries(&roots, &packages).into_iter().find(|e| e.id() == entry.id())
}

/// Makes a change, asking for an administrator only when Windows refuses it
/// without, and checks that it took effect.
async fn change(entry: Entry, change: Change, log: PathBuf) -> anyhow::Result<()> {
    let first = entry.clone();
    let refused = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<String>> {
        let _com = Apartment::enter();
        let roots = Roots::real();
        let now = current(&first).context("the entry does not exist any more")?;
        anyhow::ensure!(now.command == first.command, "the entry was changed in the meantime; look at it again");
        match apply(&roots, &first, change) {
            Ok(()) => Ok(None),
            Err(e) if is_denied(&e) => admin_script(&roots, &first, change).map(Some),
            Err(e) => Err(e),
        }
    })
    .await??;
    let mut output = String::new();
    if let Some(script) = refused {
        let out =
            crate::process::run_elevated_script(&script, &log, std::time::Duration::from_secs(120), |_| {}).await?;
        output = out.tail(3);
    }
    let after = tokio::task::spawn_blocking(move || {
        let _com = Apartment::enter();
        current(&entry)
    })
    .await?;
    let done = match change {
        Change::Remove => after.is_none(),
        Change::Switch(on) => after.is_some_and(|e| e.enabled == on),
    };
    anyhow::ensure!(done, "Windows did not make the change. {output}");
    Ok(())
}

/// Switches an entry on or off, as Task Manager does. `log` is a scratch
/// file for the administrator's part.
pub async fn set_enabled(entry: Entry, on: bool, log: PathBuf) -> anyhow::Result<()> {
    anyhow::ensure!(entry.can_switch(), "this entry cannot be switched");
    change(entry, Change::Switch(on), log).await
}

/// Deletes an entry. A file of the Startup folder goes to the Recycle Bin.
pub async fn remove(entry: Entry, log: PathBuf) -> anyhow::Result<()> {
    anyhow::ensure!(entry.can_remove(), "this entry cannot be removed");
    change(entry, Change::Remove, log).await
}

// --- Adding -------------------------------------------------------------

/// Whether two paths are the same file, also when one is written in its
/// short form (`C:\PROGRA~1`), which shortcuts replace with the long one.
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
        || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The entry that already starts what `new` would.
fn existing(entries: Vec<Entry>, new: &NewEntry) -> Option<Entry> {
    let program = match &new.target {
        Target::Packaged(_) => None,
        Target::Program(p) => Some(p.clone()),
        Target::Shortcut(l) => shortcut::read(l).ok().map(|(p, _)| p).filter(|p| !p.as_os_str().is_empty()),
    };
    let mut same: Vec<Entry> = entries
        .into_iter()
        .filter(|e| match (&new.target, &program) {
            (Target::Packaged(id), _) => {
                e.family().is_some_and(|f| id.split('!').next().is_some_and(|n| n.eq_ignore_ascii_case(f)))
            }
            (_, Some(p)) => {
                e.program.as_deref().is_some_and(|q| same_path(p, q))
                    && (new.args.trim().is_empty() || new.args.trim() == e.args)
            }
            _ => false,
        })
        // Tasks often do something else with the app's program.
        .filter(|e| e.can_switch() && e.place != Place::Task)
        .collect();
    same.sort_by_key(|e| !e.enabled);
    same.into_iter().next()
}

/// Puts a shortcut into the user's Startup folder.
fn create(roots: &Roots, new: &NewEntry) -> anyhow::Result<()> {
    let dir = roots.user_folder.as_ref().context("no Startup folder")?;
    let base = crate::asset_pick::safe_file_name(new.name.trim());
    let base = if base.is_empty() { "App".to_string() } else { base };
    let file = (1..)
        .map(|n| if n == 1 { format!("{base}.lnk") } else { format!("{base} ({n}).lnk") })
        .find(|f| !dir.join(f).exists())
        .expect("a free name");
    let link = dir.join(&file);
    let args = new.args.trim();
    match &new.target {
        Target::Program(program) => {
            anyhow::ensure!(program.is_file(), "{} does not exist", program.display());
            shortcut::create_with(&link, program, args, "")?;
        }
        Target::Shortcut(source) if args.is_empty() => {
            std::fs::create_dir_all(dir)?;
            std::fs::copy(source, &link).with_context(|| format!("could not copy {}", source.display()))?;
        }
        Target::Shortcut(source) => {
            let (program, own) = shortcut::read(source)?;
            anyhow::ensure!(!program.as_os_str().is_empty(), "this app does not take arguments");
            shortcut::create_with(&link, &program, format!("{own} {args}").trim(), "")?;
        }
        Target::Packaged(id) => {
            anyhow::ensure!(args.is_empty(), "Store apps do not take arguments");
            let explorer = in_system_folder(Path::new("explorer.exe"));
            shortcut::create_with(&link, &explorer, &format!("shell:AppsFolder\\{id}"), "")?;
        }
    }
    // An earlier file of this name may have been switched off.
    let place = Place::StartupFolder { all_users: false };
    if roots.approved_bytes(place, &file).is_some() {
        write_approved(roots, place, &file, true)?;
    }
    Ok(())
}

/// Starts something with Windows from now on. If it has an entry that is
/// switched off, that one is switched on.
pub async fn add(new: NewEntry, log: PathBuf) -> anyhow::Result<Added> {
    let found = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<Entry>> {
        let _com = Apartment::enter();
        let roots = Roots::real();
        match existing(entries(&roots, &store_packages()), &new) {
            Some(e) if e.enabled => anyhow::bail!("{} already starts with Windows ({})", new.name, e.place.label()),
            Some(e) => Ok(Some(e)),
            None => create(&roots, &new).map(|()| None),
        }
    })
    .await??;
    match found {
        Some(e) => {
            set_enabled(e.clone(), true, log).await?;
            Ok(Added::SwitchedOn(Box::new(e)))
        }
        None => Ok(Added::New),
    }
}

// --- App Manager's own entry --------------------------------------------

fn value_enabled(roots: &Roots, name: &str) -> bool {
    let place = Place::Run(Hive::User);
    roots.open(Hive::User, &run_key(Hive::User), KEY_READ).is_ok_and(|k| k.get_value::<String, _>(name).is_ok())
        && approved(roots.approved_bytes(place, name).as_deref())
}

fn set_value(roots: &Roots, name: &str, command: Option<&str>) -> anyhow::Result<()> {
    let place = Place::Run(Hive::User);
    match command {
        Some(command) => {
            roots.create(Hive::User, &run_key(Hive::User))?.set_value(name, &command)?;
            if !approved(roots.approved_bytes(place, name).as_deref()) {
                write_approved(roots, place, name, true)?;
            }
        }
        None => {
            delete_value(roots.open(Hive::User, &run_key(Hive::User), KEY_SET_VALUE), name)?;
            forget(roots, &Entry::new(place, name, String::new()));
        }
    }
    Ok(())
}

/// Whether the user's Run value `name` exists and is switched on.
pub fn run_value_enabled(name: &str) -> bool {
    value_enabled(&Roots::real(), name)
}

/// Writes the user's Run value `name` and switches it on, or deletes it.
pub fn set_run_value(name: &str, command: Option<&str>) -> anyhow::Result<()> {
    set_value(&Roots::real(), name, command)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway registry key and folder, removed at the end.
    struct Sandbox {
        roots: Roots,
        key: String,
        dir: PathBuf,
    }

    impl Sandbox {
        fn new(name: &str) -> Sandbox {
            let key = format!(r"Software\AppManagerTest-{}-{name}", std::process::id());
            let dir = std::env::temp_dir().join(format!("am-autostart-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["user", "common"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            let roots = Roots {
                user: (HKEY_CURRENT_USER, format!(r"{key}\user\")),
                machine: (HKEY_CURRENT_USER, format!(r"{key}\machine\")),
                user_folder: Some(dir.join("user")),
                common_folder: Some(dir.join("common")),
                system: false,
            };
            Sandbox { roots, key, dir }
        }

        fn entries(&self) -> Vec<Entry> {
            entries(&self.roots, &HashMap::new())
        }

        fn only(&self) -> Entry {
            let all = self.entries();
            assert_eq!(all.len(), 1, "{all:?}");
            all.into_iter().next().unwrap()
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.key);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn registry_entries() {
        let s = Sandbox::new("run");
        // Names other programs may choose.
        for (hive, name) in [(Hive::User, "It's [a] *"), (Hive::Machine, "b"), (Hive::Machine32, "c")] {
            s.roots.create(hive, &run_key(hive)).unwrap().set_value(name, &r#""C:\gone\x.exe" -a"#).unwrap();
            let e = s.only();
            assert_eq!((e.place, e.key.as_str(), e.enabled, e.missing), (Place::Run(hive), name, true, true));
            apply(&s.roots, &e, Change::Switch(false)).unwrap();
            assert!(!s.only().enabled);
            apply(&s.roots, &e, Change::Switch(true)).unwrap();
            assert!(s.only().enabled);
            apply(&s.roots, &e, Change::Remove).unwrap();
            assert!(s.entries().is_empty());
            assert_eq!(s.roots.approved_bytes(e.place, name), None);
        }
        s.roots.create(Hive::User, &format!(r"{CURRENT}\RunOnce")).unwrap().set_value("o", &"x.exe").unwrap();
        let once = s.only();
        assert!(!once.can_switch() && !once.can_remove());
        assert!(apply(&s.roots, &once, Change::Remove).is_err());
    }

    #[test]
    fn startup_folder() {
        let _com = Apartment::enter();
        let s = Sandbox::new("folder");
        std::fs::write(s.dir.join("user/desktop.ini"), "").unwrap();
        let program = s.dir.join("My App.exe");
        std::fs::write(&program, "").unwrap();
        let new =
            NewEntry { name: "My: App".into(), target: Target::Program(program.clone()), args: "-min \"a b\"".into() };
        create(&s.roots, &new).unwrap();
        let e = s.only();
        assert!(same_path(e.program.as_deref().unwrap(), &program), "{e:?}");
        assert_eq!((e.args.as_str(), e.enabled, e.missing), ("-min \"a b\"", true, false));
        assert_eq!(existing(s.entries(), &new).map(|e| e.id()), Some(e.id()));
        // Other arguments are another entry, under another file name.
        let other = NewEntry { args: "-max".into(), ..new.clone() };
        assert_eq!(existing(s.entries(), &other), None);
        create(&s.roots, &other).unwrap();
        assert_eq!(s.entries().len(), 2);

        apply(&s.roots, &e, Change::Switch(false)).unwrap();
        assert_eq!(s.entries().iter().filter(|e| e.enabled).count(), 1);
        // Deleted by hand while switched off: a new one starts again.
        std::fs::remove_file(s.dir.join("user").join(&e.key)).unwrap();
        create(&s.roots, &new).unwrap();
        assert!(s.entries().iter().all(|e| e.enabled));
        std::fs::remove_file(&program).unwrap();
        assert!(s.entries().iter().all(|e| e.missing));
        assert!(create(&s.roots, &new).is_err(), "the program is gone");
    }

    #[test]
    fn store_app_shortcut() {
        let _com = Apartment::enter();
        let s = Sandbox::new("store");
        let new = NewEntry {
            name: "Notes".into(),
            target: Target::Packaged("Some.Notes_abc!App".into()),
            args: String::new(),
        };
        create(&s.roots, &new).unwrap();
        let e = s.only();
        assert_eq!(e.family(), Some("Some.Notes_abc"));
        assert!(!e.missing);
        assert!(existing(s.entries(), &new).is_some());
    }

    #[test]
    fn own_value() {
        let s = Sandbox::new("own");
        let place = Place::Run(Hive::User);
        assert!(!value_enabled(&s.roots, "Me"));
        set_value(&s.roots, "Me", Some("me.exe")).unwrap();
        assert!(value_enabled(&s.roots, "Me"));
        // Switched off in Task Manager: off here too, and turning it on works.
        write_approved(&s.roots, place, "Me", false).unwrap();
        assert!(!value_enabled(&s.roots, "Me"));
        set_value(&s.roots, "Me", Some("me.exe")).unwrap();
        assert!(value_enabled(&s.roots, "Me"));
        set_value(&s.roots, "Me", None).unwrap();
        set_value(&s.roots, "Me", None).unwrap();
        assert!(!value_enabled(&s.roots, "Me"));
    }

    #[test]
    fn admin_scripts_hold_no_names() {
        let s = Sandbox::new("script");
        // PowerShell reads ’ as a quote.
        let evil = "a’; Remove-Item x; ‘'\"";
        for place in [Place::Run(Hive::Machine), Place::Task, Place::StartupFolder { all_users: true }] {
            for change in [Change::Switch(false), Change::Remove] {
                let script = admin_script(&s.roots, &Entry::new(place, evil, String::new()), change).unwrap();
                assert!(!script.contains("Remove-Item"), "{script}");
            }
        }
        assert_eq!(task_path(r"\A b\C"), (r"\A b", "C"));
        assert_eq!(task_path(r"\C"), ("\\", "C"));
    }

    /// What an administrator runs, here against the throwaway key.
    #[test]
    fn admin_scripts_work() {
        let s = Sandbox::new("admin");
        let run = |change: Change, e: &Entry| {
            let script = admin_script(&s.roots, e, change)
                .unwrap()
                .replace("LocalMachine", "CurrentUser")
                .replace("('Software", &format!(r"('{}\machine\Software", s.key));
            let script = format!("{script}; exit $LASTEXITCODE");
            let args = ["-NoProfile", "-NonInteractive", "-EncodedCommand", &crate::process::encode_command(&script)];
            let out = std::process::Command::new("powershell.exe").args(args).output().unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let name = "It’s [a] * 'b'";
        let hive = Hive::Machine32;
        s.roots.create(hive, &run_key(hive)).unwrap().set_value(name, &"x.exe").unwrap();
        s.roots.create(hive, &run_key(hive)).unwrap().set_value("It’s [a] * other", &"y.exe").unwrap();
        let find = || s.entries().into_iter().find(|e| e.key == name);
        let e = find().unwrap();
        assert_eq!(run(Change::Switch(false), &e).0, Some(0));
        assert!(!find().unwrap().enabled);
        assert_eq!(run(Change::Switch(true), &e).0, Some(0));
        assert!(find().unwrap().enabled);
        assert_eq!(run(Change::Remove, &e).0, Some(0));
        assert_eq!(s.only().key, "It’s [a] * other");
        let (code, output) = run(Change::Remove, &e);
        assert_eq!(code, Some(1), "it is gone already");
        assert!(!output.trim().is_empty(), "the reason is reported");
    }

    /// Lists this PC's entries: `cargo test -p am-sources autostart_live -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads this PC"]
    fn autostart_live() {
        let dir = std::env::temp_dir().join("am-autostart-icons");
        let t = std::time::Instant::now();
        let all = scan(&[], &dir);
        println!("{} entries in {:?}", all.len(), t.elapsed());
        for e in all.iter().filter(|e| !e.windows) {
            println!(
                "{} | {} | {} | {} | on={} missing={} icon={} | {}",
                e.name,
                e.publisher,
                e.place.label(),
                e.key,
                e.enabled,
                e.missing,
                e.icon.is_some(),
                e.command
            );
        }
        println!("part of Windows: {}", all.iter().filter(|e| e.windows).count());
    }
}
