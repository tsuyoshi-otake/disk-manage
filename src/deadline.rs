//! Bounded waits (#60). After a power loss Windows may still be repairing the ESP's FAT or
//! loading the BCD hive when partmove asks for them, and a query that blocks there blocks the
//! caller (and the GUI) with it. A step run through here gives up with an error that says
//! where it stopped, instead of waiting forever.
//!
//! `PARTMOVE_TRACE=1` prints every stage to stderr with a timestamp as it starts.

use std::io::{Read, Write};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

thread_local! {
    /// The stage of the bounded work running on this thread, read by `within` on timeout.
    static STAGE: RefCell<Option<Arc<Mutex<String>>>> = const { RefCell::new(None) };
}

fn trace() -> bool {
    std::env::var_os("PARTMOVE_TRACE").is_some_and(|v| v == "1")
}

/// Note the stage the current work is entering (a no-op outside `within`, but traced).
pub fn stage(s: &str) {
    if trace() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        eprintln!("[{}.{:03}] {s}", t.as_secs(), t.subsec_millis());
    }
    STAGE.with(|c| {
        if let Some(m) = c.borrow().as_ref() {
            *m.lock().unwrap_or_else(|e| e.into_inner()) = s.to_string();
        }
    });
}

/// Run `f` on a worker thread and wait at most `limit` for it. On timeout the worker is left
/// behind (the caller is expected to report the error and exit), and the error names the last
/// `stage` it entered.
pub fn within<T: Send + 'static>(
    what: &str,
    limit: Duration,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let at = Arc::new(Mutex::new(String::new()));
    let mine = at.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        STAGE.with(|c| *c.borrow_mut() = Some(mine));
        let _ = tx.send(f());
    });
    match rx.recv_timeout(limit) {
        Ok(r) => r,
        Err(RecvTimeoutError::Timeout) => {
            let at = at.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let at = if at.is_empty() { String::new() } else { format!(" (stuck at: {at})") };
            Err(format!(
                "{what} did not finish within {} s{at}; Windows may still be busy after an unexpected shutdown — try again in a few minutes",
                limit.as_secs()
            ))
        }
        Err(RecvTimeoutError::Disconnected) => Err(format!("{what} stopped unexpectedly")),
    }
}

/// `cmd.output()`, but a child that runs longer than `limit` is killed and the result is an
/// `ErrorKind::TimedOut` error. `None` waits as long as it takes. stdin is closed so a child
/// that prompts fails instead of waiting for an answer.
pub fn output(cmd: &mut Command, limit: Option<Duration>) -> std::io::Result<Output> {
    run(cmd, None, limit)
}

/// `output` with `input` piped to the child's stdin and then closed — for a
/// child that legitimately asks on stdin, like convert's volume-label prompt.
/// The write happens on its own thread so a child that never reads cannot
/// deadlock the caller.
pub fn output_in(cmd: &mut Command, input: &[u8], limit: Option<Duration>) -> std::io::Result<Output> {
    run(cmd, Some(input.to_vec()), limit)
}

fn run(cmd: &mut Command, input: Option<Vec<u8>>, limit: Option<Duration>) -> std::io::Result<Output> {
    let mut child = cmd
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let (Some(mut s), Some(input)) = (child.stdin.take(), input) {
        std::thread::spawn(move || {
            let _ = s.write_all(&input);
        });
    }
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(child.stdout.take().map(|r| Box::new(r) as Box<dyn Read + Send>));
    let err = drain(child.stderr.take().map(|r| Box::new(r) as Box<dyn Read + Send>));
    let t = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if limit.is_some_and(|l| t.elapsed() >= l) {
            let _ = child.kill();
            let _ = child.wait();
            let name = cmd.get_program().to_string_lossy().into_owned();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("{name} did not finish within {} s and was stopped", limit.unwrap_or_default().as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok(Output { status, stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}
