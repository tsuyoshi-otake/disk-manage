//! Bounded waits (#60): a stuck step or child process becomes an error that names where it
//! stopped; a step that finishes in time passes its result through untouched.

use partmove::deadline;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn within_passes_results_through() {
    assert_eq!(deadline::within("t", Duration::from_secs(10), || Ok(7)), Ok(7));
    assert_eq!(deadline::within::<()>("t", Duration::from_secs(10), || Err("no".into())), Err("no".into()));
}

#[test]
fn within_names_the_stuck_stage() {
    let t = Instant::now();
    let r = deadline::within::<()>("preos --status", Duration::from_millis(300), || {
        deadline::stage("mounting the queue partition");
        std::thread::sleep(Duration::from_secs(30));
        Ok(())
    });
    assert!(t.elapsed() < Duration::from_secs(5), "waited {:?}", t.elapsed());
    let e = r.unwrap_err();
    assert!(e.starts_with("preos --status did not finish within 0 s"), "{e}");
    assert!(e.contains("(stuck at: mounting the queue partition)"), "{e}");
}

#[test]
fn within_reports_a_panic() {
    let r = deadline::within::<()>("t", Duration::from_secs(10), || panic!("boom"));
    assert_eq!(r, Err("t stopped unexpectedly".into()));
}

#[test]
fn output_kills_a_child_that_runs_too_long() {
    let t = Instant::now();
    // ping waits ~1 s between echoes: 30 of them would take ~30 s
    let e = deadline::output(Command::new("ping").args(["-n", "30", "127.0.0.1"]), Some(Duration::from_millis(500))).unwrap_err();
    assert!(t.elapsed() < Duration::from_secs(10), "waited {:?}", t.elapsed());
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
    assert!(e.to_string().contains("ping did not finish within"), "{e}");
}

#[test]
fn output_returns_stdout_stderr_and_status() {
    let o = deadline::output(Command::new("cmd").args(["/c", "echo out& echo err 1>&2& exit 3"]), Some(Duration::from_secs(30))).unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "out");
    assert_eq!(String::from_utf8_lossy(&o.stderr).trim(), "err");
    // no limit: waits for the end
    let o = deadline::output(Command::new("cmd").args(["/c", "echo done"]), None).unwrap();
    assert!(o.status.success());
}

#[test]
fn output_closes_stdin() {
    // `set /p` reads a line from stdin: with stdin closed it returns at once instead of waiting
    let o = deadline::output(Command::new("cmd").args(["/c", "set /p x=prompt"]), Some(Duration::from_secs(20))).unwrap();
    assert!(String::from_utf8_lossy(&o.stdout).contains("prompt"));
}

#[test]
fn output_spawn_errors_are_not_timeouts() {
    let e = deadline::output(&mut Command::new("partmove-no-such-tool-xyz"), Some(Duration::from_secs(5))).unwrap_err();
    assert_ne!(e.kind(), std::io::ErrorKind::TimedOut);
}
