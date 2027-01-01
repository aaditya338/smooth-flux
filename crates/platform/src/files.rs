//! Built-in fast filename index across local fixed drives.
//!
//! Zero dependency on Windows Search (`WSearch`), Everything, or administrator rights:
//! - Initial build walks folders in parallel at below-normal priority using `FileIdBothDirectoryInfo`.
//! - Saved compactly under `%LOCALAPPDATA%\Smooth Flux\index\`.
//! - Startup/wake catch-up reads the unprivileged NTFS USN change journal (`FSCTL_READ_UNPRIVILEGED_USN_JOURNAL`)
//!   to re-list only folders that changed while closed or sleeping.
//! - While awake, `ReadDirectoryChangesW` tracks live folder changes and flushes them once a second.
//! - After 120 seconds of inactivity, USN-backed drives unload from RAM to keep idle usage near zero.

use crate::Result;
use smooth_core::index::{is_under_skipped_dir, DirEntry, IndexBuilder, NameIndex, SearchHit, FLAG_DIR, FLAG_HIDDEN, FLAG_SYSTEM};
use std::collections::HashSet;
use std::ffi::OsString;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_INVALID_FUNCTION, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_NOTIFY_ENUM_DIR, ERROR_NO_MORE_FILES, HANDLE,
    WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandle, GetFileInformationByHandleEx, GetVolumeInformationW, ReadDirectoryChangesW,
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_INFORMATION, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V1, USN_JOURNAL_DATA_V0, USN_REASON_FILE_CREATE,
    USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME, USN_RECORD_V2,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, WaitForMultipleObjects, INFINITE, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};

const IDLE_UNLOAD: Duration = Duration::from_secs(120);
const SAVE_INTERVAL: Duration = Duration::from_secs(300);
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const MAX_USN_DIRTY_DIRS: usize = 25_000;
const IO_REPARSE_TAG_CLOUD_MASK: u32 = 0xFFFF_0000;
const IO_REPARSE_TAG_CLOUD_PREFIX: u32 = 0x9000_0000;
const USN_CHANGE_MASK: u32 = USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE | USN_REASON_RENAME_OLD_NAME | USN_REASON_RENAME_NEW_NAME;

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: String,
    pub path: String,
    pub folder: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub drives: usize,
    pub entries: usize,
    pub unique_names: usize,
    pub approx_bytes: usize,
    pub awake: bool,
    pub building: bool,
}

#[derive(Clone, Copy, Debug)]
struct JournalState {
    id: u64,
    first_usn: i64,
    next_usn: i64,
}

struct WatcherHandle {
    stop_event: isize,
    thread: Option<std::thread::JoinHandle<()>>,
    dirty: Arc<Mutex<HashSet<String>>>,
    overflow: Arc<AtomicBool>,
}

impl WatcherHandle {
    fn stop(&mut self) {
        unsafe {
            let _ = SetEvent(HANDLE(self.stop_event as *mut _));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe {
            let _ = CloseHandle(HANDLE(self.stop_event as *mut _));
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.stop();
        }
    }
}

struct DriveSlot {
    letter: char,
    cache_path: PathBuf,
    index: Option<Arc<RwLock<NameIndex>>>,
    watcher: Option<WatcherHandle>,
    dirty: bool,
    last_saved: Instant,
    building: bool,
    loading: bool,
    /// Set if the saved index exists on disk when sleeping so wake() reloads quickly.
    has_cache: bool,
    can_sleep: bool,
}

struct Shared {
    drives: Vec<DriveSlot>,
    awake: bool,
    stopping: bool,
    last_used: Instant,
    wake_requested: bool,
}

impl Shared {
    fn used(&mut self) -> bool {
        self.last_used = Instant::now();
        // A drive without a journal may stay resident while other drives sleep.
        if !self.awake || self.drives.iter().any(|d| d.can_sleep && d.has_cache && d.index.is_none() && !d.loading && !d.building) {
            self.wake_requested = true;
        }
        self.wake_requested
    }

    fn unload_due(&self) -> bool {
        self.last_used.elapsed() >= IDLE_UNLOAD
            && self.drives.iter().all(|d| !d.building)
            && self.drives.iter().any(|d| d.can_sleep && d.has_cache && d.index.is_some())
    }
}

struct Engine {
    shared: Mutex<Shared>,
    cv: Condvar,
    stop_flag: Arc<AtomicBool>,
}

static ENGINE: OnceLock<Arc<Engine>> = OnceLock::new();

fn engine() -> Arc<Engine> {
    ENGINE
        .get_or_init(|| {
            let dir = index_dir();
            let drives = discover_drives(&dir);
            let eng = Arc::new(Engine {
                shared: Mutex::new(Shared {
                    drives,
                    awake: false,
                    stopping: false,
                    last_used: Instant::now(),
                    wake_requested: false,
                }),
                cv: Condvar::new(),
                stop_flag: Arc::new(AtomicBool::new(false)),
            });
            let bg = eng.clone();
            let _ = std::thread::Builder::new()
                .name("file-index".into())
                .stack_size(1024 * 1024)
                .spawn(move || manager_loop(bg));
            eng
        })
        .clone()
}

/// Ensures the background file index is awake (reloading from disk + USN catch-up if asleep).
pub fn wake() {
    let eng = engine();
    let mut s = eng.shared.lock().unwrap();
    if s.stopping {
        return;
    }
    if s.used() {
        eng.cv.notify_all();
    }
}

/// Stops watchers, saves any dirty in-memory indexes, and exits the background manager cleanly.
pub fn stop() {
    let Some(eng) = ENGINE.get() else { return };
    eng.stop_flag.store(true, Ordering::SeqCst);
    let watchers: Vec<WatcherHandle>;
    let to_save: Vec<(PathBuf, Arc<RwLock<NameIndex>>)>;
    {
        let mut s = eng.shared.lock().unwrap();
        s.stopping = true;
        s.awake = false;
        watchers = s.drives.iter_mut().filter_map(|d| d.watcher.take()).collect();
        to_save = s
            .drives
            .iter()
            .filter_map(|d| d.dirty.then(|| d.index.clone().map(|idx| (d.cache_path.clone(), idx))).flatten())
            .collect();
        eng.cv.notify_all();
    }
    for mut w in watchers {
        w.stop();
    }
    for (path, idx) in to_save {
        if let Ok(guard) = idx.read() {
            let _ = guard.save(&path);
        }
    }
}

/// Returns diagnostics about loaded drives, entry count, and approximate memory use.
pub fn stats() -> Stats {
    let eng = engine();
    let s = eng.shared.lock().unwrap();
    let mut st = Stats { awake: s.awake, ..Default::default() };
    for d in &s.drives {
        st.drives += 1;
        st.building |= d.building;
        if let Some(idx) = &d.index {
            if let Ok(guard) = idx.read() {
                st.entries += guard.len();
                st.unique_names += guard.unique_names();
                st.approx_bytes += guard.approx_bytes();
            }
        }
    }
    st
}

/// Searches all loaded local fixed drives for files and folders matching every word of `query`.
/// Never blocks on a cold first-time crawl; waits briefly (up to 400 ms) only if a saved cache
/// is currently finishing its load from disk.
pub fn search(query: &str, max: usize) -> Result<Vec<Hit>> {
    if max == 0 || query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let eng = engine();
    let deadline = Instant::now() + Duration::from_millis(400);
    let handles: Vec<Arc<RwLock<NameIndex>>> = {
        let mut s = eng.shared.lock().unwrap();
        if s.stopping {
            return Ok(Vec::new());
        }
        if s.used() {
            eng.cv.notify_all();
        }
        loop {
            let loading_cached = s.drives.iter().any(|d| d.has_cache && d.index.is_none() && (d.loading || s.wake_requested));
            let any_ready = s.drives.iter().any(|d| d.index.is_some());
            if (!loading_cached && (any_ready || !s.wake_requested)) || Instant::now() >= deadline || s.stopping {
                break;
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            let (next, _) = eng.cv.wait_timeout(s, wait).unwrap();
            s = next;
        }
        s.drives.iter().filter_map(|d| d.index.clone()).collect()
    };

    let mut merged: Vec<SearchHit> = Vec::new();
    for handle in handles {
        if let Ok(idx) = handle.read() {
            let user_rel = user_rel_for_root(&idx.root);
            merged.extend(idx.search(query, max, user_rel.as_deref()));
        }
    }
    merged.sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.len().cmp(&b.name.len())));
    merged.truncate(max);
    Ok(merged.into_iter().map(|h| Hit { name: h.name, path: h.path, folder: h.folder }).collect())
}

fn index_dir() -> PathBuf {
    crate::util::data_dir().join("index")
}

fn discover_drives(dir: &PathBuf) -> Vec<DriveSlot> {
    crate::stats::fixed()
        .into_iter()
        .filter(|&letter| !is_optical_or_empty(letter))
        .map(|letter| {
            let cache_path = dir.join(format!("{}.idx", letter.to_ascii_lowercase()));
            let has_cache = cache_path.is_file();
            DriveSlot {
                letter,
                cache_path,
                index: None,
                watcher: None,
                dirty: false,
                last_saved: Instant::now(),
                building: false,
                loading: false,
                has_cache,
                can_sleep: false,
            }
        })
        .collect()
}

fn is_optical_or_empty(letter: char) -> bool {
    let root = wide(&format!("{letter}:\\"));
    let mut fs_name = [0u16; 32];
    unsafe {
        GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut fs_name)).is_err()
    }
}

fn user_rel_for_root(root: &str) -> Option<String> {
    let home = std::env::var("USERPROFILE").ok()?;
    let home = home.replace('/', "\\");
    let root_norm = root.replace('/', "\\");
    if home.len() > root_norm.len() && home[..root_norm.len()].eq_ignore_ascii_case(&root_norm) {
        Some(home[root_norm.len()..].trim_matches('\\').to_owned())
    } else {
        None
    }
}

fn manager_loop(eng: Arc<Engine>) {
    loop {
        let (do_wake, do_sleep, do_flush, do_save, stopping) = {
            let mut s = eng.shared.lock().unwrap();
            if s.stopping {
                break;
            }
            if !s.awake && !s.wake_requested {
                s = eng.cv.wait(s).unwrap();
                if s.stopping {
                    break;
                }
            }
            if s.wake_requested {
                s.wake_requested = false;
                s.awake = true;
                (true, false, false, false, false)
            } else if s.awake && s.unload_due() {
                (false, true, false, false, false)
            } else if s.awake {
                let (next, _) = eng.cv.wait_timeout(s, FLUSH_INTERVAL).unwrap();
                if next.stopping {
                    (false, false, false, false, true)
                } else if next.wake_requested {
                    drop(next);
                    continue;
                } else if next.unload_due() {
                    (false, true, false, false, false)
                } else {
                    let save_due = next.drives.iter().any(|d| d.dirty && d.last_saved.elapsed() >= SAVE_INTERVAL);
                    (false, false, true, save_due, false)
                }
            } else {
                (false, false, false, false, false)
            }
        };

        if stopping {
            break;
        }
        if do_wake {
            wake_drives(&eng);
        } else if do_sleep {
            sleep_drives(&eng);
        } else if do_flush {
            flush_watchers(&eng);
            if do_save {
                save_dirty(&eng);
            }
        }
    }
}

fn wake_drives(eng: &Arc<Engine>) {
    let letters: Vec<(usize, char, PathBuf, bool)> = {
        let mut s = eng.shared.lock().unwrap();
        let mut out = Vec::new();
        for (i, d) in s.drives.iter_mut().enumerate() {
            if d.index.is_none() && !d.building {
                let has_cache = d.cache_path.is_file();
                d.has_cache = has_cache;
                if has_cache {
                    d.loading = true;
                }
                out.push((i, d.letter, d.cache_path.clone(), has_cache));
            }
        }
        out
    };

    // Pass 1: Load saved indexes immediately so Spotlight answers within milliseconds.
    let mut need_crawl: Vec<(usize, char, PathBuf)> = Vec::new();
    let mut need_catchup: Vec<(usize, char, u64, i64)> = Vec::new();
    for (i, letter, path, has_cache) in letters {
        if eng.stop_flag.load(Ordering::Relaxed) {
            return;
        }
        if has_cache {
            if let Some(idx) = NameIndex::load(&path) {
                let (jid, next_usn) = (idx.journal_id, idx.next_usn);
                let mut s = eng.shared.lock().unwrap();
                if let Some(d) = s.drives.get_mut(i) {
                    d.index = Some(Arc::new(RwLock::new(idx)));
                    d.loading = false;
                    d.can_sleep = jid != 0;
                    d.last_saved = Instant::now();
                }
                eng.cv.notify_all();
                need_catchup.push((i, letter, jid, next_usn));
                continue;
            }
        }
        {
            let mut s = eng.shared.lock().unwrap();
            if let Some(d) = s.drives.get_mut(i) {
                d.loading = false;
                d.has_cache = false;
            }
        }
        need_crawl.push((i, letter, path));
    }

    // Pass 2: Catch up loaded drives via the unprivileged NTFS USN journal and start watchers.
    for (i, letter, saved_jid, saved_usn) in need_catchup {
        if eng.stop_flag.load(Ordering::Relaxed) {
            return;
        }
        let watcher = start_watcher(letter);
        let caught_up = catch_up_drive(eng, i, letter, saved_jid, saved_usn);
        if let Some(w) = watcher {
            let mut s = eng.shared.lock().unwrap();
            if !s.stopping && s.awake {
                if let Some(d) = s.drives.get_mut(i) {
                    d.watcher = Some(w);
                }
            } else {
                drop(s);
                let mut w = w;
                w.stop();
            }
        }
        if !caught_up {
            let path = {
                let s = eng.shared.lock().unwrap();
                s.drives.get(i).map(|d| d.cache_path.clone())
            };
            if let Some(path) = path {
                need_crawl.push((i, letter, path));
            }
        }
    }

    // Pass 3: Crawl drives that had no cache (or expired journal) in background threads.
    for (i, letter, path) in need_crawl {
        spawn_crawl(eng.clone(), i, letter, path);
    }
}

fn spawn_crawl(eng: Arc<Engine>, slot: usize, letter: char, cache_path: PathBuf) {
    {
        let mut s = eng.shared.lock().unwrap();
        if s.stopping {
            return;
        }
        let Some(d) = s.drives.get_mut(slot) else { return };
        if d.building {
            return;
        }
        d.building = true;
    }
    let stop_flag = eng.stop_flag.clone();
    let _ = std::thread::Builder::new()
        .name(format!("index-{letter}"))
        .stack_size(1024 * 1024)
        .spawn(move || {
            let watcher = start_watcher(letter);
            let built = crawl_drive(letter, &stop_flag);
            let Some(idx) = built else {
                if let Some(mut w) = watcher {
                    w.stop();
                }
                let mut s = eng.shared.lock().unwrap();
                if let Some(d) = s.drives.get_mut(slot) {
                    d.building = false;
                }
                eng.cv.notify_all();
                return;
            };
            let has_journal = idx.journal_id != 0;
            let _ = idx.save(&cache_path);
            let mut s = eng.shared.lock().unwrap();
            let keep_watch = s.awake && !s.stopping;
            if let Some(d) = s.drives.get_mut(slot) {
                d.index = Some(Arc::new(RwLock::new(idx)));
                d.has_cache = cache_path.is_file();
                d.can_sleep = has_journal;
                d.dirty = false;
                d.last_saved = Instant::now();
                d.building = false;
                if d.watcher.is_none() && keep_watch {
                    d.watcher = watcher;
                } else if let Some(mut w) = watcher {
                    drop(s);
                    w.stop();
                    eng.cv.notify_all();
                    return;
                }
            }
            eng.cv.notify_all();
        });
}

fn catch_up_drive(eng: &Arc<Engine>, slot: usize, letter: char, saved_jid: u64, saved_usn: i64) -> bool {
    let Some(journal) = usn_query(letter) else {
        return saved_jid == 0;
    };
    if saved_jid == 0 || journal.id != saved_jid || saved_usn < journal.first_usn || saved_usn > journal.next_usn {
        return false;
    }
    if saved_usn == journal.next_usn {
        return true;
    }
    let Some(parent_frns) = usn_read_dirty_parents(letter, journal.id, saved_usn, journal.next_usn) else {
        return false;
    };
    if parent_frns.is_empty() {
        let handle = eng.shared.lock().unwrap().drives.get(slot).and_then(|d| d.index.clone());
        if let Some(h) = handle {
            if let Ok(mut idx) = h.write() {
                idx.next_usn = journal.next_usn;
            }
            if let Some(d) = eng.shared.lock().unwrap().drives.get_mut(slot) {
                d.dirty = true;
            }
        }
        return true;
    }

    let handle = {
        let s = eng.shared.lock().unwrap();
        let Some(h) = s.drives.get(slot).and_then(|d| d.index.clone()) else { return true };
        h
    };
    let targets: Vec<(u32, String)> = {
        let Ok(idx) = handle.read() else { return true };
        parent_frns
            .into_iter()
            .filter_map(|frn| {
                let node = idx.dir_node_for_frn(frn)?;
                let rel = idx.rel_path(node);
                (!is_under_skipped_dir(&rel)).then_some((node, idx.full_path(node)))
            })
            .collect()
    };

    let mut buf = vec![0u64; 8192];
    let byte_buf = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
    let mut refreshes = Vec::with_capacity(targets.len());
    for (node, full_path) in targets {
        if eng.stop_flag.load(Ordering::Relaxed) {
            return true;
        }
        if let Some(entries) = list_dir(&full_path, byte_buf) {
            refreshes.push((node, entries));
        }
    }

    let new_dirs = {
        let Ok(mut idx) = handle.write() else { return true };
        idx.journal_id = journal.id;
        idx.next_usn = journal.next_usn;
        idx.apply_dir_refreshes(refreshes)
    };
    if let Some(d) = eng.shared.lock().unwrap().drives.get_mut(slot) {
        d.dirty = true;
    }
    walk_new_subdirs(eng, &handle, new_dirs, byte_buf);
    true
}

fn flush_watchers(eng: &Arc<Engine>) {
    let jobs: Vec<(usize, char, Vec<String>, bool)> = {
        let s = eng.shared.lock().unwrap();
        s.drives
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let w = d.watcher.as_ref()?;
                let overflow = w.overflow.swap(false, Ordering::AcqRel);
                let mut guard = w.dirty.lock().unwrap();
                if guard.is_empty() && !overflow {
                    return None;
                }
                let dirs: Vec<String> = guard.drain().collect();
                Some((i, d.letter, dirs, overflow))
            })
            .collect()
    };
    if jobs.is_empty() {
        return;
    }

    let mut buf = vec![0u64; 8192];
    let byte_buf = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };

    for (slot, letter, rel_dirs, overflow) in jobs {
        if eng.stop_flag.load(Ordering::Relaxed) {
            return;
        }
        let Some(handle) = eng.shared.lock().unwrap().drives.get(slot).and_then(|d| d.index.clone()) else { continue };
        if overflow {
            let (jid, usn) = {
                let Ok(idx) = handle.read() else { continue };
                (idx.journal_id, idx.next_usn)
            };
            if !catch_up_drive(eng, slot, letter, jid, usn) {
                let path = eng.shared.lock().unwrap().drives.get(slot).map(|d| d.cache_path.clone());
                if let Some(path) = path {
                    spawn_crawl(eng.clone(), slot, letter, path);
                }
            }
            continue;
        }

        let targets: Vec<(u32, String)> = {
            let Ok(idx) = handle.read() else { continue };
            rel_dirs
                .into_iter()
                .filter(|rel| !is_under_skipped_dir(rel))
                .filter_map(|rel| {
                    let node = idx.find_dir_rel(&rel)?;
                    Some((node, idx.full_path(node)))
                })
                .collect()
        };
        if targets.is_empty() {
            continue;
        }
        let mut refreshes = Vec::with_capacity(targets.len());
        for (node, full_path) in targets {
            if let Some(entries) = list_dir(&full_path, byte_buf) {
                refreshes.push((node, entries));
            }
        }
        let latest_usn = usn_query(letter).map(|j| (j.id, j.next_usn));
        let new_dirs = {
            let Ok(mut idx) = handle.write() else { continue };
            let sub = idx.apply_dir_refreshes(refreshes);
            if let Some((jid, usn)) = latest_usn {
                if idx.journal_id == jid {
                    idx.next_usn = usn;
                }
            }
            sub
        };
        if let Some(d) = eng.shared.lock().unwrap().drives.get_mut(slot) {
            d.dirty = true;
        }
        walk_new_subdirs(eng, &handle, new_dirs, byte_buf);
    }
}

fn walk_new_subdirs(eng: &Arc<Engine>, handle: &Arc<RwLock<NameIndex>>, mut stack: Vec<(u32, String)>, byte_buf: &mut [u8]) {
    if stack.is_empty() {
        return;
    }
    let (root, mut table) = {
        let Ok(idx) = handle.read() else { return };
        (idx.root.clone(), idx.build_intern_table())
    };
    while let Some((node, rel)) = stack.pop() {
        if eng.stop_flag.load(Ordering::Relaxed) {
            return;
        }
        let full = if rel.is_empty() { root.clone() } else { format!("{root}{rel}") };
        let Some(entries) = list_dir(&full, byte_buf) else { continue };
        let Ok(mut idx) = handle.write() else { return };
        stack.extend(idx.append_subtree_with(node, entries, &rel, &mut table));
    }
}

fn save_dirty(eng: &Arc<Engine>) {
    let to_save: Vec<(usize, PathBuf, Arc<RwLock<NameIndex>>)> = {
        let s = eng.shared.lock().unwrap();
        s.drives
            .iter()
            .enumerate()
            .filter_map(|(i, d)| d.dirty.then(|| d.index.clone().map(|idx| (i, d.cache_path.clone(), idx))).flatten())
            .collect()
    };
    for (slot, path, handle) in to_save {
        if let Ok(mut idx) = handle.write() {
            idx.compact_if_needed();
        }
        let saved = handle.read().ok().is_some_and(|idx| idx.save(&path).is_ok());
        if saved {
            let mut s = eng.shared.lock().unwrap();
            if let Some(d) = s.drives.get_mut(slot) {
                d.dirty = false;
                d.has_cache = true;
                d.last_saved = Instant::now();
            }
        }
    }
}

fn sleep_drives(eng: &Arc<Engine>) {
    let mut watchers = Vec::new();
    let mut to_save = Vec::new();
    {
        let mut s = eng.shared.lock().unwrap();
        if s.stopping || !s.unload_due() {
            return;
        }
        let mut any_unloaded = false;
        for d in &mut s.drives {
            if !d.can_sleep || d.building || !d.has_cache {
                continue;
            }
            if let Some(w) = d.watcher.take() {
                watchers.push(w);
            }
            if let Some(handle) = d.index.take() {
                if d.dirty {
                    to_save.push((d.cache_path.clone(), handle));
                    d.dirty = false;
                }
                any_unloaded = true;
            }
        }
        if any_unloaded {
            s.awake = s.drives.iter().any(|d| d.index.is_some());
        }
    }
    for mut w in watchers {
        w.stop();
    }
    for (path, handle) in to_save {
        if let Ok(mut idx) = handle.write() {
            idx.compact_if_needed();
        }
        if let Ok(idx) = handle.read() {
            let _ = idx.save(&path);
        }
    }
    crate::util::give_back();
}

fn crawl_drive(letter: char, stop_flag: &AtomicBool) -> Option<NameIndex> {
    let root = format!("{letter}:\\");
    let root_frn = dir_file_id(&root);
    let journal = usn_query(letter);
    let mut builder = IndexBuilder::new(root.clone(), root_frn);
    if let Some(j) = journal {
        builder.set_journal(j.id, j.next_usn);
    }
    let builder = Mutex::new(builder);
    let queue = Mutex::new((vec![(0u32, String::new())], 0usize));
    let cv = Condvar::new();
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 6));

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let root = &root;
            let builder = &builder;
            let queue = &queue;
            let cv = &cv;
            scope.spawn(move || {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let mut buf = vec![0u64; 8192];
                let byte_buf = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
                loop {
                    if stop_flag.load(Ordering::Relaxed) {
                        cv.notify_all();
                        return;
                    }
                    let (dir_node, rel) = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if stop_flag.load(Ordering::Relaxed) {
                                cv.notify_all();
                                return;
                            }
                            if let Some(item) = q.0.pop() {
                                q.1 += 1;
                                break item;
                            }
                            if q.1 == 0 {
                                cv.notify_all();
                                return;
                            }
                            q = cv.wait(q).unwrap();
                        }
                    };

                    let full = if rel.is_empty() { root.clone() } else { format!("{root}{rel}") };
                    let subdirs = if let Some(entries) = list_dir(&full, byte_buf) {
                        builder.lock().unwrap().add_children(dir_node, entries, &rel)
                    } else {
                        Vec::new()
                    };

                    let mut q = queue.lock().unwrap();
                    q.1 -= 1;
                    if !subdirs.is_empty() {
                        q.0.extend(subdirs);
                        cv.notify_all();
                    } else if q.0.is_empty() && q.1 == 0 {
                        cv.notify_all();
                    }
                }
            });
        }
    });

    if stop_flag.load(Ordering::Relaxed) {
        return None;
    }
    Some(builder.into_inner().unwrap().finish())
}

fn start_watcher(letter: char) -> Option<WatcherHandle> {
    let stop_event = unsafe { CreateEventW(None, true, false, None).ok()? };
    let stop_raw = stop_event.0 as isize;
    let dirty = Arc::new(Mutex::new(HashSet::new()));
    let overflow = Arc::new(AtomicBool::new(false));
    let dirty_bg = dirty.clone();
    let overflow_bg = overflow.clone();
    let root = format!("{letter}:\\");
    let thread = std::thread::Builder::new()
        .name(format!("watch-{letter}"))
        .stack_size(512 * 1024)
        .spawn(move || watch_loop(root, stop_raw, dirty_bg, overflow_bg))
        .ok()?;
    Some(WatcherHandle { stop_event: stop_raw, thread: Some(thread), dirty, overflow })
}

fn watch_loop(root: String, stop_raw: isize, dirty: Arc<Mutex<HashSet<String>>>, overflow: Arc<AtomicBool>) {
    unsafe {
        let wroot = wide(&root);
        let Ok(dir_h) = CreateFileW(
            PCWSTR(wroot.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        ) else {
            return;
        };
        let Ok(io_event) = CreateEventW(None, true, false, None) else {
            let _ = CloseHandle(dir_h);
            return;
        };
        let stop_event = HANDLE(stop_raw as *mut _);
        let mut buf = vec![0u64; 8192];
        let byte_len = (buf.len() * 8) as u32;
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;

        loop {
            let mut ov = OVERLAPPED { hEvent: io_event, ..Default::default() };
            let mut bytes = 0u32;
            let issued = ReadDirectoryChangesW(dir_h, buf.as_mut_ptr() as _, byte_len, true, filter, Some(&mut bytes), Some(&mut ov), None);
            if issued.is_err() && GetLastError() != ERROR_IO_PENDING {
                break;
            }
            let wait = WaitForMultipleObjects(&[stop_event, io_event], false, INFINITE);
            if wait == WAIT_OBJECT_0 {
                let _ = CancelIoEx(dir_h, Some(&ov));
                let mut ignored = 0u32;
                let _ = GetOverlappedResult(dir_h, &ov, &mut ignored, true);
                break;
            }
            if wait.0 != WAIT_OBJECT_0.0 + 1 {
                let _ = CancelIoEx(dir_h, Some(&ov));
                let mut ignored = 0u32;
                let _ = GetOverlappedResult(dir_h, &ov, &mut ignored, true);
                break;
            }
            let mut got = 0u32;
            let res = GetOverlappedResult(dir_h, &ov, &mut got, false);
            let _ = windows::Win32::System::Threading::ResetEvent(io_event);
            if res.is_err() {
                if GetLastError() == ERROR_NOTIFY_ENUM_DIR {
                    overflow.store(true, Ordering::Release);
                    continue;
                }
                break;
            }
            if got == 0 {
                overflow.store(true, Ordering::Release);
                continue;
            }
            let raw = std::slice::from_raw_parts(buf.as_ptr() as *const u8, got as usize);
            let mut guard = dirty.lock().unwrap();
            let mut off = 0usize;
            let name_off = offset_of!(FILE_NOTIFY_INFORMATION, FileName);
            while off + name_off <= raw.len() {
                let info = std::ptr::read_unaligned(raw.as_ptr().add(off) as *const FILE_NOTIFY_INFORMATION);
                let nbytes = info.FileNameLength as usize;
                if off + name_off + nbytes <= raw.len() && nbytes >= 2 {
                    let units: Vec<u16> = raw[off + name_off..off + name_off + nbytes]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    let rel = String::from_utf16_lossy(&units);
                    let parent = rel.rsplit_once('\\').map_or("", |(p, _)| p);
                    if !is_under_skipped_dir(parent) {
                        guard.insert(parent.to_owned());
                    }
                }
                if info.NextEntryOffset == 0 {
                    break;
                }
                off += info.NextEntryOffset as usize;
            }
        }
        let _ = CloseHandle(io_event);
        let _ = CloseHandle(dir_h);
    }
}

fn dir_file_id(path: &str) -> u64 {
    let w = long_path(path);
    unsafe {
        let Ok(h) = CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        ) else {
            return 0;
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let ok = GetFileInformationByHandle(h, &mut info).is_ok();
        let _ = CloseHandle(h);
        if ok {
            ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64)
        } else {
            0
        }
    }
}

fn usn_query(letter: char) -> Option<JournalState> {
    let vol = wide(&format!("\\\\.\\{letter}:"));
    unsafe {
        let h = CreateFileW(
            PCWSTR(vol.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .ok()?;
        let mut data = USN_JOURNAL_DATA_V0::default();
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            h,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut data as *mut _ as _),
            size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&mut returned),
            None,
        )
        .is_ok();
        let _ = CloseHandle(h);
        ok.then_some(JournalState { id: data.UsnJournalID, first_usn: data.FirstUsn, next_usn: data.NextUsn })
    }
}

fn usn_read_dirty_parents(letter: char, journal_id: u64, start_usn: i64, target_usn: i64) -> Option<HashSet<u64>> {
    let vol = wide(&format!("\\\\.\\{letter}:"));
    unsafe {
        let h = CreateFileW(
            PCWSTR(vol.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .ok()?;
        let mut input = READ_USN_JOURNAL_DATA_V1 {
            StartUsn: start_usn,
            ReasonMask: USN_CHANGE_MASK,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: journal_id,
            MinMajorVersion: 2,
            MaxMajorVersion: 2,
        };
        let mut buf = vec![0u64; 8192];
        let mut dirty = HashSet::new();
        let min_rec = offset_of!(USN_RECORD_V2, FileName);

        let ok = loop {
            let mut returned = 0u32;
            let res = DeviceIoControl(
                h,
                FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                Some(&input as *const _ as _),
                size_of::<READ_USN_JOURNAL_DATA_V1>() as u32,
                Some(buf.as_mut_ptr() as _),
                (buf.len() * 8) as u32,
                Some(&mut returned),
                None,
            );
            if res.is_err() {
                let err = GetLastError();
                if err == ERROR_INVALID_FUNCTION {
                    break false;
                }
                break false;
            }
            if returned <= 8 {
                break true;
            }
            let raw = std::slice::from_raw_parts(buf.as_ptr() as *const u8, returned as usize);
            let next_usn = i64::from_le_bytes(raw[..8].try_into().unwrap());
            let mut off = 8usize;
            while off + min_rec <= raw.len() {
                let rec = std::ptr::read_unaligned(raw.as_ptr().add(off) as *const USN_RECORD_V2);
                let len = rec.RecordLength as usize;
                if len < min_rec || off + len > raw.len() {
                    break;
                }
                if rec.MajorVersion == 2 && rec.Reason & USN_CHANGE_MASK != 0 {
                    dirty.insert(rec.ParentFileReferenceNumber);
                    if dirty.len() > MAX_USN_DIRTY_DIRS {
                        let _ = CloseHandle(h);
                        return None;
                    }
                }
                off += len;
            }
            if next_usn <= input.StartUsn || next_usn >= target_usn {
                break true;
            }
            input.StartUsn = next_usn;
        };
        let _ = CloseHandle(h);
        ok.then_some(dirty)
    }
}

fn list_dir(path: &str, buf: &mut [u8]) -> Option<Vec<DirEntry>> {
    let w = long_path(path);
    unsafe {
        let h = CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let mut out = Vec::new();
        let mut first = true;
        let name_off = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);

        loop {
            let class = if first { FileIdBothDirectoryRestartInfo } else { FileIdBothDirectoryInfo };
            first = false;
            match GetFileInformationByHandleEx(h, class, buf.as_mut_ptr() as _, buf.len() as u32) {
                Ok(()) => {}
                Err(_) => {
                    let err = GetLastError();
                    if err == ERROR_NO_MORE_FILES {
                        break;
                    }
                    if err != ERROR_MORE_DATA {
                        break;
                    }
                }
            }
            let mut off = 0usize;
            while off + name_off <= buf.len() {
                let info = std::ptr::read_unaligned(buf.as_ptr().add(off) as *const FILE_ID_BOTH_DIR_INFO);
                let nbytes = info.FileNameLength as usize;
                if nbytes > 0 && off + name_off + nbytes <= buf.len() {
                    let units: Vec<u16> = buf[off + name_off..off + name_off + nbytes]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    let name = OsString::from_wide(&units).to_string_lossy().into_owned();
                    if name != "." && name != ".." {
                        let attrs = info.FileAttributes;
                        let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
                        let is_reparse_dir = is_dir
                            && attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                            && (info.EaSize & IO_REPARSE_TAG_CLOUD_MASK) != IO_REPARSE_TAG_CLOUD_PREFIX;
                        if !is_reparse_dir {
                            let mut flags = 0u8;
                            if is_dir {
                                flags |= FLAG_DIR;
                            }
                            if attrs & FILE_ATTRIBUTE_HIDDEN.0 != 0 {
                                flags |= FLAG_HIDDEN;
                            }
                            if attrs & FILE_ATTRIBUTE_SYSTEM.0 != 0 {
                                flags |= FLAG_SYSTEM;
                            }
                            out.push(DirEntry { name, file_id: info.FileId as u64, flags });
                        }
                    }
                }
                if info.NextEntryOffset == 0 {
                    break;
                }
                off += info.NextEntryOffset as usize;
            }
        }
        let _ = CloseHandle(h);
        Some(out)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn long_path(path: &str) -> Vec<u16> {
    if path.starts_with(r"\\?\") || path.starts_with(r"\\.\") {
        wide(path)
    } else if path.len() >= 240 {
        wide(&format!(r"\\?\{path}"))
    } else {
        wide(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_index_waits_after_unloading_only_eligible_drives() {
        let drive = |can_sleep| DriveSlot {
            letter: 'C', cache_path: PathBuf::new(), index: Some(Arc::new(RwLock::new(IndexBuilder::new("C:", 0).finish()))),
            watcher: None, dirty: false, last_saved: Instant::now(), building: false, loading: false, has_cache: true, can_sleep,
        };
        let mut s = Shared {
            drives: vec![drive(false)], awake: true, stopping: false,
            last_used: Instant::now() - IDLE_UNLOAD, wake_requested: false,
        };
        assert!(!s.unload_due());
        s.drives.push(drive(true));
        assert!(s.unload_due());
        s.drives[1].index = None;
        assert!(!s.unload_due());
        assert!(s.used());
        assert!(s.wake_requested);
        assert!(!s.unload_due());
    }

    #[test]
    fn list_dir_and_usn_work_without_admin() {
        let mut buf = vec![0u64; 8192];
        let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
        let home = std::env::var("USERPROFILE").unwrap();
        let entries = list_dir(&home, bytes).expect("lists USERPROFILE");
        assert!(!entries.is_empty());
        assert!(dir_file_id(&home) != 0);

        let letter = home.chars().next().unwrap();
        if let Some(j) = usn_query(letter) {
            assert!(j.id != 0);
            let probe_dir = PathBuf::from(&home).join(format!("smooth_flux_usn_test_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&probe_dir);
            std::fs::create_dir_all(&probe_dir).unwrap();
            let probe_dir_s = probe_dir.to_string_lossy().into_owned();
            let expected_frn = dir_file_id(&probe_dir_s);
            assert!(expected_frn != 0);

            // Confirm FILE_ID_BOTH_DIR_INFO.FileId matches GetFileInformationByHandle FRN.
            let listed = list_dir(&home, bytes).unwrap();
            let dir_name = probe_dir.file_name().unwrap().to_string_lossy();
            let entry = listed.iter().find(|e| e.name == dir_name).expect("probe dir listed");
            assert_eq!(entry.file_id, expected_frn, "FILE_ID_BOTH_DIR_INFO FileId must match handle FRN");

            // Create a file inside probe_dir and verify unprivileged USN reports probe_dir's FRN.
            let before = usn_query(letter).unwrap();
            let probe_file = probe_dir.join("invoice_check.pdf");
            std::fs::write(&probe_file, b"ok").unwrap();
            let after = usn_query(letter).unwrap();
            let dirty = usn_read_dirty_parents(letter, before.id, before.next_usn, after.next_usn);
            let _ = std::fs::remove_dir_all(&probe_dir);
            let dirty = dirty.expect("unprivileged USN read should succeed across file creation");
            assert!(dirty.contains(&expected_frn), "USN dirty parents must include probe_dir FRN ({expected_frn:#x}), got {dirty:?}");
        }
    }
}

pub use changes::{Watch, watch};
mod changes {
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use windows::core::*;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};

/// Somebody watches a folder for as long as this is kept.
pub struct Watch(Arc<OwnedHandle>);
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(HANDLE(self.0.as_raw_handle()));
        }
    }
}
/// Reports whenever something in a folder is written, renamed or deleted; sleeps in between.
pub fn watch(dir: &std::path::Path, mut post: impl FnMut() + Send + 'static) -> Option<Watch> {
    let end = Arc::new(unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None).ok()?.0) });
    let (dir, kept) = (HSTRING::from(dir.as_os_str()), Watch(end.clone()));
    crate::util::thread("files-watch", move || unsafe {
        let Ok(h) = FindFirstChangeNotificationW(&dir, false, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE) else { return };
        while WaitForMultipleObjects(&[HANDLE(end.as_raw_handle()), h], false, INFINITE).0 == WAIT_OBJECT_0.0 + 1 {
            // Asked for again first, so that nothing is missed in between.
            let more = FindNextChangeNotification(h).is_ok();
            post();
            if !more {
                break;
            }
        }
        let _ = FindCloseChangeNotification(h);
    });
    Some(kept)
}
}
