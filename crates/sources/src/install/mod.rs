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

/// Runs an installer and waits for it. Elevates through UAC when Windows
/// says the installer needs administrator rights.
pub async fn install(file: &Path, method: &InstallMethod, progress: &ProgressFn) -> anyhow::Result<()> {
    match method {
        InstallMethod::Exe { args } => {
            report(progress, "Running the installer…", None);
            run_installer(file, &split_args(args), false).await
        }
        InstallMethod::Msi { args } => {
            report(progress, "Running the MSI installer…", None);
            let mut all = vec!["/i".to_string(), file.display().to_string()];
            all.extend(split_args(if args.trim().is_empty() { "/qn /norestart" } else { args }));
            run_installer(Path::new("msiexec.exe"), &all, true).await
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
    }
}

/// Exit codes that mean success (3010/1641: success, restart needed).
fn is_success(code: i32) -> bool {
    matches!(code, 0 | 3010 | 1641)
}

async fn run_installer(program: &Path, args: &[String], elevate: bool) -> anyhow::Result<()> {
    if !elevate {
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args).kill_on_drop(true);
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
    run_elevated(program, args).await
}

/// Starts a program through UAC and waits for it.
async fn run_elevated(program: &Path, args: &[String]) -> anyhow::Result<()> {
    let arg_list =
        args.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" ");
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
