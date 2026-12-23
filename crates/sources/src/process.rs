//! Running external programs without flashing console windows.

use anyhow::Context;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// The last non-empty lines of the output, for error messages.
    pub fn tail(&self, lines: usize) -> String {
        let text = if self.stderr.trim().is_empty() { &self.stdout } else { &self.stderr };
        let all: Vec<&str> =
            text.split(['\n', '\r']).map(str::trim).filter(|l| !l.is_empty() && !is_spinner(l)).collect();
        all[all.len().saturating_sub(lines)..].join(" · ")
    }
}

/// WinGet draws spinners and progress bars on the same line.
fn is_spinner(line: &str) -> bool {
    line.chars().all(|c| matches!(c, '-' | '\\' | '|' | '/' | ' ' | '█' | '▒'))
}

/// A command that does not open a console window on Windows.
pub fn command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.kill_on_drop(true).stdin(std::process::Stdio::null());
    cmd
}

/// Runs a program to completion and captures its output.
pub async fn run(program: &str, args: &[&str], timeout: Duration) -> anyhow::Result<CmdOutput> {
    let mut cmd = command(program);
    cmd.args(args).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let child = cmd.spawn().with_context(|| format!("could not start {program}"))?;
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .with_context(|| format!("{program} did not finish within {} s", timeout.as_secs()))??;
    Ok(CmdOutput {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// Runs a program and calls `on_line` for every line or carriage-return
/// separated progress update on stdout.
pub async fn run_streaming(
    program: &str,
    args: &[&str],
    timeout: Duration,
    on_line: impl FnMut(&str) + Send,
) -> anyhow::Result<CmdOutput> {
    stream(program, args, timeout, false, on_line).await
}

/// Like [`run_streaming`], but stderr lines are reported too (cargo, pip and
/// npm print their progress there).
pub async fn run_streaming_all(
    program: &str,
    args: &[&str],
    timeout: Duration,
    on_line: impl FnMut(&str) + Send,
) -> anyhow::Result<CmdOutput> {
    stream(program, args, timeout, true, on_line).await
}

/// Splits output into lines at `\n` and `\r`, keeping the unfinished rest.
#[derive(Default)]
struct Lines {
    all: Vec<u8>,
    line: Vec<u8>,
}

impl Lines {
    fn push(&mut self, bytes: &[u8], mut on_line: impl FnMut(&str)) {
        self.all.extend_from_slice(bytes);
        for &b in bytes {
            if b == b'\n' || b == b'\r' {
                if !self.line.is_empty() {
                    on_line(String::from_utf8_lossy(&self.line).trim());
                    self.line.clear();
                }
            } else {
                self.line.push(b);
            }
        }
    }

    fn finish(&mut self, mut on_line: impl FnMut(&str)) -> String {
        if !self.line.is_empty() {
            on_line(String::from_utf8_lossy(&self.line).trim());
            self.line.clear();
        }
        String::from_utf8_lossy(&self.all).into_owned()
    }
}

async fn stream(
    program: &str,
    args: &[&str],
    timeout: Duration,
    report_stderr: bool,
    mut on_line: impl FnMut(&str) + Send,
) -> anyhow::Result<CmdOutput> {
    let mut cmd = command(program);
    cmd.args(args).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().with_context(|| format!("could not start {program}"))?;
    let stdout = child.stdout.take().context("no stdout")?;
    let stderr = child.stderr.take().context("no stderr")?;

    let work = async {
        // Both pipes are read at the same time, so neither can fill up and
        // block the program; chunks arrive here tagged with their pipe.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(bool, Vec<u8>)>();
        fn reader(
            mut pipe: impl AsyncReadExt + Unpin + Send + 'static,
            is_err: bool,
            tx: tokio::sync::mpsc::UnboundedSender<(bool, Vec<u8>)>,
        ) {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut buf).await {
                    if n == 0 || tx.send((is_err, buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            });
        }
        reader(stdout, false, tx.clone());
        reader(stderr, true, tx);
        let (mut out, mut err) = (Lines::default(), Lines::default());
        let mut ignore = |_: &str| {};
        while let Some((is_err, bytes)) = rx.recv().await {
            match (is_err, report_stderr) {
                (false, _) => out.push(&bytes, &mut on_line),
                (true, true) => err.push(&bytes, &mut on_line),
                (true, false) => err.push(&bytes, &mut ignore),
            }
        }
        let status = child.wait().await?;
        let stdout = out.finish(&mut on_line);
        let stderr = if report_stderr { err.finish(&mut on_line) } else { err.finish(&mut ignore) };
        anyhow::Ok(CmdOutput { code: status.code(), stdout, stderr })
    };
    tokio::time::timeout(timeout, work)
        .await
        .with_context(|| format!("{program} did not finish within {} s", timeout.as_secs()))?
}

/// Quotes a string for a PowerShell single-quoted literal.
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Whether App Manager runs with administrator rights.
pub fn is_elevated() -> bool {
    static ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ELEVATED.get_or_init(|| {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // The High Mandatory Level SID is in the token of elevated processes.
            std::process::Command::new("whoami.exe")
                .arg("/groups")
                .creation_flags(0x0800_0000)
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains("S-1-16-12288"))
                .unwrap_or(false)
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
}

/// Runs a program with administrator rights and captures its output.
///
/// Already elevated: runs it directly. Otherwise Windows shows one UAC
/// prompt. An elevated process cannot write to our pipes, so a hidden
/// PowerShell runs it with its output going to `log`, which is read while it
/// runs. `on_line` gets each new output line.
pub async fn run_elevated(
    program: &str,
    args: &[String],
    log: &std::path::Path,
    timeout: Duration,
    on_line: impl FnMut(&str) + Send,
) -> anyhow::Result<CmdOutput> {
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if is_elevated() || !cfg!(windows) {
        return run_streaming(program, &arg_refs, timeout, on_line).await;
    }
    run_elevated_script(&call(program, args), log, timeout, on_line).await
}

/// Runs a PowerShell script with administrator rights: one UAC prompt for
/// everything it does. Its output goes to `log` and to `on_line`, as with
/// [`run_elevated`]; the exit code is the script's `$LASTEXITCODE`.
pub async fn run_elevated_script(
    script: &str,
    log: &std::path::Path,
    timeout: Duration,
    mut on_line: impl FnMut(&str) + Send,
) -> anyhow::Result<CmdOutput> {
    if is_elevated() {
        let encoded = encode_command(script);
        let args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded];
        return run_streaming("powershell.exe", &args, timeout, on_line).await;
    }
    anyhow::ensure!(cfg!(windows), "administrator rights are only requested on Windows");
    let _ = std::fs::remove_file(log);
    let inner = logged_script(script, log);
    let outer = format!(
        "$ErrorActionPreference='Stop'; $p = Start-Process -FilePath powershell.exe -Verb RunAs -WindowStyle Hidden \
         -Wait -PassThru -ArgumentList '-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-EncodedCommand','{}'; \
         exit $p.ExitCode",
        encode_command(&inner)
    );
    let ps_args = ["-NoProfile", "-NonInteractive", "-Command", &outer];
    let prompt = run("powershell.exe", &ps_args, timeout);
    tokio::pin!(prompt);
    let mut tick = tokio::time::interval(Duration::from_millis(700));
    let mut seen = 0;
    let mut emit_new = |seen: &mut usize| {
        let text = read_log(log);
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        for line in lines.iter().skip(*seen) {
            on_line(line);
        }
        *seen = (*seen).max(lines.len());
    };
    let out = loop {
        tokio::select! {
            out = &mut prompt => break out?,
            _ = tick.tick() => emit_new(&mut seen),
        }
    };
    emit_new(&mut seen);
    if out.code == Some(1) && (out.stderr.contains("canceled") || out.stderr.contains("cancelled")) {
        anyhow::bail!("the administrator prompt was cancelled");
    }
    let stdout = read_log(log);
    let _ = std::fs::remove_file(log);
    Ok(CmdOutput { code: out.code, stdout, stderr: String::new() })
}

/// A PowerShell call of `program` with `args`.
fn call(program: &str, args: &[String]) -> String {
    let words = std::iter::once(ps_quote(program)).chain(args.iter().map(|a| ps_quote(a))).collect::<Vec<_>>();
    format!("& {}", words.join(" "))
}

/// The PowerShell script the elevated process runs: `script` with its
/// output written to `log`, exiting with its last exit code.
fn logged_script(script: &str, log: &std::path::Path) -> String {
    format!(
        "& {{ {script} }} 2>&1 | Out-File -LiteralPath {} -Encoding utf8 -Width 400; exit $LASTEXITCODE",
        ps_quote(&log.display().to_string())
    )
}

fn read_log(path: &std::path::Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// Base64 of the UTF-16LE script, as `powershell -EncodedCommand` expects.
pub(crate) fn encode_command(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n =
            (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Splits an argument string like a shell would (double quotes group words).
pub fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut has = false;
    for c in s.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                has = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split() {
        assert_eq!(split_args(r#"/S /D="C:\Program Files\X""#), vec!["/S", r"/D=C:\Program Files\X"]);
        assert_eq!(split_args("  /VERYSILENT   /NORESTART "), vec!["/VERYSILENT", "/NORESTART"]);
        assert!(split_args("").is_empty());
    }

    #[test]
    fn quote() {
        assert_eq!(ps_quote("C:\\it's"), "'C:\\it''s'");
    }

    #[test]
    fn encoded_command() {
        // [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('exit 3'))
        assert_eq!(encode_command("exit 3"), "ZQB4AGkAdAAgADMA");
        assert_eq!(encode_command("a"), "YQA=");
        assert_eq!(encode_command(""), "");
    }

    /// What the elevated PowerShell runs, run here without elevation.
    #[cfg(windows)]
    #[tokio::test]
    async fn logged_script_keeps_output_and_exit_code() {
        let log = std::env::temp_dir().join(format!("am-logged-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&log);
        let args = ["/c", "echo it's here& echo second line& exit 3"].map(String::from);
        let script = encode_command(&logged_script(&call("cmd.exe", &args), &log));
        let ps = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &script];
        let out = run("powershell.exe", &ps, Duration::from_secs(60)).await.unwrap();
        assert_eq!(out.code, Some(3), "exit code is passed through: {out:?}");
        let text = read_log(&log);
        assert!(text.contains("it's here") && text.contains("second line"), "log: {text:?}");
        std::fs::remove_file(&log).unwrap();
    }

    #[tokio::test]
    async fn streams_stdout_and_optionally_stderr() {
        let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
            ("cmd.exe", vec!["/C", "echo out1& echo err1 1>&2& echo out2"])
        } else {
            ("sh", vec!["-c", "echo out1; echo err1 1>&2; echo out2"])
        };
        let mut seen = Vec::new();
        let out = run_streaming(program, &args, Duration::from_secs(30), |l| seen.push(l.to_string())).await.unwrap();
        assert_eq!(seen, ["out1", "out2"]);
        assert_eq!(out.stderr.trim(), "err1");
        let mut seen = Vec::new();
        run_streaming_all(program, &args, Duration::from_secs(30), |l| seen.push(l.to_string())).await.unwrap();
        seen.sort();
        assert_eq!(seen, ["err1", "out1", "out2"]);
    }

    #[test]
    fn tail_skips_spinners() {
        let out =
            CmdOutput { code: Some(1), stdout: "a\r\n-\r\\\r\nInstaller failed\r\n".into(), stderr: String::new() };
        assert_eq!(out.tail(2), "a · Installer failed");
    }
}
