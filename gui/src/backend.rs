//! Tauri commands: locate the CLIs, run one-shot queries, and stream the JSON
//! events of long runs (`--apply --yes`) to the frontend as `run-event` /
//! `run-exit`. The GUI never touches a disk itself.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::cli::{self, CloneOpts, Line};

// console-subsystem children must not pop a console window over the GUI
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000; // CREATE_NO_WINDOW

#[derive(Default)]
pub struct AppState {
    /// the child process of the run in flight, if any (one at a time)
    child: Mutex<Option<Arc<Mutex<Child>>>>,
}

fn running(state: &State<'_, AppState>) -> bool {
    state.child.lock().unwrap().is_some()
}

/// Where the GUI keeps its journal and where the CLIs write run logs.
fn program_data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("disk-manage")
}

fn journal_path() -> PathBuf {
    program_data_dir().join("partmove.journal")
}

fn logs_dir() -> PathBuf {
    program_data_dir().join("logs")
}

/// Collapse `.` / `..` components without hitting the filesystem.
fn normalize(p: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The CLIs ship next to the GUI exe in the release zip and the installer; in
/// development they are in the root crate's `target/release`. Release builds
/// never look there: the GUI runs elevated, and the build machine's path
/// (e.g. `D:\a\...` on CI) may be writable by a standard user on the target.
fn find_cli(name: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
        }
    }
    if cfg!(debug_assertions) {
        candidates.push(normalize(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("target")
                .join("release")
                .join(name),
        ));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn spawn(exe: &str, args: &[String]) -> Result<Child, String> {
    let path = find_cli(exe).ok_or_else(|| {
        crate::tr!("{exe} が見つかりません (disk-manage-gui.exe と同じフォルダに置いてください)", "{exe} not found (put it in the same folder as disk-manage-gui.exe)")
    })?;
    let mut cmd = Command::new(path);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(NO_WINDOW);
    }
    cmd.spawn().map_err(|e| crate::tr!("{exe} の起動に失敗しました: {e}", "could not start {exe}: {e}"))
}

/// Run a command to completion and reduce its stdout lines into one answer:
/// a plan event, a document, or (preos actions) a single `cancelled`/`armed`
/// event, depending on `reduce`.
fn run_oneshot_with<F>(exe: &str, args: Vec<String>, reduce: F) -> Result<Value, String>
where
    F: FnOnce(Vec<Line>) -> Result<Value, String>,
{
    let out = spawn(exe, &args)?
        .wait_with_output()
        .map_err(|e| crate::tr!("{exe} の出力の読み取りに失敗しました: {e}", "could not read the output of {exe}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Line> = text.lines().map(cli::parse_line).collect();
    match reduce(lines) {
        Ok(v) => Ok(v),
        Err(e) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stderr = stderr.trim();
            if e == "the CLI produced no JSON output" && !stderr.is_empty() {
                Err(format!("{stderr} (exit {:?})", out.status.code()))
            } else {
                Err(e)
            }
        }
    }
}

/// Run a command to completion and return its plan event or document.
fn run_oneshot(exe: &str, args: Vec<String>) -> Result<Value, String> {
    run_oneshot_with(exe, args, cli::plan_or_doc)
}

/// Spawn a long run and forward every stdout JSON line as `run-event`.
/// Ends with `run-exit` carrying the exit code and collected stderr.
fn start_run(app: &AppHandle, exe: &str, args: Vec<String>, run_id: u64) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut guard = state.child.lock().unwrap();
    if guard.is_some() {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    // the journal's parent dir: a mid-run journal write must not fail because
    // %ProgramData%\disk-manage does not exist yet
    let _ = std::fs::create_dir_all(program_data_dir());
    let mut child = spawn(exe, &args)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let shared = Arc::new(Mutex::new(child));
    *guard = Some(shared.clone());
    drop(guard);

    let app = app.clone();
    std::thread::spawn(move || {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(e) = stderr {
                let _ = BufReader::new(e).read_to_string(&mut s);
            }
            let _ = tx.send(s);
        });
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                let payload = match cli::parse_line(&line) {
                    Line::Event(v) | Line::Doc(v) => v,
                    Line::Noise(s) if !s.is_empty() => {
                        json!({"event": "warning", "message": format!("non-json output: {s}")})
                    }
                    Line::Noise(_) => continue,
                };
                let payload = match payload {
                    Value::Object(mut fields) => {
                        fields.insert("run_id".into(), json!(run_id));
                        Value::Object(fields)
                    }
                    other => json!({ "run_id": run_id, "event": "warning", "message": format!("unexpected run payload: {other}") }),
                };
                let _ = app.emit("run-event", payload);
            }
        }
        let stderr_text = rx.recv().unwrap_or_default();
        let code = shared.lock().unwrap().wait().ok().and_then(|s| s.code());
        app.state::<AppState>().child.lock().unwrap().take();
        let _ = app.emit(
            "run-exit",
            json!({"run_id": run_id, "code": code, "stderr": stderr_text.trim()}),
        );
    });
    Ok(())
}


#[tauri::command]
pub async fn app_info() -> Result<Value, String> {
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        // the manifest requires administrator, so the app only runs elevated
        "elevated": true,
        "journal": journal_path().display().to_string(),
        "logs": logs_dir().display().to_string(),
        "cli": {
            "partmove": find_cli("partmove.exe").map(|p| p.display().to_string()),
            "ssdclone": find_cli("ssdclone.exe").map(|p| p.display().to_string()),
        }
    }))
}

#[tauri::command]
pub async fn list_disks() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(|| run_oneshot("partmove.exe", cli::disks_args()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn journal_status() -> Result<Value, String> {
    let journal = journal_path();
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", cli::journal_args(&journal)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plan_clone(source: u32, target: u32, opts: CloneOpts) -> Result<Value, String> {
    let args = cli::clone_args(source, target, &opts, false, None)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("ssdclone.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plan_move(disk: u32, partition: u32, to: u64, allow_system: Option<bool>, preos: Option<bool>) -> Result<Value, String> {
    let journal = journal_path();
    let allow_system = allow_system.unwrap_or(false);
    let preos = preos.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        run_oneshot("partmove.exe", cli::move_args(disk, partition, to, &journal, false, allow_system, preos))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `partmove preos --status`: the reservation document shown in the home banner.
#[tauri::command]
pub async fn preos_status() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(|| run_oneshot("partmove.exe", cli::preos_args("status")))
        .await
        .map_err(|e| e.to_string())?
}

/// `partmove preos --cancel`: drop the reservation (emits `cancelled`).
#[tauri::command]
pub async fn preos_cancel(state: State<'_, AppState>) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    tauri::async_runtime::spawn_blocking(|| run_oneshot_with("partmove.exe", cli::preos_args("cancel"), cli::event_or_doc))
        .await
        .map_err(|e| e.to_string())?
}

/// `partmove preos --rearm`: an interrupted run's boot hook was spent; arm the
/// same staged image once more so the next restart resumes it (emits `armed`).
#[tauri::command]
pub async fn preos_rearm(state: State<'_, AppState>) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    tauri::async_runtime::spawn_blocking(|| run_oneshot_with("partmove.exe", cli::preos_args("rearm"), cli::event_or_doc))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plan_alloc(disk: u32, from: u32, to: u32, size: u64, allow_system: Option<bool>) -> Result<Value, String> {
    let journal = journal_path();
    let allow_system = allow_system.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        run_oneshot("partmove.exe", cli::alloc_args(disk, from, to, size, &journal, false, allow_system))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_alloc(
    app: AppHandle,
    disk: u32,
    from: u32,
    to: u32,
    size: u64,
    allow_system: Option<bool>,
    run_id: u64,
) -> Result<(), String> {
    let args = cli::alloc_args(disk, from, to, size, &journal_path(), true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

// split / merge share the move journal: without --journal the CLI would write it to the
// GUI's working directory, where resume never looks.
#[tauri::command]
pub async fn plan_split(disk: u32, partition: u32, opts: cli::SplitOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::split_args(disk, partition, &opts, &journal_path(), false, allow_system.unwrap_or(false))?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_split(
    app: AppHandle,
    disk: u32,
    partition: u32,
    opts: cli::SplitOpts,
    allow_system: Option<bool>,
    run_id: u64,
) -> Result<(), String> {
    let args = cli::split_args(disk, partition, &opts, &journal_path(), true, allow_system.unwrap_or(false))?;
    start_run(&app, "partmove.exe", args, run_id)
}

#[tauri::command]
pub async fn plan_merge(disk: u32, a: u32, b: u32, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::merge_args(disk, a, b, &journal_path(), false, allow_system.unwrap_or(false));
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_merge(app: AppHandle, disk: u32, a: u32, b: u32, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::merge_args(disk, a, b, &journal_path(), true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

// ---------- backup / restore / image-info (#85) ----------

#[tauri::command]
pub async fn plan_backup(disk: u32, partition: u32, opts: cli::BackupOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::backup_args(disk, partition, &opts, false, allow_system.unwrap_or(false))?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_backup(app: AppHandle, disk: u32, partition: u32, opts: cli::BackupOpts, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::backup_args(disk, partition, &opts, true, allow_system.unwrap_or(false))?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// `image-info` is a read-only document, so it runs one-shot even with --verify.
#[tauri::command]
pub async fn image_info(state: State<'_, AppState>, image: String, verify: Option<bool>, base: Option<String>) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::tr!("別の操作が実行中です", "another operation is running"));
    }
    let args = cli::image_info_args(&image, verify.unwrap_or(false), base.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot_with("partmove.exe", args, cli::event_or_doc))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plan_restore(image: String, disk: u32, opts: cli::RestoreOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::restore_args(&image, disk, &opts, false, allow_system.unwrap_or(false), None)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_restore(app: AppHandle, image: String, disk: u32, opts: cli::RestoreOpts, allow_system: Option<bool>, expected: cli::ExpectedDisk, run_id: u64) -> Result<(), String> {
    let args = cli::restore_args(&image, disk, &opts, true, allow_system.unwrap_or(false), Some(&expected))?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// `partmove schedule list --json` — a read-only document like `image_info`;
/// refused while another operation is running.
#[tauri::command]
pub async fn schedule_list(state: State<'_, AppState>) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::tr!("別の操作が実行中です", "another operation is running"));
    }
    tauri::async_runtime::spawn_blocking(|| run_oneshot_with("partmove.exe", cli::schedule_list_args(), cli::event_or_doc))
        .await
        .map_err(|e| e.to_string())?
}

/// `schedule add` dry run: answers with the `schedule_plan` event (definition
/// + checks, incl. the executable-under-%ProgramFiles% and destination-ACL
/// checks; a refused plan returns with `blocked` set).
#[tauri::command]
pub async fn plan_schedule_add(disk: u32, partition: u32, opts: cli::ScheduleOpts) -> Result<Value, String> {
    let args = cli::schedule_add_args(disk, partition, &opts, false)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot_with("partmove.exe", args, cli::sched_plan_or_doc))
        .await
        .map_err(|e| e.to_string())?
}

/// `schedule add --apply --yes` as the elevated GUI user: writes the definition
/// + destination key under %ProgramData% and registers the Task Scheduler task.
#[tauri::command]
pub async fn run_schedule_add(app: AppHandle, disk: u32, partition: u32, opts: cli::ScheduleOpts, run_id: u64) -> Result<(), String> {
    let args = cli::schedule_add_args(disk, partition, &opts, true)?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// `schedule run` dry run: answers with the `schedule_decision` event (the
/// full/incr choice, base, output, retention deletions).
#[tauri::command]
pub async fn plan_schedule_run(name: String) -> Result<Value, String> {
    let args = cli::schedule_run_args(&name, false)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot_with("partmove.exe", args, cli::sched_plan_or_doc))
        .await
        .map_err(|e| e.to_string())?
}

/// `schedule run --apply --yes` — "run now": the same backup the task would do
/// but as the elevated GUI user, not SYSTEM; the CLI's trust chain applies
/// unchanged. Streams the decision then ordinary backup progress + backup_done.
#[tauri::command]
pub async fn run_schedule_run(app: AppHandle, name: String, run_id: u64) -> Result<(), String> {
    let args = cli::schedule_run_args(&name, true)?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// `schedule remove` dry run: answers with the `schedule_decision` event
/// (action `remove`); apply deletes only the task and the definition, never
/// an image file.
#[tauri::command]
pub async fn plan_schedule_remove(name: String) -> Result<Value, String> {
    let args = cli::schedule_remove_args(&name, false)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot_with("partmove.exe", args, cli::sched_plan_or_doc))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_schedule_remove(app: AppHandle, name: String, run_id: u64) -> Result<(), String> {
    let args = cli::schedule_remove_args(&name, true)?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// The root folders of a mounted volume, for the split wizard's folder list (read-only).
#[tauri::command]
pub async fn list_root_dirs(letter: String) -> Result<Value, String> {
    let root = cli::drive_root(&letter)?;
    tauri::async_runtime::spawn_blocking(move || {
        let rd = std::fs::read_dir(&root).map_err(|e| crate::tr!("{root} を読み取れません: {e}", "could not read {root}: {e}"))?;
        let mut dirs: Vec<String> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                cli::offer_root_dir(&name, file_attrs(&e)).then_some(name)
            })
            .collect();
        dirs.sort_by_key(|n| n.to_lowercase());
        Ok(json!({ "root": root, "dirs": dirs.iter().map(|n| json!({ "name": n })).collect::<Vec<_>>() }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(windows)]
fn file_attrs(e: &std::fs::DirEntry) -> u32 {
    use std::os::windows::fs::MetadataExt;
    e.metadata().map(|m| m.file_attributes()).unwrap_or(0)
}

#[cfg(not(windows))]
fn file_attrs(_: &std::fs::DirEntry) -> u32 {
    0
}

#[tauri::command]
pub async fn run_clone(
    app: AppHandle,
    source: u32,
    target: u32,
    opts: CloneOpts,
    expected: cli::ExpectedDisk,
    run_id: u64,
) -> Result<(), String> {
    let args = cli::clone_args(source, target, &opts, true, Some(&expected))?;
    start_run(&app, "ssdclone.exe", args, run_id)
}

#[tauri::command]
pub async fn run_move(
    app: AppHandle,
    disk: u32,
    partition: u32,
    to: u64,
    allow_system: Option<bool>,
    preos: Option<bool>,
    run_id: u64,
) -> Result<(), String> {
    let args = cli::move_args(
        disk,
        partition,
        to,
        &journal_path(),
        true,
        allow_system.unwrap_or(false),
        preos.unwrap_or(false),
    );
    start_run(&app, "partmove.exe", args, run_id)
}

#[tauri::command]
pub async fn plan_create(disk: u32, opts: cli::CreateOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::create_args(disk, &opts, false, allow_system.unwrap_or(false));
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_create(app: AppHandle, disk: u32, opts: cli::CreateOpts, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::create_args(disk, &opts, true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

#[tauri::command]
pub async fn plan_delete(disk: u32, partition: u32, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::delete_args(disk, partition, false, allow_system.unwrap_or(false));
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_delete(app: AppHandle, disk: u32, partition: u32, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::delete_args(disk, partition, true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

#[tauri::command]
pub async fn plan_format(disk: u32, partition: u32, opts: cli::FormatOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::format_args(disk, partition, &opts, &journal_path(), false, allow_system.unwrap_or(false));
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_format(app: AppHandle, disk: u32, partition: u32, opts: cli::FormatOpts, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::format_args(disk, partition, &opts, &journal_path(), true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

#[tauri::command]
pub async fn plan_resize(disk: u32, partition: u32, size: Option<u64>, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::resize_args(disk, partition, size, &journal_path(), false, allow_system.unwrap_or(false));
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_resize(app: AppHandle, disk: u32, partition: u32, size: u64, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::resize_args(disk, partition, Some(size), &journal_path(), true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

#[tauri::command]
pub async fn plan_copy(src_disk: u32, partition: u32, dst_disk: u32, opts: cli::CopyOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::copy_args(src_disk, partition, dst_disk, &opts, &journal_path(), false, allow_system.unwrap_or(false));
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_copy(app: AppHandle, src_disk: u32, partition: u32, dst_disk: u32, opts: cli::CopyOpts, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::copy_args(src_disk, partition, dst_disk, &opts, &journal_path(), true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

/// `allow_system` is what lets the system disk's MBR -> GPT conversion through
/// (`--allow-system-disk`, the mbr2gpt path); every other system-disk convert
/// still comes back refused in the plan.
#[tauri::command]
pub async fn plan_convert(disk: u32, to: String, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::convert_args(disk, &to, false, allow_system.unwrap_or(false));
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_convert(app: AppHandle, disk: u32, to: String, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::convert_args(disk, &to, true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

/// `partmove check` dry run — only meaningful for `--repair`: a plain check or
/// surface scan is read-only and runs the real work without --apply, so the
/// wizard sends those straight to [`run_check`]. The repair dry run emits the
/// plan + refusals without running chkdsk.
#[tauri::command]
pub async fn plan_check(disk: u32, partition: u32, opts: cli::CheckOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::check_args(disk, partition, &opts, &journal_path(), false, allow_system.unwrap_or(false));
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

/// `partmove check` run, streamed: read-only chkdsk or a surface scan needs no
/// --apply and still takes minutes, so it goes through the run screen like
/// `scan_recover`; `--repair` runs `chkdsk /f /x` under --apply --yes. The CLI
/// exits with the chkdsk verdict (0-3), so a nonzero exit is a result, not a
/// crash — the frontend keys the result screen off the `check`/`surface`
/// event, not the code.
#[tauri::command]
pub async fn run_check(app: AppHandle, disk: u32, partition: u32, opts: cli::CheckOpts, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::check_args(disk, partition, &opts, &journal_path(), opts.repair, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

/// `partmove fsconvert` dry run (FAT -> NTFS in place, or NTFS -> FAT32 via
/// the stage/format/restore journal).
#[tauri::command]
pub async fn plan_fsconvert(disk: u32, partition: u32, opts: cli::FsconvertOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::fsconvert_args(disk, partition, &opts, &journal_path(), false, allow_system.unwrap_or(false))?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_fsconvert(app: AppHandle, disk: u32, partition: u32, opts: cli::FsconvertOpts, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::fsconvert_args(disk, partition, &opts, &journal_path(), true, allow_system.unwrap_or(false))?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// `partmove recluster` dry run — the plan reports cluster_from/to, the staged
/// file tally and which files cannot move.
#[tauri::command]
pub async fn plan_recluster(disk: u32, partition: u32, cluster: u64, stage: String, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::recluster_args(disk, partition, cluster, &stage, &journal_path(), false, allow_system.unwrap_or(false))?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_recluster(app: AppHandle, disk: u32, partition: u32, cluster: u64, stage: String, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::recluster_args(disk, partition, cluster, &stage, &journal_path(), true, allow_system.unwrap_or(false))?;
    start_run(&app, "partmove.exe", args, run_id)
}

#[tauri::command]
pub async fn plan_wipe(disk: u32, partition: Option<u32>, opts: cli::WipeOpts, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::wipe_args(disk, partition, &opts, false, allow_system.unwrap_or(false), None)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_wipe(app: AppHandle, disk: u32, partition: Option<u32>, opts: cli::WipeOpts, allow_system: Option<bool>, expected: cli::ExpectedDisk, run_id: u64) -> Result<(), String> {
    let journal = journal_path();
    if journal.try_exists().map_err(|e| e.to_string())? {
        return Err(crate::tr!("未完了の操作があるため消去できません: {}", "cannot wipe while an earlier operation is unfinished: {}", journal.display()));
    }
    let args = cli::wipe_args(disk, partition, &opts, true, allow_system.unwrap_or(false), Some(&expected))?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// `partmove recover` scan: read-only but streamed so its progress shows.
#[tauri::command]
pub async fn scan_recover(app: AppHandle, disk: u32, deep: bool, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::recover_args(disk, deep, None, &journal_path(), false, allow_system.unwrap_or(false))?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// Apply a reviewed restore (`--pick n --apply`).
#[tauri::command]
pub async fn run_recover(app: AppHandle, disk: u32, deep: bool, pick: u64, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::recover_args(disk, deep, Some(pick), &journal_path(), true, allow_system.unwrap_or(false))?;
    start_run(&app, "partmove.exe", args, run_id)
}

/// Dry-run of a picked restore candidate (the `plan` the apply would write).
#[tauri::command]
pub async fn plan_recover(disk: u32, deep: bool, pick: u64, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::recover_args(disk, deep, Some(pick), &journal_path(), false, allow_system.unwrap_or(false))?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

/// `partmove align-check` (read-only; the disk view shows it as a badge).
#[tauri::command]
pub async fn align_check(state: State<'_, AppState>, disk: u32) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", cli::align_check_args(disk)))
        .await
        .map_err(|e| e.to_string())?
}

/// Dry-run one property change (letter / label / set-type / set-attr).
#[tauri::command]
pub async fn plan_prop(disk: u32, partition: u32, op: cli::PropOp, allow_system: Option<bool>) -> Result<Value, String> {
    let args = cli::prop_args(disk, partition, &op, &journal_path(), false, allow_system.unwrap_or(false))?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

/// Apply one reviewed property change. These finish instantly, so the dialog
/// runs them one at a time with `run_oneshot` instead of the run screen.
#[tauri::command]
pub async fn run_prop(state: State<'_, AppState>, disk: u32, partition: u32, op: cli::PropOp, allow_system: Option<bool>) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    let args = cli::prop_args(disk, partition, &op, &journal_path(), true, allow_system.unwrap_or(false))?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn resume_move(app: AppHandle, allow_system: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::resume_args(&journal_path(), true, allow_system.unwrap_or(false));
    start_run(&app, "partmove.exe", args, run_id)
}

/// `partmove media …` dry run. A refused destination still returns its plan
/// (`blocked` carries the CLI's reason) so the wizard can show free space and
/// the missing oscdimg next to the refusal.
#[tauri::command]
pub async fn plan_media(dest: cli::MediaDest, overwrite: Option<bool>) -> Result<Value, String> {
    let args = cli::media_args(&dest, overwrite.unwrap_or(false), false)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot_with("partmove.exe", args, cli::plan_or_blocked))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn run_media(app: AppHandle, dest: cli::MediaDest, overwrite: Option<bool>, run_id: u64) -> Result<(), String> {
    let args = cli::media_args(&dest, overwrite.unwrap_or(false), true)?;
    start_run(&app, "partmove.exe", args, run_id)
}

#[tauri::command]
pub async fn cancel_run(state: State<'_, AppState>) -> Result<bool, String> {
    let child = state.child.lock().unwrap().clone();
    match child {
        Some(c) => {
            let _ = c.lock().unwrap().kill();
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Ask the frontend for confirmation when the window is closed mid-run;
/// the frontend calls this after the user agrees.
#[tauri::command]
pub async fn force_exit(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(c) = state.child.lock().unwrap().take() {
        let _ = c.lock().unwrap().kill();
    }
    app.exit(0);
    #[allow(unreachable_code)]
    Ok(())
}

/// Remedy for the allocate pagefile check: take the pagefile off these drives
/// (`partmove pagefile --off … --apply`); Windows applies it at the next boot.
#[tauri::command]
pub async fn fix_pagefile(state: State<'_, AppState>, letters: Vec<String>) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    let args = cli::pagefile_off_args(&letters)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

/// Remedy for the shrink-blocker hibernation check: delete the running
/// Windows' hiberfil.sys (`partmove hibernate --off --apply`). Disables
/// hibernation and fast startup, effective at once — no reboot needed.
#[tauri::command]
pub async fn fix_hibernation(state: State<'_, AppState>) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    tauri::async_runtime::spawn_blocking(|| run_oneshot("partmove.exe", cli::hibernate_off_args()))
        .await
        .map_err(|e| e.to_string())?
}

/// Remedy for the shrink-blocker shadow-storage check: delete every shadow copy
/// (restore point) stored on `volume` (`partmove shadows --delete … --apply`).
/// Destructive — the frontend makes the user confirm that explicitly first.
#[tauri::command]
pub async fn delete_shadows(state: State<'_, AppState>, volume: String) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    let args = cli::shadows_delete_args(&volume)?;
    tauri::async_runtime::spawn_blocking(move || run_oneshot("partmove.exe", args))
        .await
        .map_err(|e| e.to_string())?
}

/// Seconds between 「今すぐ再起動」 and the restart: time to save work elsewhere or
/// to take it back with `cancel_reboot`.
pub const REBOOT_DELAY_S: u32 = 60;

fn shutdown_exe(args: &[String], what: &str) -> Result<(), String> {
    let mut cmd = Command::new("shutdown.exe");
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| crate::tr!("shutdown.exe を起動できません: {e}", "could not start shutdown.exe: {e}"))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(crate::tr!("{what}できませんでした: {}", "could not {what}: {}", why.trim()));
    }
    Ok(())
}

/// Restart Windows (after a pagefile change) in [`REBOOT_DELAY_S`]. Refused while a
/// run is in flight.
#[tauri::command]
pub async fn reboot(state: State<'_, AppState>) -> Result<u32, String> {
    if running(&state) {
        return Err(crate::lang::t("実行中の操作があるため再起動できません", "cannot restart while an operation is running").into());
    }
    shutdown_exe(
        &cli::restart_args(REBOOT_DELAY_S, crate::lang::t(
            "disk-manage: ページファイルの設定を反映するため再起動します",
            "disk-manage: restarting to apply the pagefile setting",
        )),
        crate::lang::t("再起動", "restart"),
    )?;
    Ok(REBOOT_DELAY_S)
}

/// Seconds between 「今すぐ再起動」 on a queued PreOS run and the restart itself.
/// Shorter than [`REBOOT_DELAY_S`]: the queue is already armed, the delay only
/// leaves room to save other work (shutdown /a still cancels it).
pub const PREOS_REBOOT_DELAY_S: u32 = 10;

/// Restart into a queued or re-armed PreOS run (`shutdown.exe /r /t 10`). Only
/// ever called after the second confirmation in the UI; refused while a run
/// is in flight.
#[tauri::command]
pub async fn reboot_preos(state: State<'_, AppState>) -> Result<u32, String> {
    if running(&state) {
        return Err(crate::lang::t("実行中の操作があるため再起動できません", "cannot restart while an operation is running").into());
    }
    shutdown_exe(
        &cli::restart_args(PREOS_REBOOT_DELAY_S, crate::lang::t(
            "disk-manage: 起動時実行 (PreOS) のため再起動します",
            "disk-manage: restarting for the boot-time run (PreOS)",
        )),
        crate::lang::t("再起動", "restart"),
    )?;
    Ok(PREOS_REBOOT_DELAY_S)
}

/// Take back a restart `reboot` scheduled (`shutdown /a`).
#[tauri::command]
pub async fn cancel_reboot() -> Result<(), String> {
    shutdown_exe(&["/a".to_string()], crate::lang::t("再起動の取り消し", "cancel the restart"))
}

/// Fetch + verify the signed release manifest (src/update.rs). `auto`: the
/// install can run here; `manual` says why not (`portable` / `updater`).
#[tauri::command]
pub async fn check_update() -> Result<Value, String> {
    use crate::update::Manual;
    let c = tauri::async_runtime::spawn_blocking(crate::update::check).await.map_err(|e| e.to_string())??;
    let manual = match c.manual {
        None => Value::Null,
        Some(Manual::Portable) => json!("portable"),
        Some(Manual::Updater(_)) => json!("updater"),
    };
    Ok(json!({ "current": c.current.to_string(), "latest": c.latest.to_string(), "manifest_sha256": crate::update::hex(&c.manifest_sha256), "newer": c.newer(), "auto": c.auto(), "manual": manual }))
}

async fn update_busy(state: &State<'_, AppState>) -> Result<Option<crate::update::Busy>, String> {
    let own_run = running(state);
    let journal = journal_path();
    let (procs, journal, preos) = tauri::async_runtime::spawn_blocking(move || {
        (
            crate::update::win::processes(),
            run_oneshot("partmove.exe", cli::journal_args(&journal)),
            run_oneshot("partmove.exe", cli::preos_args("status")),
        )
    })
    .await
    .map_err(|e| e.to_string())?;
    let procs = procs?;
    Ok(crate::update::busy(own_run, &procs, std::process::id(), &journal, &preos))
}

fn update_busy_error(b: crate::update::Busy) -> String {
    use crate::update::Busy;
    match b {
        Busy::Run => crate::lang::t("実行中の操作があるため更新できません。終わってから更新してください", "an operation is running: update after it finishes").into(),
        Busy::Cli(n) => crate::tr!("{n} が実行中です (予約バックアップの可能性もあります)。終わってから更新してください", "{n} is running (perhaps a scheduled backup): update after it finishes"),
        Busy::OtherGui => crate::lang::t("ほかの disk-manage のウィンドウを閉じてから更新してください", "close the other disk-manage windows, then update").into(),
        Busy::Journal => crate::lang::t("中断した作業があります。「中断した作業を再開」で終わらせてから更新してください", "there is interrupted work: finish it from \"Resume\" first, then update").into(),
        Busy::Preos(s) => crate::tr!("起動時実行 (PreOS) の予約が残っています ({s})。完了させるか取り消してから更新してください", "a boot-time run (PreOS) is still reserved ({s}): let it finish or cancel it, then update"),
        Busy::Unknown(e) => crate::tr!("実行中の作業を確認できないため更新しません: {e}", "cannot tell whether work is in flight, so no update: {e}"),
    }
}

fn post_stage_busy_error(check: Result<Option<crate::update::Busy>, String>) -> Result<(), String> {
    match check? {
        Some(b) => Err(update_busy_error(b)),
        None => Ok(()),
    }
}

/// 「今すぐ更新」: refuse while anything a new build could disturb is in
/// flight (update::busy), then download, verify and start setup; on success
/// the GUI exits shortly after, so the frontend can say so first, and setup
/// replaces it and starts the new one.
#[tauri::command]
pub async fn install_update(app: AppHandle, state: State<'_, AppState>, expected_version: String, expected_manifest_sha256: String) -> Result<Value, String> {
    let expected = crate::update::ExpectedUpdate {
        version: crate::update::parse_version(&expected_version).ok_or("bad expected update version")?,
        manifest_sha256: crate::update::parse_sha256(&expected_manifest_sha256).ok_or("bad expected update manifest hash")?,
    };
    if let Some(b) = update_busy(&state).await? {
        return Err(update_busy_error(b));
    }
    let current = crate::update::build_version()?;
    let floor = crate::update::parse_sequence(crate::update::SEQUENCE)?;
    let app_dir = crate::update::win::installed_dir().ok_or("this copy is not the installed one: install the update from the release page")?;
    let staged = tauri::async_runtime::spawn_blocking(move || crate::update::stage(&app_dir.join(crate::update::STAGING), current, floor, expected))
        .await
        .map_err(|e| e.to_string())??;
    if let Err(e) = post_stage_busy_error(update_busy(&state).await) {
        staged.discard();
        return Err(e);
    }
    let v = tauri::async_runtime::spawn_blocking(move || staged.launch()).await.map_err(|e| e.to_string())??;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1200));
        app.exit(0);
    });
    Ok(json!({ "version": v.to_string() }))
}

#[cfg(test)]
mod update_tests {
    use super::*;

    #[test]
    fn post_download_busy_check_blocks_new_gui_and_preos_before_launch() {
        assert!(post_stage_busy_error(Ok(Some(crate::update::Busy::OtherGui))).is_err());
        assert!(post_stage_busy_error(Ok(Some(crate::update::Busy::Preos("queued".into())))).is_err());
        assert!(post_stage_busy_error(Err("status probe failed".into())).is_err());
        assert!(post_stage_busy_error(Ok(None)).is_ok());
    }
}

/// The previous install's result, once (pending.txt is cleared): null, or
/// `{ target, ok, log }`.
#[tauri::command]
pub async fn update_outcome() -> Result<Value, String> {
    let o = tauri::async_runtime::spawn_blocking(crate::update::last_outcome).await.map_err(|e| e.to_string())?;
    Ok(match o {
        None => Value::Null,
        Some(o) => json!({ "target": o.target.to_string(), "ok": o.ok, "log": o.log.map(|p| p.display().to_string()) }),
    })
}

/// Open a version's release page. The URL is built from the parsed version,
/// and explorer.exe hands it to the signed-in user's shell, so the browser
/// does not start with this process's elevated token.
#[tauri::command]
pub async fn open_release(version: String) -> Result<(), String> {
    let v = crate::update::parse_version(&version).ok_or_else(|| format!("bad version {version:?}"))?;
    let mut cmd = Command::new("explorer.exe");
    cmd.arg(crate::update::release_url(v));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(NO_WINDOW);
    }
    cmd.spawn().map_err(|e| crate::tr!("ブラウザを開けません: {e}", "could not open the browser: {e}"))?;
    Ok(())
}

#[tauri::command]
pub async fn open_logs() -> Result<(), String> {
    let dir = logs_dir();
    std::fs::create_dir_all(&dir).map_err(|e| crate::tr!("ログフォルダを作れません: {e}", "could not create the log folder: {e}"))?;
    let mut cmd = Command::new("explorer.exe");
    cmd.arg(&dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(NO_WINDOW);
    }
    cmd.spawn().map_err(|e| crate::tr!("ログフォルダを開けません: {e}", "could not open the log folder: {e}"))?;
    Ok(())
}

/// 「問題を報告」: `partmove diag` into `%ProgramData%\disk-manage\diag\`, then Explorer
/// with the zip selected. Returns the `diag` event (zip path and the files in it).
#[tauri::command]
pub async fn make_diag(state: State<'_, AppState>) -> Result<Value, String> {
    if running(&state) {
        return Err(crate::lang::t("ほかの操作を実行中です", "another operation is running").into());
    }
    let dir = program_data_dir().join("diag");
    std::fs::create_dir_all(&dir).map_err(|e| crate::tr!("{} を作れません: {e}", "could not create {}: {e}", dir.display()))?;
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let out = dir.join(format!("disk-manage-diag-{secs}.zip"));
    let args = cli::diag_args(&out);
    let ev = tauri::async_runtime::spawn_blocking(move || run_oneshot_with("partmove.exe", args, cli::event_or_doc))
        .await
        .map_err(|e| e.to_string())??;
    let mut cmd = Command::new("explorer.exe");
    cmd.arg(format!("/select,{}", out.display()));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(NO_WINDOW);
    }
    let _ = cmd.spawn();
    Ok(ev)
}

/// Whether a run is in flight — used by the window close handler.
pub fn run_in_progress(state: &State<'_, AppState>) -> bool {
    running(state)
}
