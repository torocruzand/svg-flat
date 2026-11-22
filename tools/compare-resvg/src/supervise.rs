//! The parent side: runs a worker process per renderer and file, enforcing
//! the time limit and (where it can be measured) the memory limit.

use crate::cli::{MAX_DIM, PIXEL_BUDGET};
use crate::worker::Renderer;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How often a running worker's memory is sampled.
const POLL: Duration = Duration::from_millis(100);
/// Longest accepted header line.
const MAX_HEADER: u64 = 1024;

/// Premultiplied RGBA pixels.
#[derive(Debug)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// What a renderer produced for one file.
#[derive(Debug)]
pub enum Outcome {
    Rendered {
        image: Image,
        parse: Duration,
        render: Duration,
        clamped: bool,
    },
    Error {
        stage: String,
        message: String,
    },
    Panic(String),
    Timeout,
    OutOfMemory,
    /// The worker died without a result (abort, stack overflow, signal).
    Crash(String),
}

impl Outcome {
    pub fn is_rendered(&self) -> bool {
        matches!(self, Outcome::Rendered { .. })
    }

    /// A panic, crash, hang or memory blow-up: a bug, not a rejected document.
    pub fn is_fault(&self) -> bool {
        matches!(
            self,
            Outcome::Panic(_) | Outcome::Timeout | Outcome::OutOfMemory | Outcome::Crash(_)
        )
    }

    pub fn label(&self) -> String {
        match self {
            Outcome::Rendered { .. } => "ok".into(),
            Outcome::Error { stage, message, .. } => format!("{stage} error: {message}"),
            Outcome::Panic(m) => format!("PANIC: {m}"),
            Outcome::Timeout => "TIMEOUT".into(),
            Outcome::OutOfMemory => "OUT OF MEMORY".into(),
            Outcome::Crash(m) => format!("CRASH: {m}"),
        }
    }

    /// Parse and render time, when the renderer finished.
    pub fn times(&self) -> Option<(Duration, Duration)> {
        match self {
            Outcome::Rendered { parse, render, .. } => Some((*parse, *render)),
            _ => None,
        }
    }
}

/// Limits applied to each worker.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub timeout: Duration,
    pub max_rss_kib: u64,
}

/// Renders `file` with `renderer` in a child process of `exe`.
pub fn run(exe: &Path, renderer: Renderer, file: &Path, size_arg: &str, limits: Limits) -> Outcome {
    let child = Command::new(exe)
        .arg("--worker")
        .arg(renderer.arg())
        .arg(file)
        .arg(size_arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return Outcome::Crash(format!("spawn failed: {e}")),
    };
    let Some(stdout) = child.stdout.take() else {
        kill(&mut child);
        return Outcome::Crash("no stdout pipe".into());
    };
    // The pipe is read on its own thread so a large image never blocks the
    // child while this thread watches the clock.
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        // A send error only means the parent gave up on this worker.
        let _ = tx.send(read_result(stdout));
    });
    let start = Instant::now();
    let outcome = loop {
        match rx.recv_timeout(POLL) {
            Ok(Ok(outcome)) => {
                kill(&mut child);
                break outcome;
            }
            Ok(Err(why)) => break exit_reason(&mut child, why, start, limits.timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break exit_reason(&mut child, "reader thread failed".into(), start, limits.timeout);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if start.elapsed() > limits.timeout {
                    kill(&mut child);
                    break Outcome::Timeout;
                }
                if rss_kib(child.id()).is_some_and(|kib| kib > limits.max_rss_kib) {
                    kill(&mut child);
                    break Outcome::OutOfMemory;
                }
            }
        }
    };
    // The child is dead, so its pipe is closed and the reader returns.
    let _ = reader.join();
    outcome
}

fn kill(child: &mut Child) {
    // Fails only if the process already exited, which is the goal.
    let _ = child.kill();
    let _ = child.wait();
}

/// The worker closed its output without a valid result: report how it ended.
fn exit_reason(child: &mut Child, why: String, start: Instant, timeout: Duration) -> Outcome {
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Outcome::Crash(why),
            Ok(Some(status)) => return Outcome::Crash(format!("{status}")),
            Ok(None) if start.elapsed() > timeout => {
                kill(child);
                return Outcome::Timeout;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => {
                kill(child);
                return Outcome::Crash(format!("wait failed: {e}"));
            }
        }
    }
}

fn read_result(stdout: impl std::io::Read) -> Result<Outcome, String> {
    let mut reader = BufReader::new(stdout);
    let mut header = String::new();
    (&mut reader)
        .take(MAX_HEADER)
        .read_line(&mut header)
        .map_err(|e| format!("read failed: {e}"))?;
    let header = header.strip_suffix('\n').ok_or("no result")?;
    let (tag, rest) = header.split_once(' ').unwrap_or((header, ""));
    match tag {
        "OK" => {
            let f: Vec<u64> = rest.split(' ').filter_map(|v| v.parse().ok()).collect();
            let [w, h, parse_us, render_us, clamped] = f[..] else {
                return Err("malformed OK header".into());
            };
            let (Ok(width), Ok(height)) = (u32::try_from(w), u32::try_from(h)) else {
                return Err("bad image size".into());
            };
            // Checked before allocating: a broken worker cannot make the
            // parent allocate more than one canvas.
            if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM || w * h > PIXEL_BUDGET {
                return Err(format!("image size {w}x{h} out of range"));
            }
            let mut data = vec![0; (w * h * 4) as usize];
            reader
                .read_exact(&mut data)
                .map_err(|e| format!("truncated image: {e}"))?;
            Ok(Outcome::Rendered {
                image: Image { width, height, data },
                parse: Duration::from_micros(parse_us),
                render: Duration::from_micros(render_us),
                clamped: clamped != 0,
            })
        }
        "ERR" => {
            let mut parts = rest.splitn(3, ' ');
            let stage = parts.next().unwrap_or("?").to_owned();
            let _parse_us = parts.next();
            Ok(Outcome::Error {
                stage,
                message: parts.next().unwrap_or("").to_owned(),
            })
        }
        "PANIC" => Ok(Outcome::Panic(rest.to_owned())),
        _ => Err("malformed result".into()),
    }
}

/// Resident set size of a process in KiB, where it can be measured.
#[cfg(target_os = "linux")]
fn rss_kib(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Resident set size of a process in KiB, where it can be measured.
#[cfg(all(unix, not(target_os = "linux")))]
fn rss_kib(pid: u32) -> Option<u64> {
    // macOS has no procfs and ignores RLIMIT_AS; `ps` is always present.
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Resident set size of a process in KiB, where it can be measured.
#[cfg(not(unix))]
fn rss_kib(_pid: u32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_results() {
        let mut ok = b"OK 2 1 5 7 0\n".to_vec();
        ok.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let Ok(Outcome::Rendered {
            image,
            parse,
            render,
            clamped,
        }) = read_result(&ok[..])
        else {
            panic!("expected an image");
        };
        assert_eq!((image.width, image.height, image.data.len()), (2, 1, 8));
        assert_eq!((parse.as_micros(), render.as_micros(), clamped), (5, 7, false));

        let Ok(Outcome::Error { stage, message, .. }) = read_result(&b"ERR parse 3 bad thing\n"[..]) else {
            panic!("expected an error");
        };
        assert_eq!((stage.as_str(), message.as_str()), ("parse", "bad thing"));
        assert!(matches!(read_result(&b"PANIC boom\n"[..]), Ok(Outcome::Panic(m)) if m == "boom"));
    }

    #[test]
    fn rejects_hostile_results() {
        assert!(read_result(&b""[..]).is_err());
        assert!(read_result(&b"OK 2 1 5 7 0\n\x01"[..]).is_err());
        assert!(read_result(&b"OK 100000 100000 0 0 0\n"[..]).is_err());
        assert!(read_result(&b"OK 4096 4096 0 0 0\n"[..]).is_err());
        assert!(read_result(&b"OK 1 1\n"[..]).is_err());
        assert!(read_result(&b"WAT\n"[..]).is_err());
        assert!(read_result(&[b'x'; 4096][..]).is_err());
    }
}
