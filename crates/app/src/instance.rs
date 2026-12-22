//! One App Manager per user. The first instance listens on a loopback port
//! and writes `<pid> <port>` to a file in the data folder; a second start
//! asks it to show its window and exits. A stale file, or a port that now
//! belongs to another program, fails the handshake and the start goes on.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HELLO: &str = "app-manager";
const TIMEOUT: Duration = Duration::from_millis(1500);

/// What a second start asks the running instance to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Show the window (a normal start).
    Show,
    /// Nothing (a start in the background, e.g. at sign-in).
    Ping,
    /// Exit (the installer, before it replaces the files).
    Quit,
    /// Uninstall an app App Manager installed (from Windows "Installed apps").
    Uninstall(String),
}

impl Request {
    fn line(&self) -> String {
        match self {
            Request::Show => "show".into(),
            Request::Ping => "ping".into(),
            Request::Quit => "quit".into(),
            Request::Uninstall(fingerprint) => format!("uninstall {fingerprint}"),
        }
    }

    fn parse(line: &str) -> Option<Request> {
        Some(match line {
            "show" => Request::Show,
            "ping" => Request::Ping,
            "quit" => Request::Quit,
            _ => {
                let fingerprint = line.strip_prefix("uninstall ")?.trim();
                if fingerprint.is_empty() || fingerprint.contains(char::is_whitespace) {
                    return None;
                }
                Request::Uninstall(fingerprint.to_string())
            }
        })
    }
}

/// The running instance's lock: removes the file when dropped.
pub struct Instance {
    file: PathBuf,
    listener: Option<TcpListener>,
}

pub enum Claim {
    First(Instance),
    /// Another instance is running and got the request; `pid` is its process.
    Running {
        pid: u32,
    },
}

fn parse(text: &str) -> Option<(u32, u16)> {
    let mut parts = text.split_whitespace();
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Sends `request` to the instance named in `file`; its pid when it answered.
fn hand_over(file: &Path, request: Request, before_send: impl FnOnce(u32)) -> Option<u32> {
    let (pid, port) = parse(&std::fs::read_to_string(file).ok()?)?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT).ok()?;
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    before_send(pid);
    writeln!(stream, "{HELLO} {}", request.line()).ok()?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).ok()?;
    (answer.trim() == format!("{HELLO} ok")).then_some(pid)
}

/// Becomes the running instance, or hands `request` to the one that is.
/// `before_send` gets the running instance's pid first (to let it take the
/// foreground).
pub fn claim(file: &Path, request: Request, before_send: impl FnOnce(u32)) -> std::io::Result<Claim> {
    if let Some(pid) = hand_over(file, request, before_send) {
        return Ok(Claim::Running { pid });
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, format!("{} {port}", std::process::id()))?;
    Ok(Claim::First(Instance { file: file.to_path_buf(), listener: Some(listener) }))
}

impl Instance {
    /// Answers later starts on a thread; `on_request` runs for each one.
    pub fn listen(&mut self, on_request: impl Fn(Request) + Send + 'static) {
        let Some(listener) = self.listener.take() else { return };
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Some(request) = answer(stream) {
                    on_request(request);
                }
            }
        });
    }
}

fn answer(mut stream: TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    let mut line = String::new();
    BufReader::new(stream.try_clone().ok()?).read_line(&mut line).ok()?;
    let request = Request::parse(line.trim().strip_prefix(HELLO)?.trim())?;
    writeln!(stream, "{HELLO} ok").ok()?;
    Some(request)
}

/// Waits until the instance that owns `file` has exited (its file is gone).
pub fn wait_for_exit(file: &Path, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while file.exists() {
        if start.elapsed() > timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

impl Drop for Instance {
    fn drop(&mut self) {
        // Only our own file: a later instance may have replaced it.
        let ours = std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|t| parse(&t))
            .is_some_and(|(pid, _)| pid == std::process::id());
        if ours {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_lines() {
        for r in [Request::Show, Request::Ping, Request::Quit, Request::Uninstall("github:a/b".into())] {
            assert_eq!(Request::parse(&r.line()), Some(r));
        }
        assert_eq!(Request::parse("uninstall "), None);
        assert_eq!(Request::parse("uninstall a b"), None);
        assert_eq!(Request::parse("other"), None);
    }
    use std::sync::mpsc;

    fn temp_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("am-instance-{name}-{}", std::process::id()))
    }

    #[test]
    fn second_start_hands_over() {
        let file = temp_file("handover");
        let _ = std::fs::remove_file(&file);
        let Claim::First(mut first) = claim(&file, Request::Show, |_| {}).unwrap() else {
            panic!("no instance was running")
        };
        let (tx, rx) = mpsc::channel();
        first.listen(move |r| tx.send(r).unwrap());

        let mut seen_pid = None;
        match claim(&file, Request::Show, |pid| seen_pid = Some(pid)).unwrap() {
            Claim::Running { pid } => assert_eq!(pid, std::process::id()),
            Claim::First(_) => panic!("the running instance was not found"),
        }
        assert_eq!(seen_pid, Some(std::process::id()));
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), Request::Show);
        assert!(matches!(claim(&file, Request::Ping, |_| {}).unwrap(), Claim::Running { .. }));
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), Request::Ping);
        assert!(matches!(claim(&file, Request::Quit, |_| {}).unwrap(), Claim::Running { .. }));
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), Request::Quit);
        let uninstall = Request::Uninstall("arp:user:AppManager.GitHub.a.b".into());
        assert!(matches!(claim(&file, uninstall.clone(), |_| {}).unwrap(), Claim::Running { .. }));
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), uninstall);

        assert!(!wait_for_exit(&file, Duration::from_millis(200)), "still running");
        drop(first);
        assert!(!file.exists(), "the lock file goes with the instance");
        assert!(wait_for_exit(&file, Duration::from_millis(200)));
    }

    #[test]
    fn stale_file_or_other_program() {
        let file = temp_file("stale");
        // A port nobody listens on.
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        std::fs::write(&file, format!("1 {free}")).unwrap();
        let Claim::First(instance) = claim(&file, Request::Show, |_| {}).unwrap() else { panic!("stale file") };
        drop(instance);

        // A program that accepts but does not answer the handshake.
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        std::fs::write(&file, format!("1 {}", other.local_addr().unwrap().port())).unwrap();
        let Claim::First(instance) = claim(&file, Request::Show, |_| {}).unwrap() else { panic!("other program") };
        drop(instance);
        assert_eq!(parse("12 345"), Some((12, 345)));
        assert_eq!(parse("garbage"), None);
    }
}
