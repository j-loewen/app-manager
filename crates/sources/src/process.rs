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
        let all: Vec<&str> = text
            .split(['\n', '\r'])
            .map(str::trim)
            .filter(|l| !l.is_empty() && !is_spinner(l))
            .collect();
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
    mut on_line: impl FnMut(&str) + Send,
) -> anyhow::Result<CmdOutput> {
    let mut cmd = command(program);
    cmd.args(args).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().with_context(|| format!("could not start {program}"))?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    let mut stderr = child.stderr.take().context("no stderr")?;

    let work = async {
        let err_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            buf
        });
        let mut all = Vec::new();
        let mut line = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stdout.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
            for &b in &buf[..n] {
                if b == b'\n' || b == b'\r' {
                    if !line.is_empty() {
                        on_line(String::from_utf8_lossy(&line).trim());
                        line.clear();
                    }
                } else {
                    line.push(b);
                }
            }
        }
        if !line.is_empty() {
            on_line(String::from_utf8_lossy(&line).trim());
        }
        let status = child.wait().await?;
        let err = err_task.await.unwrap_or_default();
        anyhow::Ok(CmdOutput {
            code: status.code(),
            stdout: String::from_utf8_lossy(&all).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        })
    };
    tokio::time::timeout(timeout, work)
        .await
        .with_context(|| format!("{program} did not finish within {} s", timeout.as_secs()))?
}

/// Quotes a string for a PowerShell single-quoted literal.
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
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
    fn tail_skips_spinners() {
        let out = CmdOutput { code: Some(1), stdout: "a\r\n-\r\\\r\nInstaller failed\r\n".into(), stderr: String::new() };
        assert_eq!(out.tail(2), "a · Installer failed");
    }
}
