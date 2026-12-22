mod audio;
mod background;
mod cloud;
mod cloud_job;
mod compact;
mod crashlog;
mod org;
mod phrases;
mod platform;
mod postprocess;
mod queue;
mod recording;
mod records;
mod restart;
mod resume;
mod saves;
mod storage;
use cloud::RecognitionConfig;
use records::{
    delete_entries_at, read_history_at, rename_entry_at, save_transcript_at,
    update_configuration_at, write_history_at, HistoryEntry,
};
use serde::Serialize;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex, MutexGuard,
};
use std::{
    fs,
    io::{BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager};

static HISTORY_LOCK: Mutex<()> = Mutex::new(());
static JOB_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Serializes tests that take the process-wide job lock.
#[cfg(test)]
static JOB_TEST_LOCK: Mutex<()> = Mutex::new(());
fn history_lock() -> Result<MutexGuard<'static, ()>, String> {
    HISTORY_LOCK.lock().map_err(|_| "errors.historyLock".into())
}
/// Who holds a job lock. Each guard owns a token, so a lock that was released
/// on its behalf (a wedged job reaped by the operation watchdog) is never
/// cleared again by that job's late drop.
struct JobOwner {
    token: u64,
    kind: &'static str,
    since: Instant,
}
/// Two exclusive slots. `heavy` is the long job (transcription, model
/// download, archive move, text processing, restart); `light` is a short
/// archive step (import, rename, delete). A light step may run next to the
/// transcription, so the interface is never locked by it; every other heavy
/// job excludes both.
#[derive(Default)]
struct Jobs {
    heavy: Option<JobOwner>,
    light: Option<JobOwner>,
}
static JOB_OWNER: Mutex<Jobs> = Mutex::new(Jobs {
    heavy: None,
    light: None,
});
static NEXT_JOB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// A recording is in progress. It has its own flag instead of the job lock,
/// so it never waits for a transcription and a transcription never ends it.
static RECORDING_ACTIVE: AtomicBool = AtomicBool::new(false);
fn job_owner() -> MutexGuard<'static, Jobs> {
    JOB_OWNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
fn is_light(kind: &str) -> bool {
    matches!(kind, "import" | "archive")
}
fn refresh_job_flag(jobs: &Jobs) {
    JOB_ACTIVE.store(
        jobs.heavy.is_some() || jobs.light.is_some(),
        Ordering::Release,
    );
}
struct JobGuard {
    token: u64,
}
impl JobGuard {
    /// `kind` names the work for the busy explanation shown to the user.
    fn acquire(kind: &'static str) -> Result<Self, String> {
        // A job that stopped responding must not keep everything else busy.
        background::reap_stale_operation();
        let mut jobs = job_owner();
        let token = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
        let owner = JobOwner {
            token,
            kind,
            since: Instant::now(),
        };
        if is_light(kind) {
            // Next to a transcription, never next to another heavy job.
            let blocked = jobs.light.is_some()
                || jobs
                    .heavy
                    .as_ref()
                    .is_some_and(|heavy| heavy.kind != "transcribe");
            if blocked {
                return Err("errors.operationBusy".to_owned());
            }
            jobs.light = Some(owner);
        } else {
            let moves_archive = matches!(kind, "storage" | "restart");
            let blocked = jobs.heavy.is_some()
                || jobs.light.is_some()
                || (kind != "transcribe" && RECORDING_ACTIVE.load(Ordering::Acquire))
                || (moves_archive && (queue::is_busy() || saves::busy()));
            if blocked {
                return Err("errors.operationBusy".to_owned());
            }
            jobs.heavy = Some(owner);
        }
        refresh_job_flag(&jobs);
        Ok(Self { token })
    }
    fn token(&self) -> u64 {
        self.token
    }
}
/// Releases the job lock if `token` still owns it.
fn release_job(token: u64) -> bool {
    let mut jobs = job_owner();
    let mut released = false;
    if jobs
        .heavy
        .as_ref()
        .is_some_and(|owner| owner.token == token)
    {
        jobs.heavy = None;
        released = true;
    }
    if jobs
        .light
        .as_ref()
        .is_some_and(|owner| owner.token == token)
    {
        jobs.light = None;
        released = true;
    }
    refresh_job_flag(&jobs);
    released
}
/// `(kind, held for)` of what keeps the app busy: a job, else the queued
/// transcriptions waiting for their turn.
fn job_holder() -> Option<(&'static str, Duration)> {
    let jobs = job_owner();
    jobs.heavy
        .as_ref()
        .or(jobs.light.as_ref())
        .map(|owner| (owner.kind, owner.since.elapsed()))
        .or_else(|| saves::busy().then_some(("import", Duration::ZERO)))
        .or_else(|| queue::is_busy().then_some(("transcribe", Duration::ZERO)))
}
impl Drop for JobGuard {
    fn drop(&mut self) {
        release_job(self.token);
    }
}
/// Held for the whole life of a recording session.
struct RecordingGuard;
impl RecordingGuard {
    fn acquire() -> Result<Self, String> {
        background::reap_stale_operation();
        let jobs = job_owner();
        // A transcription may run; the archive move, a download or a restart may not.
        let blocked = jobs
            .heavy
            .as_ref()
            .is_some_and(|heavy| heavy.kind != "transcribe")
            || RECORDING_ACTIVE
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err();
        if blocked {
            return Err("errors.operationBusy".to_owned());
        }
        Ok(Self)
    }
}
impl Drop for RecordingGuard {
    fn drop(&mut self) {
        RECORDING_ACTIVE.store(false, Ordering::Release);
    }
}
/// A recording is being captured.
pub(crate) fn recording_active() -> bool {
    RECORDING_ACTIVE.load(Ordering::Acquire)
}

#[derive(Serialize)]
struct ModelStatus {
    id: &'static str,
    installed: bool,
}
#[derive(Serialize)]
struct RuntimeStatus {
    ffmpeg: bool,
    whisper: bool,
    nemo: bool,
}
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Progress {
    kind: &'static str,
    stage: &'static str,
    current: u64,
    total: u64,
    elapsed: u64,
    /// The record a transcription works on; absent for other kinds of work.
    record_id: Option<String>,
}
#[derive(Serialize)]
struct HistoryDetail {
    entry: HistoryEntry,
    text: String,
    warning: Option<String>,
    /// Timed phrases of `text` (`start_ms`, `end_ms`, `text`, optional
    /// `speaker`), when the model gave times.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    segments: Vec<phrases::Phrase>,
}

const MODELS: [(&str, &str, u64); 4] = [
    ("whisper-tiny", "ggml-tiny.bin", 77_691_713),
    ("whisper-base", "ggml-base.bin", 147_951_465),
    ("whisper-small", "ggml-small.bin", 487_601_967),
    ("nemotron-3.5", "nemotron-3.5.ready", 742_090_464),
];
fn clock() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn bin(name: &str) -> Option<PathBuf> {
    if cfg!(mobile) {
        return None;
    }
    let executable = if cfg!(windows) && Path::new(name).extension().is_none() {
        format!("{name}.exe")
    } else {
        name.into()
    };
    let name = executable.as_str();
    let mut paths = std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .map(|directory| directory.join(name))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for dir in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/snap/bin",
    ] {
        paths.push(PathBuf::from(dir).join(name));
    }
    if let Ok(home) = storage::home_dir() {
        paths.push(home.join(".local/bin").join(name));
    }
    paths
        .into_iter()
        .find(|path| path.is_file() && Command::new(path).arg("--help").output().is_ok())
}
/// Display title of an archive name: `Meeting.m4a` → `Meeting`.
pub(crate) fn record_name_title(name: &str) -> String {
    let path = Path::new(name);
    let audio = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["m4a", "mp3", "wav", "aac", "flac", "ogg", "mp4", "webm"]
            .contains(&e.to_ascii_lowercase().as_str())
    });
    let title = if audio {
        path.file_stem().and_then(|s| s.to_str()).unwrap_or(name)
    } else {
        name
    };
    let title: String = title
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    if title.is_empty() {
        "Recording".into()
    } else {
        title
    }
}
fn base() -> Result<PathBuf, String> {
    storage::active_root()
}
fn model_path(id: &str) -> Result<PathBuf, String> {
    let file = MODELS
        .iter()
        .find(|(key, _, _)| *key == id)
        .ok_or("errors.localModelUnknown")?
        .1;
    Ok(base()?.join("models").join(file))
}
fn read_history() -> Result<Vec<HistoryEntry>, String> {
    let _lock = history_lock()?;
    read_history_at(&base()?)
}
fn audio_duration(path: &Path) -> Option<f64> {
    audio::duration(path).or_else(|| {
        let mut probe = Command::new(bin("ffprobe")?);
        probe
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "default=noprint_wrappers=1:nokey=1",
            ])
            .arg(path);
        let value = command_result(probe, "progress.audioDuration")
            .ok()?
            .parse::<f64>()
            .ok()?;
        (value.is_finite() && value > 0.0).then_some(value)
    })
}
/// Saves only while the calling run still owns its operation (see
/// `background::commit`), so a reaped run never overwrites its retry.
fn save_transcript(id: &str, model: String, text: &str) -> Result<(), String> {
    background::commit(|| {
        let _lock = history_lock()?;
        save_transcript_at(&base()?, id, model, text)
    })
}
fn emit(
    app: &tauri::AppHandle,
    kind: &'static str,
    stage: &'static str,
    current: u64,
    total: u64,
    elapsed: u64,
) {
    if (kind == "import" && background::current_operation_id().is_none())
        || background::stale_thread()
    {
        return;
    }
    background::operation_progress(
        kind,
        serde_json::json!({"kind":kind,"stage":stage,"current":current,"total":total,"elapsed":elapsed}),
    );
    let _ = app.emit(
        "task-progress",
        Progress {
            kind,
            stage,
            current,
            total,
            elapsed,
            record_id: background::current_record_id(),
        },
    );
}
fn command_result(mut c: Command, _action: &str) -> Result<String, String> {
    let out = c
        .output()
        .map_err(|e| format!("errors.processFailed|{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "errors.processFailed|{}",
            String::from_utf8_lossy(&out.stderr)
                .trim()
                .chars()
                .take(700)
                .collect::<String>()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
fn tail(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .chars()
        .rev()
        .take(700)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}
fn nemo_downloaded_bytes() -> u64 {
    let root = std::env::var_os("NEMO_SPEECH_MODEL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = storage::home_dir().unwrap_or_default();
            #[cfg(target_os = "macos")]
            {
                home.join("Library/Caches/NeMoSpeech/models")
            }
            #[cfg(not(target_os = "macos"))]
            {
                std::env::var_os("XDG_CACHE_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".cache"))
                    .join("nemo-speech/models")
            }
        })
        .join("nvidia/nemotron-3.5-asr-streaming-0.6b");
    let Ok(revisions) = fs::read_dir(root) else {
        return 0;
    };
    revisions
        .filter_map(Result::ok)
        .filter_map(|revision| {
            fs::metadata(
                revision
                    .path()
                    .join("nemotron-3.5-asr-streaming-0.6b.q8_0.gguf.partial"),
            )
            .ok()
            .map(|m| m.len())
        })
        .max()
        .unwrap_or(0)
}
/// One tick of a supervised child process: `None` while it runs. A stopped
/// or reaped operation kills and reaps the child, so a retry never races a
/// leftover process over the same files.
fn child_exit(child: &mut std::process::Child) -> Result<Option<std::process::ExitStatus>, String> {
    if let Err(error) = background::check_current() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    child
        .try_wait()
        .map_err(|e| format!("errors.operationFailed|{e}"))
}
fn monitored(
    mut c: Command,
    app: &tauri::AppHandle,
    kind: &'static str,
    stage: &'static str,
    log: &Path,
    total: u64,
    partial: Option<&Path>,
    meter: bool,
) -> Result<(), String> {
    c.stdout(Stdio::null())
        .stderr(fs::File::create(log).map_err(|e| format!("errors.operationFailed|{e}"))?);
    let mut child = c.spawn().map_err(|e| format!("errors.processFailed|{e}"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child_exit(&mut child)? {
            if !status.success() {
                return Err(format!("errors.processFailed|{}", tail(log)));
            }
            emit(app, kind, stage, total, total, start.elapsed().as_secs());
            return Ok(());
        }
        let current = if let Some(p) = partial {
            fs::metadata(p).map(|m| m.len()).unwrap_or(0)
        } else {
            let s = fs::read_to_string(log).unwrap_or_default();
            let percent = if meter {
                s.split(['\r', '\n'])
                    .filter_map(|line| {
                        let fields: Vec<_> = line.split_whitespace().collect();
                        if fields.len() > 3 && fields[0].parse::<u64>().is_ok() {
                            fields[2].parse::<u64>().ok()
                        } else {
                            None
                        }
                    })
                    .next_back()
                    .unwrap_or(0)
            } else {
                s.split("progress = ")
                    .skip(1)
                    .filter_map(|p| p.split('%').next()?.trim().parse::<u64>().ok())
                    .last()
                    .unwrap_or(0)
            };
            if meter {
                let bytes = nemo_downloaded_bytes();
                if bytes > 0 {
                    bytes
                } else {
                    percent.min(99) * total / 100
                }
            } else {
                percent.min(99) * total / 100
            }
        };
        emit(
            app,
            kind,
            stage,
            current.min(total.saturating_sub(1)),
            total,
            start.elapsed().as_secs(),
        );
        thread::sleep(Duration::from_millis(350));
    }
}
fn monitored_whisper(
    mut c: Command,
    app: &tauri::AppHandle,
    log: &Path,
    stdout_path: &Path,
    configuration: &RecognitionConfig,
) -> Result<(), String> {
    c.stdout(fs::File::create(stdout_path).map_err(|e| format!("errors.operationFailed|{e}"))?)
        .stderr(fs::File::create(log).map_err(|e| format!("errors.operationFailed|{e}"))?);
    let mut child = c
        .spawn()
        .map_err(|e| format!("errors.operationFailed|{e}"))?;
    let start = Instant::now();
    let mut last = String::new();
    let mut promoted = false;
    loop {
        let lines = fs::read_to_string(stdout_path).unwrap_or_default();
        let text = lines
            .lines()
            .filter_map(|line| {
                if line.starts_with("[00:") {
                    line.split_once(']').map(|(_, body)| body.trim())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        if !text.is_empty() && text != last {
            if !promoted {
                promoted = cloud::mark_working(configuration).is_ok();
            }
            partial(app, &text);
            last = text;
        }
        if let Some(status) = child_exit(&mut child)? {
            if !status.success() {
                return Err(format!("errors.whisperTranscribe|{}", tail(log)));
            }
            emit(
                app,
                "transcribe",
                "progress.recognizeWhisper",
                100,
                100,
                start.elapsed().as_secs(),
            );
            return Ok(());
        }
        let log_text = fs::read_to_string(log).unwrap_or_default();
        let percent = log_text
            .split("progress = ")
            .skip(1)
            .filter_map(|p| p.split('%').next()?.trim().parse::<u64>().ok())
            .last()
            .unwrap_or(0)
            .min(99);
        emit(
            app,
            "transcribe",
            "progress.recognizeWhisper",
            percent,
            100,
            start.elapsed().as_secs(),
        );
        thread::sleep(Duration::from_millis(350));
    }
}
#[tauri::command]
fn runtime_status() -> RuntimeStatus {
    RuntimeStatus {
        ffmpeg: bin("ffmpeg").is_some(),
        whisper: bin("whisper-cli").is_some(),
        nemo: bin("nemo-speech").is_some(),
    }
}
#[tauri::command]
fn model_status() -> Result<Vec<ModelStatus>, String> {
    if cfg!(mobile) {
        return Ok(vec![]);
    }
    MODELS
        .iter()
        .map(|(id, _, _)| {
            Ok(ModelStatus {
                id,
                installed: model_path(id)?.exists(),
            })
        })
        .collect()
}
#[tauri::command]
fn list_history() -> Result<Vec<HistoryEntry>, String> {
    let mut entries = read_history()?;
    entries.reverse();
    Ok(entries)
}
#[tauri::command]
async fn import_audio(
    app: tauri::AppHandle,
    path: String,
    name: Option<String>,
    configuration: RecognitionConfig,
) -> Result<HistoryEntry, String> {
    let job = JobGuard::acquire("import")?;
    tauri::async_runtime::spawn_blocking(move || {
        let _job = job;
        if recording::source_id(Path::new(&path)).is_some_and(|id| saves::contains(&id)) {
            return Err("errors.operationBusy".into());
        }
        // The operation slot is single. While a queued transcription owns it,
        // the import runs without one: that transcription keeps the process
        // (and, on Android, the foreground service) alive meanwhile.
        let mut operation =
            match background::OperationGuard::start(&app, &_job, "import", None, false) {
                Ok(operation) => Some(operation),
                Err(error) if error == "errors.operationBusy" && queue::is_busy() => None,
                Err(error) => return Err(error),
            };
        let result = import_audio_sync(&app, path, name, configuration);
        if let Some(operation) = operation.as_mut() {
            operation.finish(&result);
        }
        result
    })
    .await
    .map_err(|e| format!("errors.operationFailed|{e}"))?
}
fn import_audio_sync(
    app: &tauri::AppHandle,
    path: String,
    name: Option<String>,
    configuration: RecognitionConfig,
) -> Result<HistoryEntry, String> {
    import_audio_with_id(app, path, name, configuration, None, None)
}
fn import_audio_with_id(
    app: &tauri::AppHandle,
    path: String,
    name: Option<String>,
    mut configuration: RecognitionConfig,
    stable_id: Option<String>,
    captured_at: Option<u64>,
) -> Result<HistoryEntry, String> {
    configuration.validate()?;
    platform::validate_configuration(&configuration)?;
    let source = Path::new(&path);
    let is_uri = path.starts_with("content://");
    let requested_name = name
        .as_deref()
        .and_then(|name| Path::new(name).file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.chars().any(char::is_control));
    let original_name = requested_name.or_else(|| {
        if is_uri {
            None
        } else {
            source.file_name().and_then(|name| name.to_str())
        }
    });
    let extension = original_name
        .and_then(|name| Path::new(name).extension())
        .and_then(|extension| extension.to_str())
        .map(str::to_lowercase);
    if !is_uri
        && !extension.as_ref().is_some_and(|extension| {
            ["m4a", "mp3", "wav", "mp4", "aac", "flac", "ogg"].contains(&extension.as_str())
        })
    {
        return Err("errors.audioFormatUnsupported".into());
    }
    let id = stable_id
        .or_else(|| recording::allocated_recording_id(source))
        .unwrap_or_else(|| {
            format!(
                "hearing-{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            )
        });
    if !is_uri {
        let existing = {
            let _lock = history_lock()?;
            read_history_at(&base()?)?
                .into_iter()
                .find(|entry| entry.id == id)
        };
        if let Some(entry) = existing {
            if !compact::archived_matches(source, Path::new(&entry.input_path))? {
                return Err("errors.audioRead".into());
            }
            recording::imported(source);
            return Ok(entry);
        }
    }
    // A finished recording is compacted once (AAC, or lossless FLAC) before it
    // is archived. Any failure keeps the original PCM; user imports keep bytes.
    let compacted = if !is_uri && recording::is_recording_source(source) {
        background::check_current()?;
        emit(app, "import", "progress.copyAudio", 0, 1, 0);
        let stem = base()?.join("temp").join(format!(
            "{id}-compact-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        // Compaction runs beside the job so it keeps its heartbeat and can be
        // stopped; an abandoned encoder only leaves a scratch file behind.
        let (send, receive) = std::sync::mpsc::channel();
        {
            let (app, source) = (app.clone(), source.to_owned());
            thread::spawn(move || {
                let _ = send.send(compact::compact_recording(&app, &source, &stem));
            });
        }
        let started = Instant::now();
        loop {
            match receive.recv_timeout(Duration::from_secs(1)) {
                Ok(result) => break result,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break None,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    background::check_current()?;
                    emit(
                        app,
                        "import",
                        "progress.copyAudio",
                        0,
                        1,
                        started.elapsed().as_secs(),
                    );
                }
            }
        }
    } else {
        None
    };
    let compacted_extension = compacted.as_ref().map(|(_, extension)| *extension);
    let (staging, copied, extension) = if let Some((staging, compact_extension)) = compacted {
        let size = fs::metadata(&staging).map(|m| m.len()).unwrap_or(0);
        emit(app, "import", "progress.copyAudio", 1, 1, 0);
        (staging, size, Some(compact_extension.to_owned()))
    } else {
        let staging = base()?.join("temp").join(format!(
            "{}-import.audio",
            scratch_stem(&id, background::current_operation_id().as_deref())
        ));
        let mut input = platform::open_audio(app, &path)?;
        let total = input.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        let mut output =
            fs::File::create(&staging).map_err(|e| format!("errors.operationFailed|{e}"))?;
        let start = Instant::now();
        let mut copied = 0u64;
        let mut buffer = vec![0u8; 256 * 1024];
        let copy_result = (|| -> Result<(), String> {
            loop {
                background::check_current()?;
                let n = input
                    .read(&mut buffer)
                    .map_err(|e| format!("errors.operationFailed|{e}"))?;
                if n == 0 {
                    break;
                }
                output
                    .write_all(&buffer[..n])
                    .map_err(|e| format!("errors.operationFailed|{e}"))?;
                copied += n as u64;
                emit(
                    app,
                    "import",
                    "progress.copyAudio",
                    copied,
                    total,
                    start.elapsed().as_secs(),
                );
            }
            Ok(())
        })();
        if let Err(e) = copy_result {
            drop(output);
            let _ = fs::remove_file(&staging);
            return Err(e);
        }
        if let Err(e) = output.sync_all() {
            drop(output);
            let _ = fs::remove_file(&staging);
            return Err(format!("errors.audioRead|{e}"));
        }
        drop(output);
        (staging, copied, extension)
    };
    let extension = match extension {
        Some(extension)
            if ["m4a", "mp3", "wav", "mp4", "aac", "flac", "ogg"].contains(&extension.as_str()) =>
        {
            extension
        }
        _ => match audio::detect_extension(&staging) {
            Ok(extension) => extension.to_owned(),
            Err(error) => {
                let _ = fs::remove_file(&staging);
                return Err(error);
            }
        },
    };
    let name = original_name
        .map(|name| match compacted_extension {
            // The archive name's extension always matches the stored format.
            Some(compact_extension) => Path::new(name)
                .with_extension(compact_extension)
                .to_string_lossy()
                .into_owned(),
            None => name.to_owned(),
        })
        .unwrap_or_else(|| format!("Recording-{}.{extension}", clock()));
    let target = base()?.join("input").join(format!("{id}.{extension}"));
    // A stopped or reaped import must not touch the archive: its retry may
    // already own this record. Both archive writes happen only while this
    // run still owns the operation.
    if let Err(error) = background::commit(|| {
        fs::rename(&staging, &target).map_err(|error| format!("errors.audioRead|{error}"))
    }) {
        let _ = fs::remove_file(&staging);
        return Err(error);
    }
    let entry = HistoryEntry {
        id,
        name,
        input_path: target.to_string_lossy().into_owned(),
        output_path: None,
        model: None,
        configuration: Some(configuration),
        created_at: captured_at.unwrap_or_else(clock),
        completed_at: None,
        size_bytes: Some(copied),
        duration_seconds: audio_duration(&target).or_else(|| {
            if captured_at.is_none() {
                platform::native_audio_duration(app, &target)
            } else {
                None
            }
        }),
        results: vec![],
        incomplete_ranges: vec![],
    };
    let committed = background::commit(|| {
        let _lock = history_lock()?;
        let dir = base()?;
        let mut entries = read_history_at(&dir)?;
        if let Some(existing) = entries.iter().find(|existing| existing.id == entry.id) {
            return Ok(existing.clone());
        }
        entries.push(entry.clone());
        write_history_at(&dir, &entries)?;
        Ok(entry.clone())
    });
    match committed {
        Ok(entry) => {
            recording::imported(source);
            Ok(entry)
        }
        Err(error) => {
            remove_unreferenced_audio(&target);
            Err(error)
        }
    }
}
/// Removes an archive file that no history entry points at (a run that did
/// not get to commit). A file another run already committed stays.
fn remove_unreferenced_audio(target: &Path) {
    let Ok(_lock) = history_lock() else { return };
    let referenced = base()
        .and_then(|dir| read_history_at(&dir))
        .map(|entries| {
            entries
                .iter()
                .any(|entry| Path::new(&entry.input_path) == target)
        })
        // Unknown history: keep the file rather than risk an archived record.
        .unwrap_or(true);
    if !referenced {
        let _ = fs::remove_file(target);
    }
}
#[tauri::command]
fn get_history(id: String) -> Result<HistoryDetail, String> {
    let _lock = history_lock()?;
    let entry = read_history_at(&base()?)?
        .into_iter()
        .find(|e| e.id == id)
        .ok_or("errors.recordMissing")?;
    let (text, warning) = match &entry.output_path {
        Some(path) => match fs::read_to_string(path) {
            Ok(text) => (text, None),
            Err(_) => (
                String::new(),
                Some("errors.transcriptUnavailable".to_owned()),
            ),
        },
        None => (String::new(), None),
    };
    let segments = entry
        .output_path
        .as_ref()
        .map(|path| records::read_phrases(Path::new(path), &text))
        .unwrap_or_default();
    Ok(HistoryDetail {
        entry,
        text,
        warning,
        segments,
    })
}
#[tauri::command]
fn update_record_configuration(
    id: String,
    configuration: RecognitionConfig,
) -> Result<HistoryEntry, String> {
    let _job = JobGuard::acquire("archive")?;
    let _lock = history_lock()?;
    update_configuration_at(&base()?, &id, configuration)
}
#[tauri::command]
async fn set_storage_parent(
    app: tauri::AppHandle,
    parent: String,
) -> Result<cloud::PublicSettings, String> {
    if cfg!(mobile) {
        return Err("errors.storageChangeUnavailableMobile".into());
    }
    let job = JobGuard::acquire("storage")?;
    tauri::async_runtime::spawn_blocking(move || {
        let _job = job;
        let _history = history_lock()?;
        let source = base()?;
        cloud::preserve_settings()?;
        let started = Instant::now();
        let root = storage::migrate(&source, Path::new(&parent), |current, total| {
            emit(
                &app,
                "storage",
                "progress.copyArchive",
                current,
                total,
                started.elapsed().as_secs(),
            )
        })?;
        app.asset_protocol_scope()
            .allow_directory(root.join("input"), false)
            .map_err(|e| format!("errors.storageAccess|{e}"))?;
        emit(
            &app,
            "storage",
            "progress.done",
            1,
            1,
            started.elapsed().as_secs(),
        );
        cloud::load()?.public()
    })
    .await
    .map_err(|e| format!("errors.operationFailed|{e}"))?
}
#[tauri::command]
fn rename_history(id: String, name: String) -> Result<HistoryEntry, String> {
    let _job = JobGuard::acquire("archive")?;
    let _lock = history_lock()?;
    rename_entry_at(&base()?, &id, &name)
}
#[tauri::command]
fn delete_history(id: String) -> Result<(), String> {
    let _job = JobGuard::acquire("archive")?;
    // Queued or running: the transcription would write into a deleted record.
    if queue::contains(&id) || saves::contains(&id) {
        return Err("errors.recordProcessing".into());
    }
    let _lock = history_lock()?;
    let root = base()?;
    delete_entries_at(&root, Some(&id))?;
    resume::remove(&root, &id);
    Ok(())
}
#[tauri::command]
fn clear_history() -> Result<(), String> {
    let _job = JobGuard::acquire("archive")?;
    if queue::is_busy() || saves::busy() {
        return Err("errors.operationBusy".into());
    }
    let _lock = history_lock()?;
    let root = base()?;
    delete_entries_at(&root, None)?;
    resume::remove_all(&root);
    Ok(())
}
/// Committed cloud chunks of an unfinished attempt: `{done,total,configuration}`
/// or null. Starting `transcribe` with that configuration skips them.
#[tauri::command]
fn unfinished_transcriptions() -> Result<Vec<resume::Unfinished>, String> {
    Ok(resume::unfinished(&base()?))
}
#[tauri::command]
fn cloud_resume_state(id: String) -> Result<Option<serde_json::Value>, String> {
    Ok(resume::resumable(&base()?, &id))
}
#[tauri::command]
async fn download_model(app: tauri::AppHandle, id: String) -> Result<(), String> {
    if cfg!(mobile) {
        return Err("errors.localUnavailableMobile".into());
    }
    let job = JobGuard::acquire("download")?;
    tauri::async_runtime::spawn_blocking(move || {
        let _job = job;
        let target = model_path(&id)?;
        let (_, file, total) = *MODELS
            .iter()
            .find(|(key, _, _)| *key == id)
            .ok_or("errors.localModelUnknown")?;
        if target.exists() {
            emit(&app, "download", "progress.done", total, total, 0);
            return Ok(());
        }
        let log = base()?.join("temp").join(format!("{id}-download.log"));
        if id == "nemotron-3.5" {
            let exe = bin("nemo-speech").ok_or("errors.nemotronMissing")?;
            let mut c = Command::new(exe);
            c.args(["pull", "nemotron-3.5"]);
            monitored(
                c,
                &app,
                "download",
                "progress.downloadNemotron",
                &log,
                total,
                None,
                true,
            )?;
            fs::write(target, "downloaded").map_err(|e| format!("errors.operationFailed|{e}"))?;
        } else {
            let partial = target.with_extension("part");
            let mut c = Command::new("curl");
            c.args(["-fsSL", "--retry", "3", "--continue-at", "-", "-o"])
                .arg(&partial)
                .arg(format!(
                    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{file}"
                ));
            monitored(
                c,
                &app,
                "download",
                "progress.downloadWhisper",
                &log,
                total,
                Some(&partial),
                false,
            )?;
            if fs::metadata(&partial)
                .map_err(|e| format!("errors.operationFailed|{e}"))?
                .len()
                != total
            {
                return Err("errors.modelSizeMismatch".into());
            }
            fs::rename(partial, target).map_err(|e| format!("errors.operationFailed|{e}"))?;
        }
        let _ = fs::remove_file(log);
        Ok(())
    })
    .await
    .map_err(|e| format!("errors.operationFailed|{e}"))?
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PartialText {
    text: String,
    record_id: Option<String>,
    operation_id: Option<String>,
}
fn partial(app: &tauri::AppHandle, text: &str) {
    if background::stale_thread() {
        return;
    }
    let (operation_id, record_id) = background::operation_partial("transcribe", text)
        .map_or((None, None), |(operation, record)| {
            (Some(operation), record)
        });
    let _ = app.emit(
        "partial-text",
        PartialText {
            text: text.to_owned(),
            record_id,
            operation_id,
        },
    );
}

fn stream_nemotron(
    app: &tauri::AppHandle,
    pcm: &Path,
    log: &Path,
    configuration: &RecognitionConfig,
) -> Result<String, String> {
    use tungstenite::{connect, stream::MaybeTlsStream, Error as WsError, Message};
    let exe = bin("nemo-speech").ok_or("errors.nemotronMissing")?;
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("errors.operationFailed|{e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("errors.operationFailed|{e}"))?
        .port();
    drop(listener);
    let mut server = Command::new(exe)
        .args([
            "serve",
            "--asr-model",
            "nemotron-3.5",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--no-ui",
        ])
        .stdout(Stdio::null())
        .stderr(fs::File::create(log).map_err(|e| format!("errors.operationFailed|{e}"))?)
        .spawn()
        .map_err(|e| format!("errors.operationFailed|{e}"))?;
    let result = (|| {
        let start = Instant::now();
        loop {
            background::check_current()?;
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            if server
                .try_wait()
                .map_err(|e| format!("errors.operationFailed|{e}"))?
                .is_some()
            {
                return Err(format!("errors.nemotronStart|{}", tail(log)));
            }
            if start.elapsed() > Duration::from_secs(120) {
                return Err("errors.nemotronTimeout".into());
            }
            emit(
                app,
                "transcribe",
                "progress.loadNemotron",
                0,
                0,
                start.elapsed().as_secs(),
            );
            thread::sleep(Duration::from_millis(400));
        }
        let (mut socket, _) = connect(format!(
            "ws://127.0.0.1:{port}/v1/audio/transcriptions/realtime"
        ))
        .map_err(|e| format!("errors.operationFailed|{e}"))?;
        if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
            stream
                .set_read_timeout(Some(Duration::from_millis(30)))
                .map_err(|e| format!("errors.operationFailed|{e}"))?;
        }
        socket
            .send(Message::Text(
                r#"{"type":"session.update","session":{"sample_rate":16000,"language":"auto"}}"#
                    .into(),
            ))
            .map_err(|e| format!("errors.operationFailed|{e}"))?;
        let total = fs::metadata(pcm)
            .map_err(|e| format!("errors.operationFailed|{e}"))?
            .len();
        let mut reader =
            BufReader::new(fs::File::open(pcm).map_err(|e| format!("errors.operationFailed|{e}"))?);
        let mut finals: Vec<String> = Vec::new();
        let mut pending = String::new();
        let finished = std::cell::Cell::new(false);
        let mut promoted = false;
        let mut on_event = |message: Message| -> Result<(), String> {
            if let Message::Text(text) = message {
                let value: serde_json::Value = serde_json::from_str(&text)
                    .map_err(|e| format!("errors.operationFailed|{e}"))?;
                match value["type"].as_str().unwrap_or("") {
                    "conversation.item.input_audio_transcription.delta" => {
                        pending.push_str(value["delta"].as_str().unwrap_or(""));
                        if !promoted && !pending.trim().is_empty() {
                            promoted = cloud::mark_working(configuration).is_ok();
                        }
                        partial(
                            app,
                            &format!(
                                "{}{}{}",
                                finals.join(" "),
                                if finals.is_empty() { "" } else { " " },
                                pending
                            ),
                        );
                    }
                    "conversation.item.input_audio_transcription.completed" => {
                        let text = value["transcript"].as_str().unwrap_or("").trim();
                        if !text.is_empty() {
                            finals.push(text.to_string());
                        }
                        pending.clear();
                        partial(app, &finals.join(" "));
                    }
                    "input_audio_buffer.committed" => {
                        finished.set(true);
                    }
                    "error" => {
                        return Err(value["error"]["message"]
                            .as_str()
                            .unwrap_or("errors.nemotronStream")
                            .to_string());
                    }
                    _ => {}
                }
            }
            Ok(())
        };
        let mut chunk = [0u8; 32_000];
        let mut sent = 0u64;
        let sending = Instant::now();
        loop {
            background::check_current()?;
            let n = reader
                .read(&mut chunk)
                .map_err(|e| format!("errors.operationFailed|{e}"))?;
            if n == 0 {
                break;
            }
            socket
                .send(Message::Binary(chunk[..n].to_vec().into()))
                .map_err(|e| format!("errors.operationFailed|{e}"))?;
            sent += n as u64;
            emit(
                app,
                "transcribe",
                "progress.streamRecognition",
                sent,
                total,
                sending.elapsed().as_secs(),
            );
            loop {
                match socket.read() {
                    Ok(message) => on_event(message)?,
                    Err(WsError::Io(e))
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        break
                    }
                    Err(e) => return Err(format!("errors.operationFailed|{e}")),
                }
            }
        }
        socket
            .send(Message::Text(
                r#"{"type":"input_audio_buffer.commit"}"#.into(),
            ))
            .map_err(|e| format!("errors.operationFailed|{e}"))?;
        let deadline = Instant::now();
        while !finished.get() && deadline.elapsed() < Duration::from_secs(180) {
            background::check_current()?;
            match socket.read() {
                Ok(message) => on_event(message)?,
                Err(WsError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => return Err(format!("errors.operationFailed|{e}")),
            }
            emit(
                app,
                "transcribe",
                "progress.finishRecognition",
                0,
                0,
                sending.elapsed().as_secs(),
            );
        }
        if !finished.get() {
            return Err("errors.nemotronIncomplete".into());
        }
        Ok(finals.join(" "))
    })();
    let _ = server.kill();
    let _ = server.wait();
    result
}

/// Chunk folders of a cloud run: `<record>-cloud-<timestamp>`.
fn is_cloud_scratch(name: &str) -> bool {
    name.rsplit_once("-cloud-").is_some_and(|(record, stamp)| {
        record.starts_with("hearing-")
            && !stamp.is_empty()
            && stamp.bytes().all(|byte| byte.is_ascii_digit())
    })
}
/// A process killed in the middle of a job never runs its own cleanup. Its
/// prepared audio pieces (hundreds of megabytes for a long recording) and
/// half-written archive copies are removed at a later start. Only files old
/// enough that no job can still own them are touched: a second window of the
/// app, or an activity recreated next to a running job, shares this folder.
/// Recordings, their journals and committed transcription progress are never
/// removed.
const SCRATCH_AGE: Duration = Duration::from_secs(13 * 60 * 60);
/// Scratch file stem of one run on a record.
fn scratch_stem(record: &str, operation: Option<&str>) -> String {
    match operation {
        Some(operation) => format!("{record}-{operation}"),
        None => record.to_owned(),
    }
}
fn remove_interrupted_scratch(root: &Path, now: SystemTime) {
    for entry in fs::read_dir(root.join("temp"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        // No job runs longer than twelve hours (`background::MAX_OPERATION`).
        let abandoned = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= SCRATCH_AGE);
        if !abandoned {
            continue;
        }
        if metadata.is_dir() && is_cloud_scratch(name) {
            let _ = fs::remove_dir_all(entry.path());
        } else if metadata.is_file()
            && name.starts_with("hearing-")
            && (name.contains("-compact-") || name.ends_with("-import.audio"))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}
/// Device-to-device transfer was removed from the app. Whatever an older
/// version left behind (partial incoming files can be large, saved pairings
/// hold tokens) is deleted; nothing reads these files any more.
fn remove_retired_transfer_files(root: &Path) {
    for entry in fs::read_dir(root.join("temp"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let retired = name.starts_with("transfer-")
            || name.starts_with("inbox-")
            || name == "lan-network-state.json"
            || name == "background-transfer-result.json";
        if retired && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
    if let Ok(config) = storage::config_dir() {
        for name in ["transfer.json", "transfer-local.json"] {
            let _ = fs::remove_file(config.join(name));
        }
    }
}
/// Text of the finished pieces; a silent piece contributes nothing.
fn join_parts(parts: &[String]) -> String {
    parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
/// The real requests behind `cloud_job`: OpenRouter, a cancellable pause and
/// halves written next to the piece.
struct CloudBackend<'a> {
    app: &'a tauri::AppHandle,
    settings: &'a cloud::Settings,
    configuration: &'a RecognitionConfig,
    promoted: &'a mut bool,
    /// The model's own output limit, when the catalog states one.
    output_limit: Option<u64>,
    /// Seconds of the pieces this run cuts.
    chunk_seconds: u32,
    index: u64,
    total: u64,
    start: Instant,
}
/// Length of a prepared piece in milliseconds.
fn piece_ms(audio: &Path) -> Option<u64> {
    audio::wav_seconds(audio)
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(|seconds| (seconds * 1000.0).round() as u64)
}
/// A piece is divided only while both halves keep enough context to be worth sending.
const SHORTEST_PIECE_SECONDS: u32 = 30;
impl cloud_job::Backend for CloudBackend<'_> {
    fn recognize(
        &mut self,
        audio: &Path,
        offset_ms: u64,
        live: &mut dyn FnMut(&str),
    ) -> Result<cloud::Recognized, String> {
        background::check_current()?;
        let seconds = audio::wav_seconds(audio).unwrap_or(f64::from(self.chunk_seconds));
        let budget = cloud::completion_budget(seconds, self.output_limit);
        cloud::transcribe(
            self.settings,
            self.configuration,
            audio,
            offset_ms,
            Some(budget),
            |text| {
                if !*self.promoted && !text.trim().is_empty() {
                    *self.promoted = cloud::mark_working(self.configuration).is_ok();
                }
                live(text);
                emit(
                    self.app,
                    "transcribe",
                    "progress.recognizeCloud",
                    self.index,
                    self.total,
                    self.start.elapsed().as_secs(),
                );
            },
        )
    }
    fn wait(&mut self, delay: Duration) -> Result<(), String> {
        let until = Instant::now() + delay;
        while Instant::now() < until {
            background::check_current()?;
            std::thread::sleep(Duration::from_millis(200));
        }
        background::check_current()
    }
    fn split(&mut self, audio: &Path) -> Result<Option<(PathBuf, PathBuf)>, String> {
        audio::split_wav(audio, SHORTEST_PIECE_SECONDS)
    }
    fn silent(&mut self, audio: &Path) -> bool {
        audio::wav_is_silent(audio)
    }
    fn duration_ms(&mut self, audio: &Path) -> Option<u64> {
        piece_ms(audio)
    }
    fn oversized(&mut self, audio: &Path) -> bool {
        // Longer than the user's own segment length: a long piece for a model
        // that tells speakers apart.
        audio::wav_seconds(audio)
            .is_some_and(|seconds| seconds > f64::from(self.settings.chunk_seconds) + 1.0)
    }
    fn stage(&mut self, stage: &'static str) {
        emit(
            self.app,
            "transcribe",
            stage,
            self.index,
            self.total,
            self.start.elapsed().as_secs(),
        );
    }
}
/// Transcribes one record to completion on the calling (worker) thread. The
/// caller holds the job lock for the whole run; `queue` runs one record at a
/// time, so two local engines are never active together.
pub(crate) fn run_transcription(
    app: &tauri::AppHandle,
    id: &str,
    configuration: Option<RecognitionConfig>,
    job: JobGuard,
) -> Result<String, String> {
    let app = app.clone();
    let id = id.to_owned();
    {
        let _job = job;
        let mut operation =
            background::OperationGuard::start(&app, &_job, "transcribe", Some(&id), true)?;
        let result = (|| {
            let settings = cloud::load()?;
            let entries = read_history()?;
            let index = entries
                .iter()
                .position(|e| e.id == id)
                .ok_or("errors.recordMissing")?;
            let mut configuration = configuration
                .or_else(|| entries[index].configuration.clone())
                .unwrap_or_else(|| {
                    if let Some(model) = &entries[index].model {
                        if let Some(id) = model.strip_prefix("openrouter/") {
                            return RecognitionConfig {
                                provider: "openrouter".into(),
                                model: id.into(),
                                mode: "streaming".into(),
                            };
                        }
                        return RecognitionConfig {
                            provider: "local".into(),
                            model: model.clone(),
                            mode: "local".into(),
                        };
                    }
                    settings.last_configuration.clone()
                });
            platform::validate_configuration(&configuration)?;
            let output_limit = cloud::normalize_configuration(&settings, &mut configuration)?;
            {
                let _lock = history_lock()?;
                update_configuration_at(&base()?, &id, configuration.clone())?;
            }
            let model = configuration.model.clone();
            let input = PathBuf::from(&entries[index].input_path);
            if !input.is_file() {
                return Err("errors.audioMissing".into());
            }
            if configuration.provider == "openrouter" {
                emit(&app, "transcribe", "progress.sendCloudAudio", 0, 0, 0);
                let start = Instant::now();
                let chunk_dir = base()?.join("temp").join(format!("{id}-cloud-{}", clock()));
                fs::create_dir_all(&chunk_dir).map_err(|_| "errors.audioPrepare")?;
                let result = (|| {
                    emit(&app, "transcribe", "progress.prepareAudio", 0, 0, 0);
                    let root = base()?;
                    let chunk_seconds = cloud::chunk_seconds_for(&settings, &configuration);
                    // Parts finished by an earlier attempt of this record,
                    // configuration and audio are kept; the rest of the audio is
                    // cut from where they end. `begin` may reset the record's
                    // resume file; a reaped run must not reset its retry's.
                    let mut progress = background::commit(|| {
                        resume::CloudProgress::begin(&root, &id, &configuration, &input)
                    })?;
                    let chunks = if progress.complete() {
                        Vec::new()
                    } else {
                        audio::prepare_cloud_chunks_from(
                            &input,
                            &chunk_dir,
                            chunk_seconds,
                            progress.resume_ms(),
                            |current, total| {
                                emit(
                                    &app,
                                    "transcribe",
                                    "progress.prepareAudio",
                                    current,
                                    total,
                                    start.elapsed().as_secs(),
                                )
                            },
                        )?
                    };
                    if chunks.is_empty() && progress.parts().is_empty() {
                        return Err("errors.audioEmpty".into());
                    }
                    progress.plan(chunk_seconds, chunks.len() as u64);
                    let mut parts = progress.parts().to_vec();
                    let done = parts.len();
                    let total = (done + chunks.len()) as u64;
                    if !parts.is_empty() {
                        partial(&app, &join_parts(&parts));
                        emit(
                            &app,
                            "transcribe",
                            "progress.recognizedChunks",
                            parts.len() as u64,
                            total,
                            start.elapsed().as_secs(),
                        );
                    }
                    let mut promoted = false;
                    let mut offset_ms = progress.resume_ms();
                    for (number, chunk) in chunks.iter().enumerate() {
                        let index = done + number;
                        background::check_current()?;
                        emit(
                            &app,
                            "transcribe",
                            "progress.sendCloudChunk",
                            index as u64,
                            total,
                            start.elapsed().as_secs(),
                        );
                        let prior = join_parts(&parts);
                        let length_ms = piece_ms(chunk).unwrap_or(u64::from(chunk_seconds) * 1000);
                        let mut backend = CloudBackend {
                            app: &app,
                            settings: &settings,
                            configuration: &configuration,
                            promoted: &mut promoted,
                            output_limit,
                            chunk_seconds,
                            index: index as u64,
                            total,
                            start,
                        };
                        let outcome =
                            cloud_job::recognize(&mut backend, chunk, offset_ms, &mut |text| {
                                partial(
                                    &app,
                                    &format!(
                                        "{}{}{}",
                                        prior,
                                        if prior.is_empty() || text.is_empty() {
                                            ""
                                        } else {
                                            "\n"
                                        },
                                        text
                                    ),
                                );
                            })?;
                        offset_ms += length_ms;
                        // Paid work is durable before the next request starts.
                        background::commit(|| {
                            progress.commit(
                                &root,
                                outcome.text.clone(),
                                outcome.incomplete,
                                offset_ms,
                                outcome.phrases.clone(),
                            )
                        })?;
                        parts.push(outcome.text);
                        cloud_job::verdict(&parts, progress.incomplete(), false)?;
                        emit(
                            &app,
                            "transcribe",
                            "progress.recognizedChunks",
                            (index + 1) as u64,
                            total,
                            start.elapsed().as_secs(),
                        );
                    }
                    cloud_job::verdict(&parts, progress.incomplete(), true)?;
                    Ok::<(String, Vec<[u64; 2]>, Vec<phrases::Phrase>), String>((
                        join_parts(&parts),
                        cloud_job::passages(progress.incomplete(), progress.ends_ms()),
                        progress.phrases(),
                    ))
                })();
                let _ = fs::remove_dir_all(chunk_dir);
                // Nothing was recognised and repeating the same requests cannot
                // change that: the next attempt (another model) starts clean
                // instead of failing at once on the stored empty parts.
                if matches!(&result, Err(error) if error == "errors.emptyTranscript" || error == "errors.cloudNoText")
                {
                    let _ = background::commit(|| {
                        resume::remove(&base()?, &id);
                        Ok(())
                    });
                }
                let (text, passages, phrases) = result?;
                cloud::mark_working(&configuration)?;
                background::check_current()?;
                background::commit(|| {
                    let _lock = history_lock()?;
                    let root = base()?;
                    records::save_timed_transcript_at(
                        &root,
                        &id,
                        format!("openrouter/{}", configuration.model),
                        &text,
                        &phrases,
                    )?;
                    resume::remove(&root, &id);
                    if !passages.is_empty() {
                        // Stored with the record: the hint reaches the user even
                        // if the interface was not alive when the run ended.
                        let _ = records::set_incomplete_ranges_at(&root, &id, passages);
                    }
                    Ok(())
                })?;
                emit(
                    &app,
                    "transcribe",
                    "progress.done",
                    1,
                    1,
                    start.elapsed().as_secs(),
                );
                return Ok(text);
            }
            if !model_path(&model)?.exists() {
                return Err("errors.modelDownloadRequired".into());
            }
            let ffmpeg = bin("ffmpeg").ok_or("errors.ffmpegMissing")?;
            let temp = base()?.join("temp");
            // Named per run: a reaped run that is still exiting and its retry
            // never write, read or delete each other's files.
            let stem = scratch_stem(&id, background::current_operation_id().as_deref());
            let wav = temp.join(format!(
                "{stem}.{}",
                if model == "nemotron-3.5" {
                    "pcm"
                } else {
                    "wav"
                }
            ));
            let log = temp.join(format!("{stem}.log"));
            let prefix = temp.join(format!("{stem}-result"));
            let result = (|| {
                emit(&app, "transcribe", "progress.prepareAudio", 0, 0, 0);
                let mut c = Command::new(ffmpeg);
                c.args(["-y", "-v", "error", "-i"]).arg(&input).args([
                    "-ar",
                    "16000",
                    "-ac",
                    "1",
                    "-c:a",
                    "pcm_s16le",
                ]);
                if model == "nemotron-3.5" {
                    c.args(["-f", "s16le"]);
                }
                c.arg(&wav);
                let duration = audio_duration(&input).unwrap_or(0.0);
                let estimated = (duration * 32_000.0) as u64;
                monitored(
                    c,
                    &app,
                    "transcribe",
                    "progress.prepareAudio",
                    &log,
                    estimated,
                    Some(&wav),
                    false,
                )?;
                emit(&app, "transcribe", "progress.loadModel", 0, 0, 0);
                let text = if model == "nemotron-3.5" {
                    stream_nemotron(&app, &wav, &log, &configuration)?
                } else {
                    let exe = bin("whisper-cli").ok_or("errors.whisperMissing")?;
                    let mut c = Command::new(exe);
                    c.arg("-m")
                        .arg(model_path(&model)?)
                        .arg("-f")
                        .arg(&wav)
                        .arg("-otxt")
                        .arg("-of")
                        .arg(&prefix)
                        .arg("-pp");
                    let live = temp.join(format!("{stem}-live.log"));
                    let run_result = monitored_whisper(c, &app, &log, &live, &configuration);
                    let _ = fs::remove_file(live);
                    run_result?;
                    let output = prefix.with_extension("txt");
                    let text = fs::read_to_string(&output)
                        .map_err(|e| format!("errors.transcriptRead|{e}"))?;
                    let _ = fs::remove_file(output);
                    text
                };
                if text.trim().is_empty() {
                    return Err("errors.emptyTranscript".into());
                }
                cloud::mark_working(&configuration)?;
                background::check_current()?;
                save_transcript(&id, model, text.trim())?;
                emit(&app, "transcribe", "progress.done", 1, 1, 0);
                Ok(text.trim().to_string())
            })();
            let _ = fs::remove_file(wav);
            let _ = fs::remove_file(log);
            result
        })();
        operation.finish(&result);
        result
    }
}
#[tauri::command]
fn save_text(path: String, content: String) -> Result<(), String> {
    if !path.to_lowercase().ends_with(".txt") {
        return Err("errors.exportExtension".into());
    }
    fs::write(path, content).map_err(|e| format!("errors.operationFailed|{e}"))
}
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    crashlog::install();
    let builder = tauri::Builder::default();
    // Must be first: a second launch (Windows/Linux deep link) forwards its URL here.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }));
    let builder = builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(tauri_plugin_recording::init());
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init());
    builder
        .setup(|app| {
            storage::initialize(app.handle()).map_err(std::io::Error::other)?;
            #[cfg(target_os = "macos")]
            restart::install_menu(app.handle())?;
            if let Ok(root) = base() {
                // Android may recreate the activity inside a living process:
                // a job that is running owns its scratch files.
                if !JOB_ACTIVE.load(Ordering::Acquire) {
                    remove_interrupted_scratch(&root, SystemTime::now());
                }
                remove_retired_transfer_files(&root);
                queue::start(app.handle());
                app.asset_protocol_scope()
                    .allow_directory(root.join("input"), false)?;
            }
            org::install(app.handle());
            if let Ok(root) = base() {
                saves::resume(app.handle(), &root.join("temp"));
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            restart::restart_application,
            recording::start_audio_recording,
            platform::take_shared_audio,
            platform::release_shared_audio,
            recording::append_audio_recording,
            recording::stop_audio_recording,
            saves::recording_saves,
            saves::acknowledge_local_save,
            recording::recover_audio_recordings,
            recording::cancel_audio_recording,
            recording::discard_audio_recording,
            recording::audio_recording_level,
            recording::request_microphone_permission,
            platform::get_runtime_platform,
            platform::prepare_audio_playback,
            platform::share_audio,
            platform::save_audio,
            platform::share_text,
            platform::prepare_native_playback,
            platform::native_playback_state,
            platform::play_native_playback,
            platform::pause_native_playback,
            platform::seek_native_playback,
            platform::release_native_playback,
            platform::pick_audio_file,
            platform::export_text,
            platform::get_latest_android_release,
            cloud::get_settings,
            cloud::save_settings,
            cloud::list_openrouter_models,
            postprocess::list_postprocess_rules,
            postprocess::save_postprocess_rule,
            postprocess::delete_postprocess_rule,
            postprocess::list_text_models,
            postprocess::apply_postprocess,
            runtime_status,
            model_status,
            list_history,
            import_audio,
            recording::recording_activity_snapshot,
            recording::pause_audio_recording,
            recording::resume_audio_recording,
            recording::open_android_battery_settings,
            background::operation_activity_snapshot,
            background::cancel_background_operation,
            background::busy_activity,
            background::acknowledge_operation,
            cloud_resume_state,
            unfinished_transcriptions,
            recording::import_quick_recordings,
            recording::list_loose_recordings,
            recording::adopt_loose_recording,
            platform::export_loose_recording,
            recording::recording_quick_control,
            update_record_configuration,
            set_storage_parent,
            get_history,
            rename_history,
            delete_history,
            clear_history,
            download_model,
            queue::enqueue_transcription,
            queue::transcription_queue,
            queue::cancel_transcription,
            save_text,
            org::commands::org_state,
            org::commands::org_connect_start,
            org::commands::org_connect_cancel,
            org::commands::org_disconnect,
            org::commands::org_refresh_connection,
            org::commands::org_set_destination,
            org::commands::org_set_retention,
            org::commands::org_clear_cache,
            org::commands::org_projects,
            org::commands::org_library,
            org::commands::org_sync,
            org::commands::org_recording,
            org::commands::org_retry_recording,
            org::commands::org_enqueue_record,
            org::commands::org_retry_upload,
            org::commands::org_wake,
            org::commands::org_cancel_upload,
            org::commands::org_keep_local,
            org::commands::org_audio,
            org::commands::org_cache_audio,
            org::commands::org_prepare_native_playback
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_removes_what_the_retired_device_transfer_left_behind() {
        let root = std::env::temp_dir().join(format!("hearfolio-retired-{}", uuid::Uuid::new_v4()));
        let temp = root.join("temp");
        fs::create_dir_all(&temp).unwrap();
        let retired = [
            "transfer-6f2c1c1e-5a0b-4f58-9f0e-2f4d5a3b1c7d.part",
            "transfer-parts-abc.part",
            "transfer-parts-abc.json",
            "transfer-active.json",
            "inbox-native.json",
            "lan-network-state.json",
            "background-transfer-result.json",
        ];
        let kept = ["hearing-1-compact-run.flac", "operation-control-1.json"];
        for name in retired.iter().chain(&kept) {
            fs::write(temp.join(name), b"x").unwrap();
        }
        remove_retired_transfer_files(&root);
        for name in retired {
            assert!(!temp.join(name).exists(), "{name}");
        }
        for name in kept {
            assert!(temp.join(name).exists(), "{name}");
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn startup_removes_only_the_scratch_of_an_interrupted_job() {
        let root = std::env::temp_dir().join(format!("hearfolio-scratch-{}", uuid::Uuid::new_v4()));
        let temp = root.join("temp");
        fs::create_dir_all(temp.join("hearing-recording-17-cloud-1731400000000")).unwrap();
        fs::write(
            temp.join("hearing-recording-17-cloud-1731400000000/chunk-000000.wav"),
            b"pcm",
        )
        .unwrap();
        fs::create_dir_all(temp.join("someone-elses-cloud-1")).unwrap();
        let scratch = [
            "hearing-recording-17-compact-1731400000000.m4a",
            "hearing-1731400000000-import.audio",
        ];
        let kept = [
            // Captured audio, its journal and paid transcription progress.
            "hearfolio-recording-17.wav",
            "hearfolio-recording-17.wav.state.json",
            "hearing-recording-17-cloud-progress.json",
            "operation-control-1.json",
            "notes-compact-1.m4a",
        ];
        for name in scratch.iter().chain(&kept) {
            fs::write(temp.join(name), b"data").unwrap();
        }
        // Fresh files may belong to a job in another window of the app.
        remove_interrupted_scratch(&root, SystemTime::now());
        assert!(temp
            .join("hearing-recording-17-cloud-1731400000000")
            .is_dir());
        for name in scratch {
            assert!(temp.join(name).exists(), "{name}");
        }
        remove_interrupted_scratch(&root, SystemTime::now() + Duration::from_secs(14 * 60 * 60));
        assert!(!temp
            .join("hearing-recording-17-cloud-1731400000000")
            .exists());
        assert!(temp.join("someone-elses-cloud-1").is_dir());
        for name in scratch {
            assert!(!temp.join(name).exists(), "{name}");
        }
        for name in kept {
            assert!(temp.join(name).exists(), "{name}");
        }
        assert!(!is_cloud_scratch("hearing-1-cloud-progress.json"));
        assert!(!is_cloud_scratch("hearing-1-cloud-"));
        // Finished pieces are joined without leaving holes for silent ones.
        assert_eq!(
            join_parts(&["one".into(), String::new(), " two \n".into()]),
            "one\ntwo"
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod supervised_process_tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn a_stopped_operation_kills_its_child_process_and_runs_never_share_scratch() {
        let _serial = JOB_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = std::env::temp_dir().join(format!(
            "hearfolio-supervised-{}.json",
            uuid::Uuid::new_v4()
        ));
        // Outside an operation (a model download) the child just runs.
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        assert!(child_exit(&mut child).unwrap().is_none());
        let job = JobGuard::acquire("transcribe").unwrap();
        let mut operation = background::OperationGuard::register(
            None,
            state.clone(),
            Some(job.token()),
            "transcribe",
            Some("hearing-1"),
        )
        .unwrap();
        let id = background::current_operation_id().unwrap();
        assert!(child_exit(&mut child).unwrap().is_none());
        assert!(background::request_stop(&id).unwrap());
        assert_eq!(
            child_exit(&mut child).unwrap_err(),
            "errors.operationCancelled"
        );
        // Killed and reaped: no whisper/ffmpeg outlives its run.
        assert!(child.try_wait().unwrap().is_some());
        let stem = scratch_stem("hearing-1", Some(&id));
        assert_ne!(stem, scratch_stem("hearing-1", Some("another-run")));
        assert!(stem.starts_with("hearing-1-"));
        assert_eq!(scratch_stem("hearing-1", None), "hearing-1");
        operation.finish::<()>(&Err("errors.operationCancelled".into()));
        drop(job);
        let _ = fs::remove_file(state);
    }
}

#[cfg(test)]
mod job_lock_tests {
    use super::*;
    #[test]
    fn a_recording_and_a_transcription_never_wait_for_each_other() {
        let _serial = JOB_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let transcription = JobGuard::acquire("transcribe").unwrap();
        // A new recording starts, and its audio is archived, while a record is transcribed.
        let recording = RecordingGuard::acquire().expect("recording beside a transcription");
        assert!(recording_active());
        assert!(RecordingGuard::acquire().is_err());
        let import = JobGuard::acquire("import").expect("import beside a transcription");
        // Long jobs still exclude everything they would break.
        for kind in [
            "download",
            "storage",
            "restart",
            "postprocess",
            "transcribe",
        ] {
            assert!(JobGuard::acquire(kind).is_err(), "{kind}");
        }
        drop(import);
        drop(transcription);
        // With only a recording running, the next transcription may start but a download may not.
        assert!(JobGuard::acquire("download").is_err());
        let next = JobGuard::acquire("transcribe").expect("transcription beside a recording");
        drop(next);
        drop(recording);
        assert!(!recording_active());
        let download = JobGuard::acquire("download").unwrap();
        assert!(RecordingGuard::acquire().is_err());
        assert!(JobGuard::acquire("import").is_err());
        drop(download);
        assert!(job_holder().is_none());
    }
}
