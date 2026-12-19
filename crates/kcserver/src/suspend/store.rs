//
// store.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! The on-disk suspend store. See `doc/suspend-store.md`.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use kallichore_api::models;
use serde::{Deserialize, Serialize};

const STORE_VERSION: u32 = 1;
const LOCK_HEARTBEAT: Duration = Duration::from_secs(10);
const LOCK_STALE_SECS: i64 = 60;
const ORPHAN_DIR_SECS: u64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordState {
    Suspending,
    Suspended,
    Resuming,
}

/// `session.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub version: u32,
    pub session_id: String,
    pub state: RecordState,
    pub reason: models::SuspendReason,
    pub workspace_id: Option<String>,
    pub instance_id: Option<String>,
    pub client_metadata: Option<serde_json::Value>,
    pub launch: models::NewSession,
    pub language: String,
    pub display_name: String,
    pub session_mode: models::SessionMode,
    pub notebook_uri: Option<String>,
    pub input_prompt: String,
    pub continuation_prompt: String,
    pub kernel_info: serde_json::Value,
    pub created: DateTime<Utc>,
    pub last_used: DateTime<Utc>,
    pub suspended_at: Option<DateTime<Utc>>,
    pub kernel_dir: String,
    /// While a restoring session is suspended again: the generation it is restoring from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_kernel_dir: Option<String>,
    pub disk_bytes: u64,
    pub memory_bytes_at_suspend: Option<u64>,
    pub object_count: u64,
    pub skipped: Vec<models::SkippedObject>,
    pub resume_attempts: u32,
    pub last_error: Option<String>,
    pub restore: Option<models::RestoreProgress>,
    /// Fields this version does not know about, preserved on rewrite.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl SessionRecord {
    pub fn suspend_info(&self) -> models::SuspendInfo {
        models::SuspendInfo {
            reason: self.reason,
            suspended_at: self.suspended_at,
            last_used: Some(self.last_used),
            disk_bytes: Some(self.disk_bytes as i64),
            memory_bytes_at_suspend: self.memory_bytes_at_suspend.map(|b| b as i64),
            object_count: Some(self.object_count as i64),
            skipped: Some(self.skipped.clone()),
            resume_attempts: Some(self.resume_attempts as i32),
            last_error: self.last_error.clone(),
            progress: None,
            state: Some(match self.state {
                RecordState::Suspending => models::SuspendInfoState::Suspending,
                RecordState::Suspended => models::SuspendInfoState::Suspended,
                RecordState::Resuming => models::SuspendInfoState::Resuming,
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LockFile {
    server_id: String,
    pid: u32,
    host: String,
    acquired: DateTime<Utc>,
    heartbeat: DateTime<Utc>,
}

#[derive(Debug)]
pub enum StoreError {
    InvalidId(String),
    InUse { pid: u32, host: String },
    NotFound(String),
    TooNew(u32),
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::InvalidId(id) => {
                write!(f, "session ID '{}' cannot be used in the suspend store", id)
            }
            StoreError::InUse { pid, host } => write!(
                f,
                "session is in use by another supervisor (pid {} on {})",
                pid, host
            ),
            StoreError::NotFound(id) => write!(f, "no suspended session '{}'", id),
            StoreError::TooNew(v) => write!(
                f,
                "suspend store record version {} is newer than this supervisor supports",
                v
            ),
            StoreError::Io(e) => e.fmt(f),
            StoreError::Json(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        StoreError::Json(e)
    }
}

pub struct SuspendStore {
    root: PathBuf,
    server_id: String,
    host: String,
    pub instance_id: Option<String>,
    max_bytes: AtomicU64,
    /// Heartbeat tasks for the locks this supervisor holds.
    held: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    /// Serializes read-modify-write of records within this process.
    records: Mutex<()>,
}

impl SuspendStore {
    /// Open (creating if needed) the store at `root` and clean up after
    /// supervisors that died.
    pub fn open(
        root: PathBuf,
        server_id: String,
        instance_id: Option<String>,
        max_bytes: u64,
    ) -> Result<Self, anyhow::Error> {
        create_private_dir(&root)?;
        check_private(&root)?;
        let store = SuspendStore {
            root,
            server_id,
            host: hostname(),
            instance_id,
            max_bytes: AtomicU64::new(max_bytes),
            held: Mutex::new(HashMap::new()),
            records: Mutex::new(()),
        };
        create_private_dir(&store.root.join("sessions"))?;
        create_private_dir(&store.tmp_dir())?;
        let store_json = store.root.join("store.json");
        if store_json.exists() {
            let v: serde_json::Value = serde_json::from_slice(&fs::read(&store_json)?)?;
            let version = v["version"].as_u64().unwrap_or(0) as u32;
            if version > STORE_VERSION {
                anyhow::bail!(
                    "suspend store version {} is newer than supported ({})",
                    version,
                    STORE_VERSION
                );
            }
        } else {
            store.write_atomic(
                &store_json,
                &serde_json::json!({ "version": STORE_VERSION, "created": Utc::now() }),
            )?;
        }
        store.clean_tmp();
        store.list();
        Ok(store)
    }

    /// Open the store at `root` with this store's identity and size limit.
    pub fn reopen(&self, root: PathBuf) -> Result<Self, anyhow::Error> {
        SuspendStore::open(
            root,
            self.server_id.clone(),
            self.instance_id.clone(),
            self.max_bytes(),
        )
    }

    /// Whether this supervisor holds a session's lock, as it does while
    /// suspending or resuming it.
    pub fn is_busy(&self) -> bool {
        !self.held.lock().unwrap().is_empty()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub fn session_dir(&self, id: &str) -> Result<PathBuf, StoreError> {
        let valid = !id.is_empty()
            && id.len() <= 128
            && id != "."
            && id != ".."
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !valid {
            return Err(StoreError::InvalidId(id.to_string()));
        }
        Ok(self.root.join("sessions").join(id))
    }

    pub fn kernel_path(&self, id: &str, kernel_dir: &str) -> Result<PathBuf, StoreError> {
        Ok(self.session_dir(id)?.join(kernel_dir))
    }

    /// Create the next kernel generation directory for a session.
    pub fn create_generation(
        &self,
        id: &str,
        previous: Option<&str>,
    ) -> Result<String, StoreError> {
        let n = previous
            .and_then(|p| p.strip_prefix("kernel-"))
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        let name = format!("kernel-{}", n);
        let dir = self.session_dir(id)?;
        create_private_dir(&dir)?;
        let path = dir.join(&name);
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        create_private_dir(&path)?;
        Ok(name)
    }

    pub fn load(&self, id: &str) -> Result<SessionRecord, StoreError> {
        let path = self.session_dir(id)?.join("session.json");
        let bytes = fs::read(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => StoreError::NotFound(id.to_string()),
            _ => e.into(),
        })?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let version = value["version"].as_u64().unwrap_or(0) as u32;
        if version > STORE_VERSION {
            return Err(StoreError::TooNew(version));
        }
        Ok(serde_json::from_value(value)?)
    }

    pub fn save(&self, record: &SessionRecord) -> Result<(), StoreError> {
        let path = self.session_dir(&record.session_id)?.join("session.json");
        self.write_atomic(&path, record)
    }

    /// Load, change and save a record.
    pub fn update<F: FnOnce(&mut SessionRecord)>(
        &self,
        id: &str,
        f: F,
    ) -> Result<SessionRecord, StoreError> {
        let _guard = self.records.lock().unwrap();
        let mut record = self.load(id)?;
        f(&mut record);
        self.save(&record)?;
        Ok(record)
    }

    /// Every readable record, after recovering ones whose owner died.
    pub fn list(&self) -> Vec<SessionRecord> {
        let Ok(entries) = fs::read_dir(self.root.join("sessions")) else {
            return vec![];
        };
        let mut records = vec![];
        for entry in entries.flatten() {
            let id = entry.file_name().to_string_lossy().to_string();
            if let Some(record) = self.recover(&id) {
                records.push(record);
            }
        }
        records
    }

    /// Apply crash recovery to one session directory (store spec section 5)
    /// and return its record, if it still has one.
    fn recover(&self, id: &str) -> Option<SessionRecord> {
        let dir = self.session_dir(id).ok()?;
        let record = match self.load(id) {
            Ok(r) => r,
            Err(StoreError::TooNew(_)) => return None,
            Err(_) => {
                let age = fs::metadata(&dir)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .unwrap_or_default();
                if age.as_secs() > ORPHAN_DIR_SECS && !self.locked_by_other(id) {
                    log::info!("[suspend store] Removing orphaned session directory {}", id);
                    let _ = self.remove_dir(&dir);
                }
                return None;
            }
        };
        if record.state == RecordState::Suspended || self.holds(id) || self.locked_by_other(id) {
            return Some(record);
        }
        if self.acquire(id).is_err() {
            return Some(record);
        }
        let result = match (record.state, record.previous_kernel_dir.clone()) {
            (RecordState::Suspending, None) => {
                log::info!(
                    "[suspend store] Removing {}: its suspend never finished",
                    id
                );
                let _ = self.remove_dir(&dir);
                None
            }
            (RecordState::Suspending, Some(previous)) => {
                let _ = self.remove_dir(&dir.join(&record.kernel_dir));
                self.update(id, |r| {
                    r.state = RecordState::Suspended;
                    r.kernel_dir = previous;
                    r.previous_kernel_dir = None;
                    r.last_error = Some("Interrupted while suspending".to_string());
                })
                .ok()
            }
            (RecordState::Resuming, _) => self
                .update(id, |r| {
                    r.state = RecordState::Suspended;
                    r.restore = None;
                    r.last_error = Some("Interrupted while resuming".to_string());
                })
                .ok(),
            (RecordState::Suspended, _) => Some(record),
        };
        self.release(id);
        result
    }

    /// Delete a session's directory. The caller must hold its lock.
    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        let dir = self.session_dir(id)?;
        self.stop_heartbeat(id);
        self.remove_dir(&dir)?;
        Ok(())
    }

    /// Remove a directory by renaming it into `tmp/` first, so that a crash
    /// mid-delete leaves garbage only there.
    pub fn remove_dir(&self, dir: &Path) -> Result<(), std::io::Error> {
        let target = self
            .tmp_dir()
            .join(format!("{}.deleted", uuid::Uuid::new_v4()));
        fs::rename(dir, &target)?;
        fs::remove_dir_all(&target)
    }

    fn clean_tmp(&self) {
        let Ok(entries) = fs::read_dir(self.tmp_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age.as_secs() > ORPHAN_DIR_SECS);
            if old || entry.file_name().to_string_lossy().ends_with(".deleted") {
                let path = entry.path();
                let _ = if path.is_dir() {
                    fs::remove_dir_all(path)
                } else {
                    fs::remove_file(path)
                };
            }
        }
    }

    // --- Locks (store spec section 6) ---

    fn lock_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        Ok(self.session_dir(id)?.join("lock"))
    }

    pub fn holds(&self, id: &str) -> bool {
        self.held.lock().unwrap().contains_key(id)
    }

    fn locked_by_other(&self, id: &str) -> bool {
        let Ok(path) = self.lock_path(id) else {
            return false;
        };
        match read_lock(&path) {
            Some(lock) => lock.server_id != self.server_id && !self.is_stale(&lock),
            None => false,
        }
    }

    fn is_stale(&self, lock: &LockFile) -> bool {
        (lock.host == self.host && !crate::process_control::is_running(lock.pid))
            || (Utc::now() - lock.heartbeat).num_seconds() > LOCK_STALE_SECS
    }

    /// Take the session's lock. Taking a lock this supervisor already holds
    /// succeeds.
    pub fn acquire(&self, id: &str) -> Result<(), StoreError> {
        if self.holds(id) {
            return Ok(());
        }
        let path = self.lock_path(id)?;
        create_private_dir(path.parent().unwrap())?;
        for _ in 0..5 {
            match open_new_private(&path) {
                Ok(mut file) => {
                    let now = Utc::now();
                    let lock = LockFile {
                        server_id: self.server_id.clone(),
                        pid: std::process::id(),
                        host: self.host.clone(),
                        acquired: now,
                        heartbeat: now,
                    };
                    file.write_all(&serde_json::to_vec(&lock)?)?;
                    file.sync_all()?;
                    self.start_heartbeat(id, path);
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    match read_lock(&path) {
                        Some(lock) if !self.is_stale(&lock) => {
                            return Err(StoreError::InUse {
                                pid: lock.pid,
                                host: lock.host,
                            })
                        }
                        // Unreadable: another supervisor may be mid-write
                        None if !file_older_than(&path, LOCK_STALE_SECS as u64) => {
                            return Err(StoreError::InUse {
                                pid: 0,
                                host: String::new(),
                            })
                        }
                        _ => {
                            // Stale. Another contender may have replaced it
                            // since it was read, so check what was moved
                            // aside and put a live lock back.
                            let aside =
                                path.with_file_name(format!("lock.stale.{}", uuid::Uuid::new_v4()));
                            if fs::rename(&path, &aside).is_ok() {
                                let live = match read_lock(&aside) {
                                    Some(lock) => !self.is_stale(&lock),
                                    None => !file_older_than(&aside, LOCK_STALE_SECS as u64),
                                };
                                if live && fs::hard_link(&aside, &path).is_ok() {
                                    let _ = fs::remove_file(&aside);
                                    return Err(StoreError::InUse {
                                        pid: 0,
                                        host: String::new(),
                                    });
                                }
                                let _ = fs::remove_file(&aside);
                            }
                        }
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(StoreError::InUse {
            pid: 0,
            host: String::new(),
        })
    }

    pub fn release(&self, id: &str) {
        if self.stop_heartbeat(id) {
            if let Ok(path) = self.lock_path(id) {
                if read_lock(&path).is_some_and(|l| l.server_id == self.server_id) {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    fn stop_heartbeat(&self, id: &str) -> bool {
        match self.held.lock().unwrap().remove(id) {
            Some(task) => {
                task.abort();
                true
            }
            None => false,
        }
    }

    fn start_heartbeat(&self, id: &str, path: PathBuf) {
        let server_id = self.server_id.clone();
        let tmp = self.tmp_dir();
        let session_id = id.to_string();
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(LOCK_HEARTBEAT).await;
                let lock = match read_lock(&path) {
                    Some(lock) if lock.server_id == server_id => lock,
                    _ => {
                        log::error!(
                            "[suspend store] Lost the lock on session {} to another supervisor; no longer working on it",
                            session_id
                        );
                        return;
                    }
                };
                let lock = LockFile {
                    heartbeat: Utc::now(),
                    ..lock
                };
                if let Err(e) = write_atomic_in(&tmp, &path, &lock) {
                    log::warn!(
                        "[suspend store] Failed to refresh lock for {}: {}",
                        session_id,
                        e
                    );
                }
            }
        });
        self.held.lock().unwrap().insert(id.to_string(), task);
    }

    // --- Quota (store spec section 9) ---

    /// Bytes used by every session in the store, measuring generations that
    /// are still being written.
    pub fn used_bytes(&self) -> u64 {
        self.list()
            .iter()
            .map(|r| match r.state {
                RecordState::Suspending => self
                    .kernel_path(&r.session_id, &r.kernel_dir)
                    .map(|p| dir_size(&p))
                    .unwrap_or(0),
                _ => r.disk_bytes,
            })
            .sum()
    }

    /// The most bytes the store may hold; 0 means no limit.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes.load(Ordering::Relaxed)
    }

    /// The bytes one more suspend may write, and the blocker kind for the
    /// limit that sets it (`cache_full` or `disk_full`); `None` when
    /// nothing limits it.
    pub fn budget(&self) -> Option<(u64, &'static str)> {
        let max_bytes = self.max_bytes();
        let cache =
            (max_bytes > 0).then(|| (max_bytes.saturating_sub(self.used_bytes()), "cache_full"));
        let disk = disk_space(&self.root).map(|d| (d.free_bytes, "disk_full"));
        cache
            .into_iter()
            .chain(disk)
            .min_by_key(|(bytes, _)| *bytes)
    }

    pub fn set_max_bytes(&self, max_bytes: u64) {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
    }

    pub fn status(&self) -> models::SuspendStore {
        let records = self.list();
        let disk = disk_space(&self.root);
        models::SuspendStore {
            path: self.root.to_string_lossy().to_string(),
            used_bytes: self.used_bytes() as i64,
            max_bytes: self.max_bytes() as i64,
            free_disk_bytes: disk.as_ref().map(|d| d.free_bytes as i64),
            free_disk_source: disk.as_ref().map(|d| d.source.clone()),
            free_disk_quota: disk.map(|d| d.quota),
            session_count: records.len() as i32,
        }
    }

    fn write_atomic<T: Serialize>(&self, target: &Path, value: &T) -> Result<(), StoreError> {
        write_atomic_in(&self.tmp_dir(), target, value)
    }
}

/// Write `value` as JSON to a temporary file, flush it and rename it over
/// `target`.
fn write_atomic_in<T: Serialize>(tmp: &Path, target: &Path, value: &T) -> Result<(), StoreError> {
    let tmp_path = tmp.join(uuid::Uuid::new_v4().to_string());
    {
        let mut file = open_new_private(&tmp_path)?;
        file.write_all(&serde_json::to_vec_pretty(value)?)?;
        file.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    #[cfg(unix)]
    if let Some(parent) = target.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

fn read_lock(path: &Path) -> Option<LockFile> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn file_older_than(path: &Path, secs: u64) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() > secs)
}

fn open_new_private(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// Refuse a store directory that someone else owns or can read.
fn check_private(path: &Path) -> Result<(), anyhow::Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path)?;
        #[allow(unsafe_code)]
        let uid = unsafe { libc::getuid() };
        if meta.uid() != uid {
            anyhow::bail!("suspend store {} is not owned by this user", path.display());
        }
        if meta.mode() & 0o077 != 0 {
            anyhow::bail!(
                "suspend store {} is accessible to other users (mode {:o})",
                path.display(),
                meta.mode() & 0o777
            );
        }
    }
    let _ = path;
    Ok(())
}

pub fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// The space a store can still write to, and what limits it.
pub struct DiskSpace {
    /// The bytes that can still be written
    pub free_bytes: u64,
    /// The device or file system that holds the store
    pub source: String,
    /// Whether `free_bytes` is what is left of the user's disk quota
    pub quota: bool,
}

/// The space that `path` can still use: the lesser of the free space on its
/// disk and what is left of the user's disk quota. `None` when the file
/// system doesn't say.
#[allow(unsafe_code, trivial_numeric_casts)]
pub fn disk_space(path: &Path) -> Option<DiskSpace> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: c_path is a valid C string and stat is a valid out pointer.
        if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 || stat.f_blocks == 0 {
            return None;
        }
        let free = stat.f_bavail as u64 * stat.f_frsize as u64;
        let source = mount_source(path).unwrap_or_else(|| path.display().to_string());
        #[cfg(target_os = "linux")]
        if let Some(left) = quota_left(&source).filter(|left| *left < free) {
            return Some(DiskSpace {
                free_bytes: left,
                source,
                quota: true,
            });
        }
        Some(DiskSpace {
            free_bytes: free,
            source,
            quota: false,
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumePathNameW};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // The space available to this user is net of any quota
        let (mut available, mut free) = (0u64, 0u64);
        // SAFETY: wide is NUL-terminated and the out pointers are valid.
        unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(wide.as_ptr()),
                Some(std::ptr::addr_of_mut!(available)),
                None,
                Some(std::ptr::addr_of_mut!(free)),
            )
        }
        .ok()?;
        let mut volume = [0u16; 261];
        // SAFETY: wide is NUL-terminated and volume is a valid buffer.
        let source = match unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut volume) } {
            Ok(_) => {
                let len = volume.iter().position(|&c| c == 0).unwrap_or(volume.len());
                String::from_utf16_lossy(&volume[..len])
            }
            Err(_) => path.display().to_string(),
        };
        Some(DiskSpace {
            free_bytes: available,
            source,
            quota: available < free,
        })
    }
}

/// The device or file system mounted where `path` is.
#[cfg(target_os = "linux")]
fn mount_source(path: &Path) -> Option<String> {
    let path = fs::canonicalize(path).ok()?;
    let info = fs::read_to_string("/proc/self/mountinfo").ok()?;
    // Fields: id parent major:minor root mount-point options ... - type source options.
    // Of equally long mount points the last mounted is the one in use.
    info.lines()
        .filter_map(|line| {
            let (mount, fs) = line.split_once(" - ")?;
            let mount_point = PathBuf::from(unescape_mount(mount.split(' ').nth(4)?));
            let source = fs.split(' ').nth(1)?;
            path.starts_with(&mount_point)
                .then(|| (mount_point.as_os_str().len(), unescape_mount(source)))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, source)| source)
}

/// Decode the octal escapes (such as `\040` for a space) in a mountinfo field.
#[cfg(target_os = "linux")]
fn unescape_mount(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = bytes
            .get(i + 1..i + 4)
            .filter(|_| bytes[i] == b'\\')
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match code {
            Some(c) => {
                out.push(c);
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn mount_source(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: c_path is a valid C string and stat is a valid out pointer.
    if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    // SAFETY: statfs fills f_mntfromname with a NUL-terminated string.
    let name = unsafe { std::ffi::CStr::from_ptr(stat.f_mntfromname.as_ptr()) };
    Some(name.to_string_lossy().into_owned())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn mount_source(_path: &Path) -> Option<String> {
    None
}

/// What is left of the user's block quota on a block device, if they have one.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn quota_left(device: &str) -> Option<u64> {
    const Q_GETQUOTA: u32 = 0x800007;
    const USRQUOTA: u32 = 0;
    const QIF_BLIMITS: u32 = 1;
    const QIF_SPACE: u32 = 4;
    // Quotas of network file systems are kept on their servers
    if !device.starts_with('/') {
        return None;
    }
    let device = std::ffi::CString::new(device).ok()?;
    let mut quota: libc::dqblk = unsafe { std::mem::zeroed() };
    // SAFETY: device is a valid C string and quota is a valid out pointer.
    let found = unsafe {
        libc::quotactl(
            ((Q_GETQUOTA << 8) | USRQUOTA) as libc::c_int,
            device.as_ptr(),
            libc::getuid() as libc::c_int,
            std::ptr::addr_of_mut!(quota).cast(),
        )
    } == 0;
    if !found || quota.dqb_valid & (QIF_BLIMITS | QIF_SPACE) != QIF_BLIMITS | QIF_SPACE {
        return None;
    }
    // Limits are in 1 KiB blocks; writes stop at the lower one (the soft
    // limit, once its grace period ends)
    let limit = [quota.dqb_bsoftlimit, quota.dqb_bhardlimit]
        .into_iter()
        .filter(|l| *l > 0)
        .min()?;
    Some((limit * 1024).saturating_sub(quota.dqb_curspace))
}

#[allow(unsafe_code)]
fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: buf is valid for buf.len() bytes.
        if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).to_string();
        }
        String::new()
    }
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_space_names_its_source() {
        let space = disk_space(&std::env::temp_dir()).expect("temp dir has disk space");
        assert!(!space.source.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unescapes_mountinfo_fields() {
        assert_eq!(unescape_mount(r"/mnt/my\040disk\\x"), r"/mnt/my disk\\x");
    }
}
