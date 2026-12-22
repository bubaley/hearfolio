//! A closed WAV belongs to the archive worker, never to the WebView. The source
//! plus its small journal survive process death. Only a committed archive entry
//! can retire the source. Every retry keeps the original destination.
use crate::{cloud::RecognitionConfig, org::Destination, recording};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};
use tauri::{AppHandle, Emitter};

#[derive(Clone, Serialize, Deserialize)]
struct Intent {
    name: String,
    configuration: RecognitionConfig,
    destination: Option<Destination>,
    client_id: String,
    created_at: u64,
    warning: Option<String>,
}

#[derive(Clone)]
struct Save {
    path: PathBuf,
    id: String,
    intent: Intent,
}

#[derive(Default)]
struct Queue {
    // Includes the running item until the archive (and any upload handoff) commits.
    items: VecDeque<Save>,
    preparing: HashSet<String>,
    failed: HashSet<String>,
    revision: u64,
    recent: VecDeque<Completion>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Completion {
    id: String,
    revision: u64,
    error: Option<String>,
    local_only: bool,
}

#[derive(Serialize)]
pub struct Snapshot {
    revision: u64,
    pending: Vec<String>,
    recent: VecDeque<Completion>,
}

impl Queue {
    fn contains(&self, id: &str) -> bool {
        self.preparing.contains(id) || self.items.iter().any(|job| job.id == id)
    }
    fn reserve(&mut self, id: &str) -> bool {
        !self.contains(id) && !self.failed.contains(id) && self.preparing.insert(id.to_owned())
    }
    fn push(&mut self, job: Save) -> bool {
        self.preparing.remove(&job.id);
        let start = self.items.is_empty();
        self.items.push_back(job);
        self.revision += 1;
        start
    }
    fn finish(&mut self, result: Result<(), String>, local_only: bool) {
        let job = self.items.pop_front().expect("single save worker");
        if result.is_err() {
            self.failed.insert(job.id.clone());
        }
        self.report(job.id, result.err().or(job.intent.warning), local_only);
    }
    fn report(&mut self, id: String, error: Option<String>, local_only: bool) {
        self.revision += 1;
        self.recent.push_back(Completion {
            id,
            revision: self.revision,
            error,
            local_only,
        });
        if self.recent.len() > 20 {
            self.recent.pop_front();
        }
    }
}

static QUEUE: LazyLock<Mutex<Queue>> = LazyLock::new(Default::default);
fn queue() -> MutexGuard<'static, Queue> {
    QUEUE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[tauri::command]
pub fn recording_saves() -> Snapshot {
    let q = queue();
    Snapshot {
        revision: q.revision,
        pending: q.items.iter().map(|job| job.id.clone()).collect(),
        recent: q.recent.clone(),
    }
}

pub fn busy() -> bool {
    let q = queue();
    !q.preparing.is_empty() || !q.items.is_empty()
}
pub fn contains(id: &str) -> bool {
    queue().contains(id)
}

fn journal(path: &Path) -> PathBuf {
    path.with_extension("save.json")
}

fn read_intent(path: &Path) -> Option<Intent> {
    serde_json::from_slice(&fs::read(journal(path)).ok()?).ok()
}

// This marker never means "ready". A process can die between a notification
// stop and the first Rust poll. Never look up a different account at recovery.
pub fn remember_destination(path: &Path) -> Result<(), String> {
    if let Some(target) = crate::org::read_settings()?.destination {
        crate::org::write_private_json(&path.with_extension("destination.json"), &target)?;
    }
    Ok(())
}

fn destination(path: &Path) -> Option<Destination> {
    serde_json::from_slice(&fs::read(path.with_extension("destination.json")).ok()?).ok()
}

pub fn forget_source(path: &Path) {
    let _ = fs::remove_file(path.with_extension("destination.json"));
    let _ = fs::remove_file(path.with_extension("failed.json"));
}

fn retry_intent(path: &Path, name: String) -> Result<Intent, String> {
    let bytes = fs::read(path.with_extension("failed.json")).map_err(|_| "errors.recordingStop")?;
    let mut intent: Intent = serde_json::from_slice(&bytes).map_err(|_| "errors.recordingStop")?;
    intent.name = name;
    Ok(intent)
}

pub fn enqueue(
    app: &AppHandle,
    path: &Path,
    name: Option<String>,
    configuration: Option<RecognitionConfig>,
    use_destination: bool,
    warning: Option<&str>,
) -> Result<(), String> {
    let id = recording::source_id(path).ok_or("errors.recordingUnavailable")?;
    if already_seen(&id) || !path.is_file() || path.with_extension("failed.json").exists() {
        return Ok(());
    }
    let intent = read_intent(path).unwrap_or_else(|| Intent {
        name: name.unwrap_or_else(|| recording::recording_name(path)),
        configuration: configuration
            .unwrap_or_else(|| crate::cloud::load().unwrap_or_default().last_configuration),
        destination: if use_destination {
            destination(path)
        } else {
            None
        },
        client_id: uuid::Uuid::new_v4().to_string(),
        created_at: crate::clock(),
        warning: warning.map(str::to_owned),
    });
    schedule(
        app,
        Save {
            path: path.to_owned(),
            id,
            intent,
        },
        false,
    )
}

fn already_seen(id: &str) -> bool {
    let q = queue();
    q.contains(id) || q.failed.contains(id)
}

pub fn retry(app: &AppHandle, path: &Path, name: String) -> Result<(), String> {
    let id = recording::source_id(path).ok_or("errors.recordingUnavailable")?;
    queue().failed.remove(&id);
    // Only an explicit retry can reactivate a failed intent. Unidentified
    // loose files are recovered locally, regardless of today's destination.
    if path.with_extension("failed.json").exists() {
        let intent = retry_intent(path, name)?;
        recording::register_closed(path)?;
        return schedule(
            app,
            Save {
                path: path.into(),
                id,
                intent,
            },
            false,
        );
    }
    recording::queue_closed(app, path, Some(name), None, false, None)
}

fn schedule(app: &AppHandle, job: Save, archived: bool) -> Result<(), String> {
    // Serialize ownership with archive moves and restart.
    let jobs = crate::job_owner();
    if jobs
        .heavy
        .as_ref()
        .is_some_and(|job| matches!(job.kind, "storage" | "restart"))
    {
        return Err("errors.operationBusy".into());
    }
    let mut q = queue();
    if (!archived && !job.path.is_file()) || !q.reserve(&job.id) {
        return Ok(());
    }
    drop(q);
    drop(jobs);
    // Do not block a live recorder or a synchronous UI snapshot on fsync.
    if !archived && crate::org::write_private_json(&journal(&job.path), &job.intent).is_err() {
        // A full disk must not prevent a best effort save. Archive will list
        // the original if this process dies before committing the history.
        crate::crashlog::note("recording: could not persist save intent");
    } else if !archived {
        let _ = fs::remove_file(job.path.with_extension("failed.json"));
    }
    let start = queue().push(job);
    let _ = app.emit("recording-saves-changed", ());
    if start {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || run(app));
    }
    Ok(())
}

fn run(app: AppHandle) {
    loop {
        let job = queue().items.front().cloned().expect("nonempty save queue");
        // An unconfirmed (e.g. crashed desktop) capture is never uploaded.
        let mut local_only = job.intent.destination.is_none() && destination(&job.path).is_some();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if job.path.is_file() {
                crate::import_audio_with_id(
                    &app,
                    job.path.to_string_lossy().into_owned(),
                    Some(job.intent.name.clone()),
                    job.intent.configuration.clone(),
                    Some(job.id.clone()),
                    Some(job.intent.created_at),
                )?;
            } else if !crate::read_history()?
                .iter()
                .any(|entry| entry.id == job.id && Path::new(&entry.input_path).is_file())
            {
                return Err("errors.audioRead".into());
            }
            if let Some(target) = job.intent.destination.clone() {
                local_only = crate::org::commands::enqueue_capture(
                    job.id.clone(),
                    target,
                    &job.intent.client_id,
                )
                .is_err();
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err("errors.recordingStop".into()));
        // A real error leaves the original for explicit retry/export. Polling
        // must never keep kicking a failed encoder or a full disk.
        local_only &= result.is_ok();
        settle_journal(&job, result.is_ok(), local_only);
        let done = {
            let mut q = queue();
            q.finish(result, local_only);
            q.items.is_empty()
        };
        let _ = app.emit("recording-saves-changed", ());
        if done {
            return;
        }
    }
}

fn settle_journal(job: &Save, saved: bool, local_only: bool) {
    // A .save.json holds the Android foreground service open. Retire it
    // atomically even on a full disk. Failed jobs require explicit action.
    let file = journal(&job.path);
    if !saved || local_only {
        let target = job
            .path
            .with_extension(if saved { "local.json" } else { "failed.json" });
        if fs::rename(&file, &target).is_err() {
            let _ = crate::org::write_private_json(&target, &job.intent);
        }
    } else {
        let _ = fs::remove_file(file);
    }
    if saved {
        forget_source(&job.path);
    }
}

#[tauri::command]
pub fn acknowledge_local_save(id: String) -> Result<(), String> {
    let suffix = id
        .strip_prefix("hearing-recording-")
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("errors.recordMissing")?;
    let file = crate::base()?
        .join("temp")
        .join(format!("hearfolio-recording-{suffix}.local.json"));
    let _ = fs::remove_file(file);
    Ok(())
}

// Only closed recordings have journals. Never infer ownership of a live WAV
// from a directory scan, nor trust an absolute path from a journal.
pub fn resume(app: &AppHandle, directory: &Path) {
    let mut paths = Vec::new();
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        let local = path.to_string_lossy().ends_with(".local.json");
        if !local && !path.to_string_lossy().ends_with(".save.json") {
            continue;
        }
        let source = path.with_extension("").with_extension("wav");
        let Some(id) = recording::native_recording_id(&source) else {
            continue;
        };
        if local {
            if let Ok(history) = crate::read_history() {
                if history.iter().any(|entry| entry.id == id) {
                    queue().report(id, None, true);
                } else {
                    let _ = fs::remove_file(path);
                }
            }
            continue;
        }
        if !source.exists() {
            // The archive committed and removed the WAV, but the process may
            // have exited before the organization upload was committed.
            if contains(&id) {
                continue;
            }
            if let Some(intent) = read_intent(&source).filter(|intent| intent.destination.is_some())
            {
                let Ok(history) = crate::read_history() else {
                    continue;
                };
                if history.iter().any(|entry| entry.id == id) {
                    let _ = schedule(
                        app,
                        Save {
                            path: source,
                            id,
                            intent,
                        },
                        true,
                    );
                    continue;
                }
            }
            let _ = fs::remove_file(path);
        } else if source.symlink_metadata().is_ok_and(|m| m.is_file()) {
            paths.push(source);
        }
    }
    paths.sort();
    for path in paths {
        if let Ok(path) = path.canonicalize() {
            let _ = recording::queue_closed(app, &path, None, None, false, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str) -> Save {
        Save {
            path: PathBuf::from(format!("temp/hearfolio-recording-{id}.wav")),
            id: format!("hearing-recording-{id}"),
            intent: Intent {
                name: "test.wav".into(),
                configuration: RecognitionConfig::default(),
                destination: None,
                client_id: uuid::Uuid::new_v4().to_string(),
                created_at: 123,
                warning: None,
            },
        }
    }

    #[test]
    fn stop_poll_and_journal_share_one_worker_and_one_receipt_per_recording() {
        let mut state = Queue::default();
        let a = job("11");
        let b = job("12");
        assert!(state.reserve(&a.id));
        assert!(!state.reserve(&a.id));
        assert!(state.push(a.clone()));
        assert!(!state.reserve(&a.id));
        assert!(state.reserve(&b.id));
        assert!(!state.push(b.clone()));
        state.finish(Err("errors.audioRead".into()), false);
        assert!(state.contains(&b.id));
        assert!(!state.reserve(&a.id), "poll must not retry a real failure");
        state.finish(Ok(()), false);
        assert_eq!(state.recent.len(), 2);
        assert_eq!(state.recent[0].error.as_deref(), Some("errors.audioRead"));
        assert_eq!(state.recent[1].id, b.id);
        state.failed.remove(&a.id);
        assert!(state.reserve(&a.id));
        assert!(state.push(a), "explicit retry starts a new worker");
    }

    #[test]
    fn journal_keeps_original_upload_identity_and_destination_after_restart() {
        let directory = std::env::temp_dir().join(format!("hf-save-{}", uuid::Uuid::new_v4()));
        let mut save = job("23");
        save.path = directory.join(&save.path);
        save.intent.destination = Some(Destination {
            connection_id: "connection".into(),
            organization_id: "organization".into(),
            project_id: Some("project".into()),
            visibility: "personal".into(),
        });
        let file = journal(&save.path);
        crate::org::write_private_json(&file, &save.intent).unwrap();
        assert_eq!(file.with_extension("").with_extension("wav"), save.path);
        let recovered = read_intent(&save.path).unwrap();
        assert_eq!(recovered.destination, save.intent.destination);
        assert_eq!(recovered.client_id, save.intent.client_id);
        assert_eq!(recovered.created_at, save.intent.created_at);
        assert_eq!(recovered.configuration, save.intent.configuration);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn failed_import_retries_the_captured_destination_without_a_live_service_marker() {
        let directory = std::env::temp_dir().join(format!("hf-save-{}", uuid::Uuid::new_v4()));
        let mut save = job("24");
        save.path = directory.join(&save.path);
        let target = Destination {
            connection_id: "original".into(),
            organization_id: "team".into(),
            project_id: Some("project".into()),
            visibility: "personal".into(),
        };
        crate::org::write_private_json(&save.path.with_extension("destination.json"), &target)
            .unwrap();
        assert!(read_intent(&save.path).is_none());
        save.intent.destination = destination(&save.path);
        assert_eq!(save.intent.destination, Some(target));
        fs::write(&save.path, b"preserve").unwrap();
        crate::org::write_private_json(&journal(&save.path), &save.intent).unwrap();
        settle_journal(&save, false, false);
        assert!(!journal(&save.path).exists());
        assert_eq!(fs::read(&save.path).unwrap(), b"preserve");
        let retry = retry_intent(&save.path, "retry.wav".into()).unwrap();
        assert_eq!(retry.client_id, save.intent.client_id);
        assert_eq!(retry.destination, save.intent.destination);
        assert_eq!(retry.name, "retry.wav");
        forget_source(&save.path);
        assert!(!save.path.with_extension("failed.json").exists());
        assert!(destination(&save.path).is_none());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn upload_handoff_failure_leaves_a_receipt_not_an_automatic_resend() {
        let directory = std::env::temp_dir().join(format!("hf-save-{}", uuid::Uuid::new_v4()));
        let mut save = job("25");
        save.path = directory.join(&save.path);
        crate::org::write_private_json(&journal(&save.path), &save.intent).unwrap();
        settle_journal(&save, true, true);
        assert!(!journal(&save.path).exists());
        assert!(save.path.with_extension("local.json").exists());
        assert!(!save.path.with_extension("failed.json").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_save_blocks_migration_and_restart_but_never_the_next_capture() {
        let _serial = crate::JOB_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let save = job("771991");
        assert!(queue().reserve(&save.id));
        let recording = crate::RecordingGuard::acquire().unwrap();
        assert!(crate::RecordingGuard::acquire().is_err());
        drop(recording);
        assert!(crate::JobGuard::acquire("storage").is_err());
        assert!(crate::JobGuard::acquire("restart").is_err());
        queue().preparing.remove(&save.id);
        assert!(crate::JobGuard::acquire("storage").is_ok());
    }
}
