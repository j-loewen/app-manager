//! Downloading and installing GitHub release assets.

pub(crate) mod zip_install;

use crate::process::{self, ps_quote, split_args};
use am_core::InstallMethod;
use am_core::source::{ProgressFn, report};
use anyhow::Context;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub use zip_install::install_zip;

const INSTALL_TIMEOUT: Duration = Duration::from_secs(60 * 30);

/// Downloads `url` into `dir/file_name`, reporting progress.
pub async fn download(
    http: &reqwest::Client,
    url: &str,
    dir: &Path,
    file_name: &str,
    progress: &ProgressFn,
) -> anyhow::Result<PathBuf> {
    tokio::fs::create_dir_all(dir).await?;
    let safe_name: String = file_name.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let dest = dir.join(&safe_name);
    let part = dir.join(format!("{safe_name}.part"));
    let mut resp =
        http.get(url).send().await?.error_for_status().with_context(|| format!("download of {file_name} failed"))?;
    let total = resp.content_length();
    // Declared before the file, so the file is closed first when a failed
    // or cancelled download drops both.
    let mut guard = PartFile(Some(part.clone()));
    let mut file = tokio::fs::File::create(&part).await?;
    let mut done: u64 = 0;
    let mut last_report = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        if done - last_report > 256 * 1024 || Some(done) == total {
            last_report = done;
            let mb = done as f64 / 1_048_576.0;
            let text = match total {
                Some(t) => format!("Downloading {file_name} ({mb:.1} of {:.1} MB)", t as f64 / 1_048_576.0),
                None => format!("Downloading {file_name} ({mb:.1} MB)"),
            };
            report(progress, text, total.map(|t| done as f32 / t.max(1) as f32));
        }
    }
    file.flush().await?;
    drop(file);
    if let Some(t) = total {
        anyhow::ensure!(done == t, "download of {file_name} was incomplete ({done} of {t} bytes)");
    }
    tokio::fs::rename(&part, &dest).await?;
    guard.0 = None;
    Ok(dest)
}

/// Installs a portable program that is a single `.exe`: copies it into
/// `target` as `exe_name`, replacing the old one (which fails while it runs).
pub async fn install_portable_exe(file: &Path, target: &Path, exe_name: &str) -> anyhow::Result<PathBuf> {
    tokio::fs::create_dir_all(target).await?;
    let dest = target.join(exe_name);
    let staging = target.join(format!(".{exe_name}.am-new"));
    tokio::fs::copy(file, &staging).await?;
    if let Err(e) = tokio::fs::rename(&staging, &dest).await {
        let _ = tokio::fs::remove_file(&staging).await;
        return Err(e).with_context(|| format!("could not replace {} — close the app and try again", dest.display()));
    }
    Ok(dest)
}

/// Deletes an unfinished download unless it was completed.
struct PartFile(Option<PathBuf>);

impl Drop for PartFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub async fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = std::fs::File::open(&path)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        anyhow::Ok(hex(&hasher.finalize()))
    })
    .await?
}

/// Finds the hash for `file_name` in a `SHA256SUMS`-style file
/// (`<hash>  <name>`, `<hash> *<name>`, or a single bare hash).
pub fn parse_sha256sums(text: &str, file_name: &str) -> Option<String> {
    let is_hash = |s: &str| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit());
    let mut lone = None;
    let mut lines = 0;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        lines += 1;
        let mut parts = line.splitn(2, char::is_whitespace);
        let first = parts.next().unwrap_or("");
        let rest = parts.next().map(|r| r.trim().trim_start_matches('*').trim());
        // BSD style: SHA256 (file) = hash
        if let Some(inner) = line.strip_prefix("SHA256 (") {
            if let Some((name, hash)) = inner.split_once(") = ")
                && name == file_name
                && is_hash(hash.trim())
            {
                return Some(hash.trim().to_ascii_lowercase());
            }
            continue;
        }
        match rest {
            Some(name) if is_hash(first) => {
                let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
                if name == file_name {
                    return Some(first.to_ascii_lowercase());
                }
            }
            None if is_hash(first) => lone = Some(first.to_ascii_lowercase()),
            _ => {}
        }
    }
    if lines == 1 { lone } else { None }
}

/// The setup tool an `.exe` installer was built with, which decides its
/// silent switches and whether it can be told where to install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallerKind {
    Inno,
    Nsis,
    /// WiX Burn bundles (often around MSI packages).
    Burn,
    Unknown,
}

impl InstallerKind {
    pub fn label(self) -> &'static str {
        match self {
            InstallerKind::Inno => "Inno Setup",
            InstallerKind::Nsis => "NSIS",
            InstallerKind::Burn => "WiX",
            InstallerKind::Unknown => "unknown",
        }
    }
}

/// Recognizes the setup tool from markers in the first megabytes, where
/// the installers keep their manifest and section table.
pub fn installer_kind_of(bytes: &[u8]) -> InstallerKind {
    let has = |marker: &[u8]| bytes.windows(marker.len()).any(|w| w == marker);
    if has(b"JR.Inno.Setup") || has(b"Inno Setup Setup Data") {
        InstallerKind::Inno
    } else if has(b"Nullsoft.NSIS") || has(b"Nullsoft Install System") {
        InstallerKind::Nsis
    } else if has(b".wixburn") {
        InstallerKind::Burn
    } else {
        InstallerKind::Unknown
    }
}

pub fn installer_kind(file: &Path) -> std::io::Result<InstallerKind> {
    use std::io::Read;
    let mut head = Vec::with_capacity(4 << 20);
    std::fs::File::open(file)?.take(4 << 20).read_to_end(&mut head)?;
    Ok(installer_kind_of(&head))
}

/// The command line of an installer: normal arguments, and a tail passed
/// as written (NSIS wants `/D=` last and unquoted, MSI wants `PROP="x y"`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstallerArgs {
    pub args: Vec<String>,
    pub raw: String,
}

/// Arguments for an EXE installer. `args` empty picks the silent switches
/// of its kind; `dir` adds the folder where the kind supports it.
pub fn exe_args(kind: InstallerKind, args: &str, dir: &str) -> InstallerArgs {
    let mut out = InstallerArgs {
        args: if args.trim().is_empty() {
            split_args(match kind {
                InstallerKind::Inno => "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-",
                InstallerKind::Nsis => "/S",
                InstallerKind::Burn => "/quiet /norestart",
                InstallerKind::Unknown => "",
            })
        } else {
            split_args(args)
        },
        raw: String::new(),
    };
    let dir = dir.trim();
    if !dir.is_empty() {
        match kind {
            InstallerKind::Inno => out.args.push(format!("/DIR={dir}")),
            InstallerKind::Nsis => out.raw = format!("/D={dir}"),
            InstallerKind::Burn | InstallerKind::Unknown => {}
        }
    }
    out
}

/// Arguments for `msiexec`; the folder goes into the properties MSI
/// packages commonly use for it.
pub fn msi_args(file: &Path, args: &str, dir: &str) -> InstallerArgs {
    let mut out = InstallerArgs { args: vec!["/i".into(), file.display().to_string()], raw: String::new() };
    out.args.extend(split_args(if args.trim().is_empty() { "/qn /norestart" } else { args }));
    let dir = dir.trim().trim_end_matches('\\');
    if !dir.is_empty() {
        out.raw = format!(r#"INSTALLDIR="{dir}" INSTALLFOLDER="{dir}" APPLICATIONFOLDER="{dir}""#);
    }
    out
}

/// Runs an installer and waits for it. Elevates through UAC when Windows
/// says the installer needs administrator rights.
pub async fn install(file: &Path, method: &InstallMethod, progress: &ProgressFn) -> anyhow::Result<()> {
    install_into(file, method, "", progress).await
}

/// Like [`install`], with the folder an EXE or MSI installer should use
/// (empty: its default).
pub async fn install_into(file: &Path, method: &InstallMethod, dir: &str, progress: &ProgressFn) -> anyhow::Result<()> {
    match method {
        InstallMethod::Exe { args } => {
            let path = file.to_path_buf();
            let kind = tokio::task::spawn_blocking(move || installer_kind(&path)).await??;
            if kind == InstallerKind::Unknown && args.trim().is_empty() {
                report(progress, "Running the installer (it may show its own window)…", None);
            } else {
                report(progress, format!("Running the installer ({})…", kind.label()), None);
            }
            if !dir.trim().is_empty() && matches!(kind, InstallerKind::Burn | InstallerKind::Unknown) {
                tracing::info!("{} installer: cannot choose its folder, it uses its default", kind.label());
            }
            run_installer(file, &exe_args(kind, args, dir), false).await
        }
        InstallMethod::Msi { args } => {
            report(progress, "Running the MSI installer…", None);
            run_installer(Path::new("msiexec.exe"), &msi_args(file, args, dir), true).await
        }
        InstallMethod::Msix => {
            report(progress, "Installing the MSIX package…", None);
            let script = format!(
                "$ErrorActionPreference='Stop'; Add-AppxPackage -Path {} -ForceApplicationShutdown -ForceUpdateFromAnyVersion",
                ps_quote(&file.display().to_string())
            );
            let out = process::run(
                "powershell.exe",
                &["-NoProfile", "-NonInteractive", "-Command", &script],
                INSTALL_TIMEOUT,
            )
            .await?;
            anyhow::ensure!(out.success(), "MSIX install failed: {}", out.tail(3));
            Ok(())
        }
        InstallMethod::Zip { target_dir, keep } => {
            anyhow::ensure!(!target_dir.trim().is_empty(), "no target folder is set for this ZIP app");
            report(progress, "Extracting…", None);
            let (file, target, keep) = (file.to_path_buf(), PathBuf::from(target_dir.trim()), keep.clone());
            tokio::task::spawn_blocking(move || install_zip(&file, &target, &keep)).await?
        }
        InstallMethod::Portable { target_dir, exe } => {
            anyhow::ensure!(!target_dir.trim().is_empty(), "no target folder is set for this portable app");
            report(progress, "Copying the program…", None);
            let name = if exe.trim().is_empty() {
                file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "app.exe".into())
            } else {
                exe.trim().to_string()
            };
            install_portable_exe(file, Path::new(target_dir.trim()), &name).await.map(|_| ())
        }
    }
}

/// Exit codes that mean success (3010/1641: success, restart needed).
fn is_success(code: i32) -> bool {
    matches!(code, 0 | 3010 | 1641)
}

async fn run_installer(program: &Path, command: &InstallerArgs, elevate: bool) -> anyhow::Result<()> {
    if !elevate {
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(&command.args).kill_on_drop(true);
        #[cfg(windows)]
        if !command.raw.is_empty() {
            cmd.raw_arg(&command.raw);
        }
        match cmd.spawn() {
            Ok(mut child) => {
                let status = tokio::time::timeout(INSTALL_TIMEOUT, child.wait())
                    .await
                    .context("the installer did not finish in time")??;
                let code = status.code().unwrap_or(-1);
                anyhow::ensure!(is_success(code), "{}", installer_failure(code));
                return Ok(());
            }
            // ERROR_ELEVATION_REQUIRED: the installer asks for admin rights.
            Err(e) if e.raw_os_error() == Some(740) => {}
            Err(e) => return Err(e).with_context(|| format!("could not start {}", program.display())),
        }
    }
    run_elevated(program, command).await
}

/// Starts a program through UAC and waits for it.
async fn run_elevated(program: &Path, command: &InstallerArgs) -> anyhow::Result<()> {
    let mut arg_list = command
        .args
        .iter()
        .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ");
    if !command.raw.is_empty() {
        arg_list = format!("{arg_list} {}", command.raw).trim().to_string();
    }
    let mut script = format!(
        "$ErrorActionPreference='Stop'; $p = Start-Process -FilePath {} -Verb RunAs -Wait -PassThru",
        ps_quote(&program.display().to_string())
    );
    if !arg_list.is_empty() {
        script.push_str(&format!(" -ArgumentList {}", ps_quote(&arg_list)));
    }
    script.push_str("; exit $p.ExitCode");
    let out = process::run("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", &script], INSTALL_TIMEOUT)
        .await?;
    match out.code {
        Some(c) if is_success(c) => Ok(()),
        Some(1) if out.stderr.contains("canceled") || out.stderr.contains("cancelled") => {
            anyhow::bail!("the administrator prompt was cancelled")
        }
        Some(code) => anyhow::bail!("{}", installer_failure(code)),
        None => anyhow::bail!("the installer ended without an exit code: {}", out.tail(2)),
    }
}

/// What a failed installer's exit code means, in a sentence.
fn installer_failure(code: i32) -> String {
    crate::errors::describe(code, crate::errors::installer(code))
        .unwrap_or_else(|| format!("The installer failed (exit code {}).", crate::errors::code_text(code)))
}

/// The version resource of an executable (Windows), e.g. `0.6.0.0`.
pub async fn file_version(path: &Path) -> anyhow::Result<Option<String>> {
    if !cfg!(windows) {
        return Ok(None);
    }
    let script = format!(
        "$v = (Get-Item -LiteralPath {}).VersionInfo; if ($v.ProductVersion) {{ $v.ProductVersion }} else {{ $v.FileVersion }}",
        ps_quote(&path.display().to_string())
    );
    let out = process::run(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        Duration::from_secs(30),
    )
    .await?;
    Ok(out.success().then(|| out.stdout.trim().to_string()).filter(|v| !v.is_empty()))
}

/// Runs `command` and extracts a version with `regex` (first capture group,
/// or the whole match). An empty regex looks for the first dotted number.
pub async fn command_version(command: &str, regex: &str) -> anyhow::Result<Option<String>> {
    let parts = split_args(command);
    let (program, args) = parts.split_first().context("empty version command")?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = process::run(program, &args, Duration::from_secs(30)).await?;
    let text = format!("{}\n{}", out.stdout, out.stderr);
    let re = regex::Regex::new(if regex.trim().is_empty() { r"\d+(?:\.\d+)+" } else { regex })?;
    Ok(re.captures(&text).map(|c| c.get(1).or_else(|| c.get(0)).map(|m| m.as_str().to_string()).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_kinds() {
        let pad = |marker: &[u8]| [vec![0u8; 5000], marker.to_vec(), vec![0u8; 100]].concat();
        assert_eq!(installer_kind_of(&pad(b"<assemblyIdentity name=\"JR.Inno.Setup\"")), InstallerKind::Inno);
        assert_eq!(installer_kind_of(&pad(b"name=\"Nullsoft.NSIS.exehead\"")), InstallerKind::Nsis);
        assert_eq!(installer_kind_of(&pad(b".wixburn")), InstallerKind::Burn);
        assert_eq!(installer_kind_of(&pad(b"MZ nothing")), InstallerKind::Unknown);
    }

    #[test]
    fn installer_arguments() {
        let inno = exe_args(InstallerKind::Inno, "", r"C:\Program Files\Tool");
        assert_eq!(
            inno.args,
            ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-", r"/DIR=C:\Program Files\Tool"]
        );
        assert_eq!(inno.raw, "");

        let nsis = exe_args(InstallerKind::Nsis, "", r"D:\My Apps\Tool");
        assert_eq!(nsis.args, ["/S"]);
        assert_eq!(nsis.raw, r"/D=D:\My Apps\Tool", "NSIS wants /D= last and unquoted");

        let custom = exe_args(InstallerKind::Nsis, "/S /NCRC", "");
        assert_eq!(custom, InstallerArgs { args: vec!["/S".into(), "/NCRC".into()], raw: String::new() });

        let unknown = exe_args(InstallerKind::Unknown, "", r"C:\Tool");
        assert!(unknown.args.is_empty() && unknown.raw.is_empty(), "unknown installers run as they are");

        let msi = msi_args(Path::new("a.msi"), "", r"C:\Tools\A B\");
        assert_eq!(msi.args, ["/i", "a.msi", "/qn", "/norestart"]);
        assert_eq!(
            msi.raw,
            r#"INSTALLDIR="C:\Tools\A B" INSTALLFOLDER="C:\Tools\A B" APPLICATIONFOLDER="C:\Tools\A B""#
        );
    }

    #[tokio::test]
    async fn portable_exe_is_copied_under_a_stable_name() {
        let dir = std::env::temp_dir().join(format!("am-portable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let download = dir.join("tool-1.2.exe");
        std::fs::write(&download, b"v1.2").unwrap();
        let target = dir.join("Tool");
        let exe = install_portable_exe(&download, &target, "tool.exe").await.unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"v1.2");
        std::fs::write(&download, b"v1.3").unwrap();
        install_portable_exe(&download, &target, "tool.exe").await.unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"v1.3");
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1, "no staging file left");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unfinished_downloads_are_deleted() {
        let dir = std::env::temp_dir().join(format!("am-part-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (dropped, kept) = (dir.join("a.part"), dir.join("b.part"));
        std::fs::write(&dropped, b"x").unwrap();
        std::fs::write(&kept, b"x").unwrap();
        drop(PartFile(Some(dropped.clone())));
        let mut done = PartFile(Some(kept.clone()));
        done.0 = None;
        drop(done);
        assert!(!dropped.exists(), "a cancelled download leaves nothing behind");
        assert!(kept.exists(), "a finished download is kept");
        std::fs::remove_dir_all(dir).unwrap();
    }

    const H1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const H2: &str = "ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    #[test]
    fn sha256sums_formats() {
        let text = format!("{H1}  magpie-0.6.0.apk\n{H2} *magpie-0.6.0-setup.exe\n");
        assert_eq!(
            parse_sha256sums(&text, "magpie-0.6.0-setup.exe").as_deref(),
            Some(H2.to_ascii_lowercase().as_str())
        );
        assert_eq!(parse_sha256sums(&text, "missing.exe"), None);
        assert_eq!(parse_sha256sums(&format!("{H1}\n"), "anything.zip").as_deref(), Some(H1));
        assert_eq!(parse_sha256sums(&format!("{H1}  dist/tool.zip\n"), "tool.zip").as_deref(), Some(H1));
        assert_eq!(parse_sha256sums(&format!("SHA256 (tool.zip) = {H1}\n"), "tool.zip").as_deref(), Some(H1));
    }

    #[tokio::test]
    async fn hashes_a_file() {
        let dir = std::env::temp_dir().join(format!("am-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("abc.txt");
        std::fs::write(&f, "abc").unwrap();
        assert_eq!(sha256_file(&f).await.unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
