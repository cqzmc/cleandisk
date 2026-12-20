mod media;
mod wpd;

use self::wpd::{CancelHandle, Com, Device, Object, SiblingStub};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, Response};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

type Result<T> = std::result::Result<T, String>;
const ROOTS: &[&str] = &[
    "dcim",
    "pictures",
    "movies",
    "download",
    "downloads",
    "documents",
    "music",
    "podcasts",
    "recordings",
    "ringtones",
    "bluetooth",
    "audiobooks",
    "alarms",
    "notifications",
    "screenshots",
    "screenrecordings",
    "sounds",
];
const VIDEO_THUMBNAIL_LIMIT: u64 = 512 * 1024 * 1024;
const INLINE_VIDEO_THUMBNAIL_LIMIT: u64 = 32 * 1024 * 1024;
const HIGH_RES_VIDEO_THUMBNAIL_LIMIT: u64 = 64 * 1024 * 1024;
const THUMB_CACHE_MAX_FILES: usize = 500;
const THUMB_CACHE_MAX_BYTES: u64 = 48 * 1024 * 1024;
const THUMB_CACHE_MAX_ENTRY_BYTES: u64 = 2 * 1024 * 1024;
const AUDIO_PREVIEW_LIMIT: u64 = 48 * 1024 * 1024;
const FULL_READ_LIMIT: u64 = 64 * 1024;
const HASH_PREFIX: u64 = 4 * 1024;
const MAX_OBJECTS: usize = 150_000;
const SAMPLE_CACHE_LIMIT: u64 = 24 * 1024 * 1024;
const IMAGE_CACHE_LIMIT: u64 = 24 * 1024 * 1024;
const HISTORY_CACHE_LIMIT: u64 = 512 * 1024;
const LARGE_VIDEO_THRESHOLD: u64 = 50 * 1024 * 1024;
const OLD_LARGE_THRESHOLD: u64 = 5 * 1024 * 1024;
const DUP_THRESHOLD_100K: u64 = 100 * 1024;
const DUP_THRESHOLD_1M: u64 = 1024 * 1024;
const DUP_THRESHOLD_10M: u64 = 10 * 1024 * 1024;

#[derive(Default)]
pub struct AndroidState {
    busy: Mutex<()>,
    transfers: Mutex<()>,
    scanning: AtomicBool,
    cancel: AtomicBool,
    active_device: Mutex<Option<CancelHandle>>,
    latest: Mutex<Option<Arc<Scan>>>,
    samples: Mutex<SampleCache>,
    images: Mutex<ImageCache>,
}

struct ActiveDeviceGuard<'a>(&'a Mutex<Option<CancelHandle>>);

impl<'a> ActiveDeviceGuard<'a> {
    fn register(slot: &'a Mutex<Option<CancelHandle>>, device: &Device) -> Self {
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(device.cancel_handle());
        }
        Self(slot)
    }
}

impl Drop for ActiveDeviceGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = None;
        }
    }
}

fn save_json_atomic<T: Serialize>(path: &Path, prefix: &str, value: &T) -> Result<()> {
    let folder = path.parent().ok_or("File cache folder unavailable.")?;
    fs::create_dir_all(folder).map_err(message)?;
    require_plain_directory(folder)?;
    let temp = folder.join(format!("{prefix}-{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(message)?;
        let mut writer = std::io::BufWriter::new(file);
        serde_json::to_writer(&mut writer, value).map_err(message)?;
        writer.flush().map_err(message)?;
        drop(writer);
        fs::rename(&temp, path).map_err(message)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[derive(Default, Deserialize, Serialize)]
struct SampleCache {
    storage: String,
    hashes: HashMap<String, String>,
}

impl SampleCache {
    fn load(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        if file.metadata().ok()?.len() > SAMPLE_CACHE_LIMIT {
            return None;
        }
        let cache: Self = serde_json::from_reader(file.take(SAMPLE_CACHE_LIMIT)).ok()?;
        (cache.hashes.len() <= MAX_OBJECTS).then_some(cache)
    }

    fn save(&self, path: &Path) -> Result<()> {
        save_json_atomic(path, "android-samples", self)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct ImageCache {
    storage: String,
    signatures: HashMap<String, media::ImageSignature>,
}

impl ImageCache {
    fn load(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        if file.metadata().ok()?.len() > IMAGE_CACHE_LIMIT {
            return None;
        }
        let cache: Self = serde_json::from_reader(file.take(IMAGE_CACHE_LIMIT)).ok()?;
        (cache.signatures.len() <= MAX_OBJECTS).then_some(cache)
    }

    fn save(&self, path: &Path) -> Result<()> {
        save_json_atomic(path, "android-images", self)
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct AndroidHistoryEntry {
    scanned_at: String,
    capacity: Option<u64>,
    free: Option<u64>,
    used_bytes: Option<u64>,
    scanned_bytes: u64,
    scanned_files: usize,
    folders: BTreeMap<String, u64>,
}

#[derive(Default, Deserialize, Serialize)]
struct AndroidHistoryStore {
    devices: HashMap<String, AndroidHistoryEntry>,
}

impl AndroidHistoryStore {
    fn load(path: &Path) -> Self {
        let Ok(file) = File::open(path) else {
            return Self::default();
        };
        if file
            .metadata()
            .is_ok_and(|meta| meta.len() > HISTORY_CACHE_LIMIT)
        {
            return Self::default();
        }
        serde_json::from_reader(file.take(HISTORY_CACHE_LIMIT)).unwrap_or_default()
    }

    fn save(&self, path: &Path) -> Result<()> {
        save_json_atomic(path, "android-history", self)
    }
}

#[derive(Clone, Serialize)]
struct AndroidFolderDelta {
    folder: String,
    previous_bytes: u64,
    current_bytes: u64,
    delta_bytes: i64,
}

#[derive(Clone, Serialize)]
struct AndroidHistoryDiff {
    previous_at: String,
    used_delta_bytes: Option<i64>,
    scanned_delta_bytes: i64,
    files_delta: i64,
    top_growers: Vec<AndroidFolderDelta>,
    top_shrinkers: Vec<AndroidFolderDelta>,
}

#[derive(Clone, Serialize)]
struct SmartBucket {
    id: &'static str,
    files: usize,
    bytes: u64,
    deletable_files: usize,
    deletable_bytes: u64,
}

#[derive(Clone, Serialize)]
struct SocialSourceStat {
    id: &'static str,
    files: usize,
    bytes: u64,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct TransferProgress {
    stage: &'static str,
    path: String,
    completed: usize,
    total: usize,
    bytes_done: u64,
    bytes_total: u64,
    speed_bps: u64,
    elapsed_ms: u64,
}

#[derive(Default, Serialize)]
pub(crate) struct ArchiveResult {
    archived: usize,
    reused: usize,
    removed: usize,
    bytes_archived: u64,
    freed: u64,
    target_dir: String,
    cancelled: bool,
    stopped: Option<String>,
    removed_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_scan: Option<Arc<Scan>>,
}

struct ScanStream<'a> {
    stream: wpd::DeviceStream,
    _transfer: MutexGuard<'a, ()>,
}

impl Read for ScanStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream.read(buf)
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct Phone {
    id: String,
    name: String,
    model: String,
    manufacturer: String,
    capacity: Option<u64>,
    free: Option<u64>,
}

impl Phone {
    fn new(id: String, device: &Device, storage: &wpd::Storage) -> Self {
        Self {
            id,
            name: if device.name.is_empty() {
                "Phone".into()
            } else {
                device.name.clone()
            },
            model: device.model.clone(),
            manufacturer: device.manufacturer.clone(),
            capacity: storage.capacity,
            free: storage.free,
        }
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct Entry {
    key: String,
    path: String,
    bytes: u64,
    kind: &'static str,
    deletable: bool,
    folder: String,
    time: Option<String>,
    #[serde(skip)]
    time_modified: bool,
    #[serde(skip)]
    parts: Vec<String>,
    #[serde(skip)]
    folder_persistents: Vec<String>,
    #[serde(skip)]
    persistent: String,
    #[serde(skip)]
    object_id: String,
}

#[derive(Clone, Serialize)]
struct DuplicateGroup {
    hash: String,
    files: Vec<Entry>,
}

#[derive(Clone, Default, Serialize)]
struct Usage {
    files: u64,
    bytes: u64,
}

#[derive(Default, Serialize)]
pub(crate) struct AndroidProgress {
    stage: &'static str,
    path: String,
    elapsed_ms: u64,
    files: usize,
    directories: usize,
    bytes: u64,
    completed: usize,
    total: Option<usize>,
    folders: BTreeMap<String, Usage>,
    rows: Vec<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inventory: Option<Arc<Scan>>,
}

struct AndroidPulse {
    start: Instant,
    last: Option<Instant>,
    channel: Option<Channel<AndroidProgress>>,
}

impl AndroidPulse {
    fn new(channel: Option<Channel<AndroidProgress>>) -> Self {
        Self {
            start: Instant::now(),
            last: None,
            channel,
        }
    }

    fn send(&mut self, force: bool, snapshot: impl FnOnce() -> AndroidProgress) {
        let Some(channel) = &self.channel else {
            return;
        };
        let now = Instant::now();
        if !force
            && self
                .last
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(180))
        {
            return;
        }
        self.last = Some(now);
        let mut progress = snapshot();
        progress.elapsed_ms = now.duration_since(self.start).as_millis() as u64;
        let _ = channel.send(progress);
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct Scan {
    id: String,
    capacity: Option<u64>,
    free: Option<u64>,
    folders: BTreeMap<String, Usage>,
    categories: BTreeMap<String, Usage>,
    largest: Vec<Entry>,
    duplicates: Vec<DuplicateGroup>,
    duplicate_scan: bool,
    duplicate_scope: String,
    duplicate_min_bytes: u64,
    duplicate_candidates: usize,
    duplicate_candidates_100k: usize,
    duplicate_candidates_1m: usize,
    duplicate_candidates_10m: usize,
    deletable_bytes: u64,
    deletable_files: usize,
    screenshots_bytes: u64,
    screenshots_files: usize,
    old_files_bytes: u64,
    old_files_count: usize,
    buckets: Vec<SmartBucket>,
    social_sources: Vec<SocialSourceStat>,
    history_diff: Option<AndroidHistoryDiff>,
    compared: usize,
    unreadable: usize,
    months: Vec<String>,
    #[serde(skip)]
    files: Vec<Entry>,
    skipped: u64,
    #[serde(skip)]
    phone: Phone,
    #[serde(skip)]
    storage: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Backup {
    id: String,
    device: String,
    original: String,
    bytes: u64,
    hash: String,
    created: String,
    #[serde(skip_deserializing, default)]
    removed: bool,
}

#[derive(Default, Serialize)]
pub(crate) struct CleanupResult {
    removed: usize,
    freed: u64,
    cancelled: bool,
    stopped: Option<String>,
    removed_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_scan: Option<Arc<Scan>>,
}

fn message(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.ends_with([' ', '.'])
        && !name
            .chars()
            .any(|ch| ch.is_control() || "/\\:<>\"|?*".contains(ch))
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map_or("", |(_, ext)| ext)
        .to_ascii_lowercase()
}

fn file_kind(name: &str) -> &'static str {
    match extension(name).as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "avif" | "heic" | "heif" | "dng"
        | "tif" | "tiff" => "image",
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "3gp" => "video",
        "mp3" | "m4a" | "wav" | "flac" | "ogg" | "opus" | "aac" | "amr" | "wma" => "audio",
        "pdf" | "txt" | "md" | "csv" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt"
        | "ods" | "epub" => "document",
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" => "archive",
        "iso" => "disk_image",
        "apk" | "apks" | "xapk" => "installer",
        _ => "other",
    }
}

fn protected_folder(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "android"
            | "data"
            | "obb"
            | "system"
            | "system_ext"
            | "vendor"
            | "product"
            | "oem"
            | "app"
            | "apps"
            | "appdata"
            | "cache"
            | "databases"
            | "backup"
            | "backups"
            | "private"
            | "secure"
            | "tencent"
            | "wechat"
            | "weixin"
            | "micromsg"
            | "qq"
            | "wxwork"
            | "whatsapp"
            | "telegram"
            | "signal"
            | "dingtalk"
            | "feishu"
            | "miui"
            | "huawei"
            | "honor"
            | "coloros"
            | "oppo"
            | "vivo"
            | "samsung"
    ) || name.split_once('.').is_some_and(|(prefix, rest)| {
        !rest.is_empty()
            && matches!(
                prefix,
                "com" | "org" | "net" | "io" | "cn" | "me" | "app" | "gov" | "edu"
            )
    })
}

fn safe_path(parts: &[String]) -> bool {
    let Some((name, folders)) = parts.split_last() else {
        return false;
    };
    safe_name(name)
        && folders
            .iter()
            .all(|part| safe_name(part) && !protected_folder(part))
}

fn cleanup_path(parts: &[String]) -> bool {
    if parts.len() < 2
        || !safe_path(parts)
        || !ROOTS.contains(&parts[0].to_ascii_lowercase().as_str())
    {
        return false;
    }
    let name = parts.last().expect("safe_path checks the filename");
    if name.encode_utf16().count() > 200 {
        return false;
    }
    if parts[0].eq_ignore_ascii_case("sounds") {
        return file_kind(name) == "audio";
    }
    match file_kind(name) {
        "other" => false,
        "installer" => matches!(
            parts[0].to_ascii_lowercase().as_str(),
            "download" | "downloads" | "bluetooth"
        ),
        _ => true,
    }
}

fn companion_stem(name: &str) -> String {
    let (stem, _) = name.rsplit_once('.').unwrap_or((name, ""));
    let stem = stem.strip_prefix('.').unwrap_or(stem);
    if matches!(file_kind(stem), "image" | "video") {
        stem.rsplit_once('.')
            .map_or(stem, |(name, _)| name)
            .to_lowercase()
    } else {
        stem.to_lowercase()
    }
}

fn companion_parts(
    item_id: &str,
    item_name: &str,
    sibling_id: &str,
    sibling_name: &str,
    sibling_folder: bool,
) -> bool {
    if item_id == sibling_id
        || sibling_folder
        || companion_stem(item_name) != companion_stem(sibling_name)
    {
        return false;
    }
    let kinds = (file_kind(item_name), file_kind(sibling_name));
    matches!(
        extension(sibling_name).as_str(),
        "aae" | "xmp" | "thm" | "lrv" | "srt" | "vtt" | "lrc" | "cue"
    ) || matches!(kinds, ("image", "video") | ("video", "image"))
}

fn companion(item: &Object, sibling: &Object) -> bool {
    companion_parts(
        &item.id,
        &item.name,
        &sibling.id,
        &sibling.name,
        sibling.folder,
    )
}

fn eligible_with_stubs<'a>(
    item: &Object,
    parts: &[String],
    mut siblings: impl Iterator<Item = &'a SiblingStub>,
) -> bool {
    !item.folder
        && !item.functional
        && !item.protected
        && item.deletable
        && !item.persistent.is_empty()
        && item.size.is_some_and(|size| size > 0)
        && cleanup_path(parts)
        && !siblings.any(|sibling| {
            companion_parts(
                &item.id,
                &item.name,
                &sibling.id,
                &sibling.name,
                sibling.folder,
            )
        })
}

fn eligible<'a>(
    item: &Object,
    parts: &[String],
    mut siblings: impl Iterator<Item = &'a Object>,
) -> bool {
    !item.folder
        && !item.functional
        && !item.protected
        && item.deletable
        && !item.persistent.is_empty()
        && item.size.is_some_and(|size| size > 0)
        && cleanup_path(parts)
        && !siblings.any(|sibling| companion(item, sibling))
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Scan cancelled.".into());
    }
    Ok(())
}

fn hash_reader_progress(
    reader: impl Read,
    expected: u64,
    mut target: impl Write,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u64),
) -> Result<String> {
    let mut reader = reader.take(expected.saturating_add(1));
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0; 256 * 1024];
    let mut count = 0;
    loop {
        check_cancel(cancel)?;
        let size = reader.read(&mut buf).map_err(|err| {
            if cancel.load(Ordering::Relaxed) {
                "Scan cancelled.".to_string()
            } else {
                message(err)
            }
        })?;
        check_cancel(cancel)?;
        if size == 0 {
            break;
        }
        count += size as u64;
        if count > expected {
            return Err("The file size changed.".into());
        }
        hasher.update(&buf[..size]);
        target.write_all(&buf[..size]).map_err(message)?;
        on_chunk(size as u64);
    }
    if count != expected {
        return Err("The complete file could not be read.".into());
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn hash_reader(
    reader: impl Read,
    expected: u64,
    target: impl Write,
    cancel: &AtomicBool,
) -> Result<String> {
    hash_reader_progress(reader, expected, target, cancel, |_| {})
}

fn count_duplicate_candidates(files: &[Entry], min_bytes: u64) -> usize {
    let mut counts = HashMap::<u64, usize>::new();
    for entry in files
        .iter()
        .filter(|entry| entry.bytes > 0 && entry.bytes >= min_bytes)
    {
        *counts.entry(entry.bytes).or_insert(0) += 1;
    }
    counts.into_values().filter(|count| *count > 1).sum()
}

fn is_screenshot_entry(entry: &Entry) -> bool {
    if entry.kind != "image" {
        return false;
    }
    let lower = entry.path.to_ascii_lowercase();
    lower.contains("screenshots/")
        || lower.starts_with("screenshots/")
        || entry
            .parts
            .last()
            .is_some_and(|name| name.to_ascii_lowercase().starts_with("screenshot"))
}

fn is_older_than_days(entry: &Entry, cutoff_iso: &str) -> bool {
    entry
        .time
        .as_deref()
        .is_some_and(|time| time.len() >= 10 && &time[..10] < cutoff_iso)
}

fn is_screen_recording(entry: &Entry) -> bool {
    if entry.kind != "video" {
        return false;
    }
    let lower = entry.path.to_ascii_lowercase();
    let name = entry
        .parts
        .last()
        .map(|part| part.to_ascii_lowercase())
        .unwrap_or_default();
    lower.contains("screenrecordings/")
        || lower.starts_with("screenrecordings/")
        || lower.contains("screenrecord/")
        || lower.contains("录屏/")
        || name.starts_with("svid_")
        || name.starts_with("screenrecord")
        || name.starts_with("screen_recording")
        || name.starts_with("screen-")
}

fn social_app_source(entry: &Entry) -> Option<&'static str> {
    if is_screenshot_entry(entry) {
        return None;
    }
    let dirs = if entry.parts.len() > 1 {
        &entry.parts[..entry.parts.len() - 1]
    } else {
        &[][..]
    };
    let name = entry
        .parts
        .last()
        .map(|part| part.to_ascii_lowercase())
        .unwrap_or_default();

    for seg in dirs {
        let low = seg.to_ascii_lowercase();
        if low.contains("douyin") || low.contains("aweme") || seg.contains("抖音") {
            return Some("douyin");
        }
        if low == "qq_images"
            || low == "qqfile_recv"
            || low == "qq_favorite"
            || low == "tim_images"
            || low.starts_with("qq_")
        {
            return Some("qq");
        }
        if low.contains("xiaohongshu")
            || low == "xhs"
            || low.contains("redbook")
            || seg.contains("小红书")
        {
            return Some("xiaohongshu");
        }
        if low.contains("weibo") || low == "sina" || seg.contains("微博") {
            return Some("weibo");
        }
        if low.contains("bilibili") || low == "bili" || seg.contains("哔哩") {
            return Some("bilibili");
        }
        if low.contains("kuaishou") || low == "gifshow" || seg.contains("快手") {
            return Some("kuaishou");
        }
        if low.contains("taobao") || low.contains("tb_") || seg.contains("淘宝") {
            return Some("taobao");
        }
        if low.contains("zhihu") || seg.contains("知乎") {
            return Some("zhihu");
        }
        if low == "news_article" || low.contains("toutiao") {
            return Some("toutiao");
        }
    }

    if name.starts_with("mmexport") || name.starts_with("wx_camera_") {
        return Some("wechat_export");
    }
    if name.starts_with("tb_image_share_") {
        return Some("taobao");
    }
    if name.starts_with("qq_") || name.starts_with("tim_") {
        return Some("qq");
    }
    None
}

fn matches_bucket(entry: &Entry, bucket: &str, cutoff_180d: &str) -> bool {
    match bucket {
        "" => true,
        "large_video" => entry.kind == "video" && entry.bytes >= LARGE_VIDEO_THRESHOLD,
        "screenshots" => is_screenshot_entry(entry),
        "screen_recordings" => is_screen_recording(entry),
        "social_media" => social_app_source(entry).is_some(),
        "installers" => entry.kind == "installer",
        "recordings" => entry.kind == "audio",
        "old_large" => entry.bytes >= OLD_LARGE_THRESHOLD && is_older_than_days(entry, cutoff_180d),
        _ => true,
    }
}

fn compute_buckets_and_social(
    files: &[Entry],
    cutoff_180d: &str,
) -> (Vec<SmartBucket>, Vec<SocialSourceStat>) {
    const BUCKET_IDS: &[&str] = &[
        "large_video",
        "social_media",
        "screenshots",
        "screen_recordings",
        "recordings",
        "installers",
        "old_large",
    ];
    let mut bucket_map: HashMap<&'static str, SmartBucket> = BUCKET_IDS
        .iter()
        .map(|&id| {
            (
                id,
                SmartBucket {
                    id,
                    files: 0,
                    bytes: 0,
                    deletable_files: 0,
                    deletable_bytes: 0,
                },
            )
        })
        .collect();
    let mut social_map: HashMap<&'static str, SocialSourceStat> = HashMap::new();

    for entry in files {
        for &id in BUCKET_IDS {
            if matches_bucket(entry, id, cutoff_180d) {
                if let Some(bucket) = bucket_map.get_mut(id) {
                    bucket.files += 1;
                    bucket.bytes = bucket.bytes.saturating_add(entry.bytes);
                    if entry.deletable {
                        bucket.deletable_files += 1;
                        bucket.deletable_bytes = bucket.deletable_bytes.saturating_add(entry.bytes);
                    }
                }
            }
        }
        if let Some(src) = social_app_source(entry) {
            let stat = social_map.entry(src).or_insert(SocialSourceStat {
                id: src,
                files: 0,
                bytes: 0,
            });
            stat.files += 1;
            stat.bytes = stat.bytes.saturating_add(entry.bytes);
        }
    }

    let buckets = BUCKET_IDS
        .iter()
        .filter_map(|id| bucket_map.remove(id))
        .filter(|bucket| bucket.files > 0)
        .collect();
    let mut social_sources: Vec<_> = social_map.into_values().collect();
    social_sources.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.id.cmp(b.id)));
    (buckets, social_sources)
}

fn storage_fingerprint(scan: &Scan) -> String {
    if scan.storage.is_empty() {
        String::new()
    } else {
        blake3::hash(format!("{}\0{}", scan.phone.id.to_ascii_lowercase(), scan.storage).as_bytes())
            .to_hex()
            .to_string()
    }
}

fn anonymized_history_folders(folders: &BTreeMap<String, Usage>) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::<String, u64>::new();
    for (name, usage) in folders {
        let key = if name == "." || ROOTS.iter().any(|root| name.eq_ignore_ascii_case(root)) {
            name.clone()
        } else {
            "__custom__".to_string()
        };
        let entry = out.entry(key).or_insert(0);
        *entry = entry.saturating_add(usage.bytes);
    }
    out
}

fn update_android_history(scan: &Scan, path: &Path) -> Option<AndroidHistoryDiff> {
    let fp = storage_fingerprint(scan);
    if fp.is_empty() {
        return None;
    }
    let mut store = AndroidHistoryStore::load(path);
    let scanned_bytes: u64 = scan.folders.values().map(|u| u.bytes).sum();
    let used_bytes = match (scan.capacity, scan.free) {
        (Some(cap), Some(free)) => Some(cap.saturating_sub(free)),
        _ => None,
    };
    let current = AndroidHistoryEntry {
        scanned_at: chrono::Utc::now().to_rfc3339(),
        capacity: scan.capacity,
        free: scan.free,
        used_bytes,
        scanned_bytes,
        scanned_files: scan.files.len(),
        folders: anonymized_history_folders(&scan.folders),
    };
    let diff = store.devices.get(&fp).map(|prev| {
        let mut all_keys = HashSet::new();
        all_keys.extend(prev.folders.keys().cloned());
        all_keys.extend(current.folders.keys().cloned());
        let mut growers = Vec::new();
        let mut shrinkers = Vec::new();
        for key in all_keys {
            let before = prev.folders.get(&key).copied().unwrap_or(0);
            let after = current.folders.get(&key).copied().unwrap_or(0);
            let delta = after as i128 - before as i128;
            let delta_i64 = delta.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
            if delta_i64 >= 1024 * 1024 {
                growers.push(AndroidFolderDelta {
                    folder: key,
                    previous_bytes: before,
                    current_bytes: after,
                    delta_bytes: delta_i64,
                });
            } else if delta_i64 <= -(1024 * 1024) {
                shrinkers.push(AndroidFolderDelta {
                    folder: key,
                    previous_bytes: before,
                    current_bytes: after,
                    delta_bytes: delta_i64,
                });
            }
        }
        growers.sort_by_key(|entry| std::cmp::Reverse(entry.delta_bytes));
        growers.truncate(4);
        shrinkers.sort_by_key(|entry| entry.delta_bytes);
        shrinkers.truncate(2);
        let used_delta = match (prev.used_bytes, current.used_bytes) {
            (Some(before), Some(after)) => Some((after as i128 - before as i128) as i64),
            _ => None,
        };
        AndroidHistoryDiff {
            previous_at: prev.scanned_at.clone(),
            used_delta_bytes: used_delta,
            scanned_delta_bytes: (current.scanned_bytes as i128 - prev.scanned_bytes as i128)
                as i64,
            files_delta: current.scanned_files as i64 - prev.scanned_files as i64,
            top_growers: growers,
            top_shrinkers: shrinkers,
        }
    });
    if store.devices.len() >= 16 && !store.devices.contains_key(&fp) {
        if let Some(oldest_key) = store
            .devices
            .iter()
            .min_by(|a, b| a.1.scanned_at.cmp(&b.1.scanned_at))
            .map(|(k, _)| k.clone())
        {
            store.devices.remove(&oldest_key);
        }
    }
    store.devices.insert(fp, current);
    let _ = store.save(path);
    diff
}

#[allow(clippy::too_many_arguments)]
fn scan_device(
    device_id: String,
    find_duplicates: bool,
    cancel: &AtomicBool,
    active_device: Option<&Mutex<Option<CancelHandle>>>,
    pulse: &mut AndroidPulse,
    cache: &mut SampleCache,
    transfers: &Mutex<()>,
    publish_inventory: impl FnOnce(Arc<Scan>) -> Result<()>,
) -> Result<Scan> {
    pulse.send(true, || AndroidProgress {
        stage: "opening",
        ..Default::default()
    });
    let _com = Com::init()?;
    let inventory_transfer = transfers.lock().map_err(message)?;
    check_cancel(cancel)?;
    if !wpd::usb_devices()?
        .iter()
        .any(|id| id.eq_ignore_ascii_case(&device_id))
    {
        return Err("Phone USB storage is unavailable.".into());
    }
    let device = Device::open(&device_id, false)?;
    let _active_guard = active_device.map(|slot| ActiveDeviceGuard::register(slot, &device));
    check_cancel(cancel)?;
    let storage = device.internal_storage()?;
    let phone = Phone::new(device_id, &device, &storage);
    let mut folders = BTreeMap::<String, Usage>::new();
    let mut files = Vec::<Entry>::new();
    let mut skipped = 0_u64;
    let mut seen = HashSet::new();
    let mut bytes_seen = 0_u64;
    let mut directories = 0_usize;
    let key_prefix = Uuid::new_v4().simple().to_string();
    let mut next_key = 0_u64;
    let mut pending = vec![(
        storage.id.clone(),
        Vec::<String>::new(),
        Vec::<String>::new(),
    )];

    struct QueuedSmallFolder {
        parent: String,
        prefix: Vec<String>,
        folder_persistents: Vec<String>,
        ids: Vec<String>,
    }
    let mut small_folders: Vec<QueuedSmallFolder> = Vec::new();
    let mut small_id_count: usize = 0;

    #[allow(clippy::too_many_arguments)]
    fn process_folder_objects(
        prefix: Vec<String>,
        folder_persistents: Vec<String>,
        objects: Vec<Object>,
        storage_persistent: &str,
        key_prefix: &str,
        next_key: &mut u64,
        pending: &mut Vec<(String, Vec<String>, Vec<String>)>,
        folders: &mut BTreeMap<String, Usage>,
        files: &mut Vec<Entry>,
        skipped: &mut u64,
        seen: &mut HashSet<String>,
        bytes_seen: &mut u64,
        directories: &mut usize,
        pulse: &mut AndroidPulse,
    ) -> Result<()> {
        *directories += 1;
        let path = prefix.join("/");
        let begin = files.len();
        let review_siblings = prefix
            .first()
            .is_some_and(|folder| ROOTS.iter().any(|root| folder.eq_ignore_ascii_case(root)))
            && !storage_persistent.is_empty();
        let mut siblings = HashMap::<String, Vec<SiblingStub>>::new();
        let mut eligible_candidates = HashMap::<String, Object>::new();

        pulse.send(false, || AndroidProgress {
            stage: "inventory",
            path: path.clone(),
            files: files.len(),
            directories: *directories,
            bytes: *bytes_seen,
            folders: folders.clone(),
            rows: files.iter().rev().take(25).cloned().collect(),
            ..Default::default()
        });

        for item in objects {
            if seen.len() >= MAX_OBJECTS {
                return Err("The phone exceeds the scan limit.".into());
            }
            if !seen.insert(item.id.clone()) {
                return Err("The phone returned a repeated object identifier.".into());
            }
            if review_siblings && !item.folder {
                siblings
                    .entry(companion_stem(&item.name))
                    .or_default()
                    .push(SiblingStub {
                        id: item.id.clone(),
                        name: item.name.clone(),
                        parent: item.parent.clone(),
                        folder: false,
                    });
            }
            if item.protected
                || !safe_name(&item.name)
                || item.functional
                || (item.folder && protected_folder(&item.name))
            {
                *skipped += 1;
                continue;
            }
            let mut parts = prefix.clone();
            parts.push(item.name.clone());
            if item.folder {
                if parts.len() < 24 {
                    let mut next_persistents = folder_persistents.clone();
                    next_persistents.push(item.persistent.clone());
                    pending.push((item.id, parts, next_persistents));
                } else {
                    *skipped += 1;
                }
                continue;
            }
            let Some(bytes) = item.size else {
                *skipped += 1;
                continue;
            };
            let folder = if parts.len() == 1 {
                ".".into()
            } else {
                parts[0].clone()
            };
            let usage = folders.entry(folder.clone()).or_default();
            usage.files += 1;
            usage.bytes = usage.bytes.saturating_add(bytes);
            *bytes_seen = bytes_seen.saturating_add(bytes);
            let id = item.id.clone();
            let entry_time = item.time.clone();
            let time_modified = item.time_modified;
            let persistent = item.persistent.clone();
            let name_for_kind = item.name.clone();
            if review_siblings && item.deletable && !item.persistent.is_empty() && bytes > 0 {
                eligible_candidates.insert(id.clone(), item);
            }
            *next_key += 1;
            files.push(Entry {
                key: format!("{key_prefix}-{:x}", *next_key),
                path: parts.join("/"),
                bytes,
                kind: file_kind(&name_for_kind),
                deletable: false,
                folder,
                time: entry_time,
                time_modified,
                parts,
                folder_persistents: folder_persistents.clone(),
                persistent,
                object_id: id,
            });
        }

        if prefix.is_empty() {
            // Display familiar folders first without excluding custom folders from the inventory.
            pending.sort_by_key(|(_, parts, _)| {
                std::cmp::Reverse(
                    ROOTS
                        .iter()
                        .position(|root| parts[0].eq_ignore_ascii_case(root))
                        .unwrap_or(usize::MAX),
                )
            });
        }
        if review_siblings && !eligible_candidates.is_empty() {
            for entry in &mut files[begin..] {
                let Some(item) = eligible_candidates.get(&entry.object_id) else {
                    continue;
                };
                let name = entry
                    .parts
                    .last()
                    .expect("file entry always contains its name");
                let peers = &siblings[&companion_stem(name)];
                entry.deletable = eligible_with_stubs(item, &entry.parts, peers.iter())
                    && peers
                        .iter()
                        .filter(|peer| peer.name.eq_ignore_ascii_case(&item.name))
                        .count()
                        == 1;
            }
        }
        pulse.send(false, || AndroidProgress {
            stage: "inventory",
            path,
            files: files.len(),
            directories: *directories,
            bytes: *bytes_seen,
            folders: folders.clone(),
            rows: files.iter().rev().take(25).cloned().collect(),
            ..Default::default()
        });
        Ok(())
    }

    loop {
        check_cancel(cancel)?;
        if let Some((parent, prefix, folder_persistents)) = pending.pop() {
            let ids = device.child_ids_cancellable(&parent, cancel)?;
            if ids.is_empty() {
                directories += 1;
                continue;
            }
            if prefix.is_empty() || ids.len() >= 16 {
                let mut objs = Vec::with_capacity(ids.len());
                device.scan_folder_ids(&parent, &ids, cancel, |obj| {
                    objs.push(obj);
                    Ok(())
                })?;
                process_folder_objects(
                    prefix,
                    folder_persistents,
                    objs,
                    &storage.persistent,
                    &key_prefix,
                    &mut next_key,
                    &mut pending,
                    &mut folders,
                    &mut files,
                    &mut skipped,
                    &mut seen,
                    &mut bytes_seen,
                    &mut directories,
                    pulse,
                )?;
            } else {
                small_id_count += ids.len();
                small_folders.push(QueuedSmallFolder {
                    parent,
                    prefix,
                    folder_persistents,
                    ids,
                });
                if small_id_count < wpd::BULK_BATCH_SIZE {
                    continue;
                }
            }
        } else if small_folders.is_empty() {
            break;
        }

        if small_id_count >= wpd::BULK_BATCH_SIZE
            || (pending.is_empty() && !small_folders.is_empty())
        {
            let mut all_ids = Vec::with_capacity(small_id_count);
            for folder in &small_folders {
                all_ids.extend(folder.ids.iter().cloned());
            }
            let mut fetched = device.fetch_objects_batch(&all_ids, cancel)?;
            for folder in small_folders.drain(..) {
                check_cancel(cancel)?;
                let mut objs = Vec::with_capacity(folder.ids.len());
                for id in &folder.ids {
                    let obj = match fetched.remove(id) {
                        Some(o) => o,
                        None => device.object(id)?,
                    };
                    if obj.parent != folder.parent {
                        return Err("The reported parent changed. Scan the phone again.".into());
                    }
                    objs.push(obj);
                }
                process_folder_objects(
                    folder.prefix,
                    folder.folder_persistents,
                    objs,
                    &storage.persistent,
                    &key_prefix,
                    &mut next_key,
                    &mut pending,
                    &mut folders,
                    &mut files,
                    &mut skipped,
                    &mut seen,
                    &mut bytes_seen,
                    &mut directories,
                    pulse,
                )?;
            }
            small_id_count = 0;
        }
    }
    let mut identities = HashMap::new();
    for entry in &files {
        if !entry.persistent.is_empty() {
            *identities.entry(entry.persistent.clone()).or_insert(0) += 1;
        }
    }
    for entry in &mut files {
        if identities
            .get(&entry.persistent)
            .is_some_and(|count| *count > 1)
        {
            entry.deletable = false;
        }
    }
    files.sort_unstable_by(|left, right| {
        right
            .bytes
            .cmp(&left.bytes)
            .then_with(|| left.path.cmp(&right.path))
    });
    let mut categories = BTreeMap::<String, Usage>::new();
    let mut deletable_bytes = 0_u64;
    let mut deletable_files = 0_usize;
    let mut screenshots_bytes = 0_u64;
    let mut screenshots_files = 0_usize;
    let mut old_files_bytes = 0_u64;
    let mut old_files_count = 0_usize;
    let cutoff_180d = (chrono::Local::now() - chrono::Duration::days(180))
        .format("%Y-%m-%d")
        .to_string();
    for entry in &files {
        let cat = categories.entry(entry.kind.to_string()).or_default();
        cat.files += 1;
        cat.bytes = cat.bytes.saturating_add(entry.bytes);
        if entry.deletable {
            deletable_files += 1;
            deletable_bytes = deletable_bytes.saturating_add(entry.bytes);
        }
        if is_screenshot_entry(entry) {
            screenshots_files += 1;
            screenshots_bytes = screenshots_bytes.saturating_add(entry.bytes);
        }
        if is_older_than_days(entry, &cutoff_180d) {
            old_files_count += 1;
            old_files_bytes = old_files_bytes.saturating_add(entry.bytes);
        }
    }
    let (buckets, social_sources) = compute_buckets_and_social(&files, &cutoff_180d);
    let duplicate_candidates = count_duplicate_candidates(&files, 0);
    let duplicate_candidates_100k = count_duplicate_candidates(&files, DUP_THRESHOLD_100K);
    let duplicate_candidates_1m = count_duplicate_candidates(&files, DUP_THRESHOLD_1M);
    let duplicate_candidates_10m = count_duplicate_candidates(&files, DUP_THRESHOLD_10M);
    let mut months: Vec<_> = files
        .iter()
        .filter_map(|entry| month_for(entry).map(str::to_string))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    months.sort_unstable_by(|left, right| right.cmp(left));
    let mut scan = Scan {
        id: Uuid::new_v4().to_string(),
        capacity: storage.capacity,
        free: storage.free,
        folders,
        categories,
        largest: files.iter().take(30).cloned().collect(),
        files,
        duplicates: Vec::new(),
        duplicate_scan: false,
        duplicate_scope: String::new(),
        duplicate_min_bytes: 0,
        duplicate_candidates,
        duplicate_candidates_100k,
        duplicate_candidates_1m,
        duplicate_candidates_10m,
        deletable_bytes,
        deletable_files,
        screenshots_bytes,
        screenshots_files,
        old_files_bytes,
        old_files_count,
        buckets,
        social_sources,
        history_diff: None,
        compared: 0,
        unreadable: 0,
        months,
        skipped,
        phone,
        storage: storage.persistent,
    };
    drop(inventory_transfer);
    if find_duplicates {
        let inventory = Arc::new(scan.clone());
        publish_inventory(inventory.clone())?;
        pulse.send(true, || AndroidProgress {
            stage: "sampling",
            files: scan.files.len(),
            directories,
            bytes: bytes_seen,
            inventory: Some(inventory),
            ..Default::default()
        });
        sync_sample_cache(&scan, cache);
        (scan.duplicates, scan.compared, scan.unreadable) = duplicate_groups(
            &scan.files,
            cancel,
            |file| {
                let transfer = transfers.lock().map_err(message)?;
                Ok(ScanStream {
                    stream: device.stream(&file.object_id, false)?,
                    _transfer: transfer,
                })
            },
            |stage, completed, total| {
                pulse.send(completed == 0, || AndroidProgress {
                    stage,
                    files: scan.files.len(),
                    directories,
                    bytes: bytes_seen,
                    completed,
                    total: Some(total),
                    ..Default::default()
                });
            },
            cache,
            true,
        )?;
        scan.duplicate_scan = true;
    }
    Ok(scan)
}

fn sync_sample_cache(scan: &Scan, cache: &mut SampleCache) {
    let storage = storage_fingerprint(scan);
    if storage != cache.storage || storage.is_empty() {
        *cache = SampleCache {
            storage,
            ..Default::default()
        };
    }
}

fn sync_image_cache(scan: &Scan, cache: &mut ImageCache) {
    let storage = storage_fingerprint(scan);
    if storage != cache.storage || storage.is_empty() {
        *cache = ImageCache {
            storage,
            ..Default::default()
        };
    }
}

fn duplicate_groups<R: Read>(
    files: &[Entry],
    cancel: &AtomicBool,
    open: impl Fn(&Entry) -> Result<R>,
    mut progress: impl FnMut(&'static str, usize, usize),
    cache: &mut SampleCache,
    prune_cache: bool,
) -> Result<(Vec<DuplicateGroup>, usize, usize)> {
    let mut sizes = BTreeMap::<u64, Vec<&Entry>>::new();
    for file in files.iter().filter(|entry| entry.bytes > 0) {
        sizes.entry(file.bytes).or_default().push(file);
    }
    sizes.retain(|_, group| group.len() > 1);
    let total = sizes.values().map(Vec::len).sum();
    let mut compared = 0;
    let mut unreadable = 0;
    let mut full = Vec::new();
    let mut next_hashes = HashMap::new();
    let mut matches = BTreeMap::<(u64, String), Vec<Entry>>::new();
    progress("sampling", 0, total);
    for (size, group) in sizes {
        let mut samples = HashMap::<String, Vec<(&Entry, bool)>>::new();
        let small = size <= FULL_READ_LIMIT;
        for file in group {
            check_cancel(cancel)?;
            let cache_key = file
                .time
                .as_ref()
                .filter(|_| file.time_modified && !file.persistent.is_empty())
                .map(|time| {
                    blake3::hash(format!("{}\0{size}\0{time}", file.persistent).as_bytes())
                        .to_hex()
                        .to_string()
                });
            let previous = cache_key
                .as_ref()
                .and_then(|key| cache.hashes.get(key))
                .cloned();
            let reused = previous.is_some();
            let hash = previous.map_or_else(
                || {
                    open(file).and_then(|mut stream| {
                        if small {
                            hash_reader(stream, size, std::io::sink(), cancel)
                        } else {
                            let mut prefix = [0; HASH_PREFIX as usize];
                            stream.read_exact(&mut prefix).map_err(message)?;
                            Ok(blake3::hash(&prefix).to_hex().to_string())
                        }
                    })
                },
                Ok,
            );
            match hash {
                Ok(hash) => {
                    if let Some(key) = cache_key {
                        if !reused && cache.hashes.len() < MAX_OBJECTS {
                            cache.hashes.insert(key.clone(), hash.clone());
                        }
                        if prune_cache {
                            next_hashes.insert(key, hash.clone());
                        }
                    }
                    samples
                        .entry(hash)
                        .or_default()
                        .push((file, small && !reused));
                }
                Err(_) => {
                    check_cancel(cancel)?;
                    unreadable += 1;
                }
            }
            compared += 1;
            progress("sampling", compared, total);
        }
        for (hash, peers) in samples.into_iter().filter(|(_, peers)| peers.len() > 1) {
            for (file, verified) in peers {
                if verified {
                    matches
                        .entry((size, hash.clone()))
                        .or_default()
                        .push(file.clone());
                } else {
                    full.push(file);
                }
            }
        }
    }
    if prune_cache {
        cache.hashes = next_hashes;
    }
    if !full.is_empty() {
        let total = full.len();
        progress("verifying", 0, total);
        for (index, file) in full.into_iter().enumerate() {
            check_cancel(cancel)?;
            match open(file)
                .and_then(|stream| hash_reader(stream, file.bytes, std::io::sink(), cancel))
            {
                Ok(hash) => matches
                    .entry((file.bytes, hash))
                    .or_default()
                    .push(file.clone()),
                Err(_) => {
                    check_cancel(cancel)?;
                    unreadable += 1;
                }
            }
            progress("verifying", index + 1, total);
        }
    }
    let duplicates = matches
        .into_iter()
        .rev()
        .filter_map(|((_, hash), mut files)| {
            // Keep one row per persistent file, even if the device returns several handles for it.
            files.sort_by(|left, right| left.path.cmp(&right.path));
            let mut seen = HashSet::new();
            files.retain(|file| file.persistent.is_empty() || seen.insert(file.persistent.clone()));
            (files.len() > 1).then_some(DuplicateGroup { hash, files })
        })
        .collect();
    Ok((duplicates, compared, unreadable))
}

fn checked_device(scan: &Scan, write: bool) -> Result<(Device, wpd::Storage)> {
    let present = wpd::usb_devices()?
        .into_iter()
        .find(|id| id.eq_ignore_ascii_case(&scan.phone.id));
    if write && (scan.storage.is_empty() || present.is_none()) {
        return Err("The phone connection changed. Scan it again.".into());
    }
    let device = Device::open(present.as_deref().unwrap_or(&scan.phone.id), write)?;
    let storage = device.internal_storage()?;
    if storage.persistent != scan.storage {
        return Err("The phone storage changed. Scan it again.".into());
    }
    Ok((device, storage))
}

struct SiblingCacheEntry {
    id_set: HashSet<String>,
    stubs: Vec<SiblingStub>,
}

fn resolve(
    device: &Device,
    storage: &wpd::Storage,
    entry: &Entry,
    write: bool,
    cancel: &AtomicBool,
) -> Result<Object> {
    resolve_with_cache(device, storage, entry, write, cancel, None)
}

fn resolve_with_cache(
    device: &Device,
    storage: &wpd::Storage,
    entry: &Entry,
    write: bool,
    cancel: &AtomicBool,
    sibling_cache: Option<&RefCell<HashMap<String, SiblingCacheEntry>>>,
) -> Result<Object> {
    check_cancel(cancel)?;
    let changed = || format!("{} changed. Scan the phone again.", entry.path);
    if !safe_path(&entry.parts) || (write && (!entry.deletable || entry.persistent.is_empty())) {
        return Err(changed());
    }

    // The previous object ID is only a hint. Verify its full ancestry and persistent identity.
    if let Ok(item) = device.object(&entry.object_id) {
        check_cancel(cancel)?;
        let mut current = item.clone();
        let mut verified = object_matches(&item, entry);
        for expected in entry.parts[..entry.parts.len() - 1].iter().rev() {
            check_cancel(cancel)?;
            if !verified || current.parent == storage.id {
                verified = false;
                break;
            }
            let Ok(parent) = device.object(&current.parent) else {
                verified = false;
                break;
            };
            verified = parent.folder
                && !parent.protected
                && !parent.functional
                && parent.name == *expected;
            current = parent;
        }
        if verified && current.parent == storage.id {
            if write {
                check_cancel(cancel)?;
                let live_ids = device.child_ids_cancellable(&item.parent, cancel)?;
                let check_stubs = |stubs: &[SiblingStub]| -> Result<()> {
                    let mut matching = stubs
                        .iter()
                        .filter(|sibling| sibling.name.eq_ignore_ascii_case(&item.name));
                    let live = matching.next().ok_or_else(changed)?;
                    if matching.next().is_some()
                        || live.id != item.id
                        || live.folder
                        || !eligible_with_stubs(&item, &entry.parts, stubs.iter())
                    {
                        return Err(changed());
                    }
                    Ok(())
                };
                if let Some(cache) = sibling_cache {
                    let cached_hit = {
                        let map = cache.borrow();
                        map.get(&item.parent).is_some_and(|cached| {
                            cached.id_set.len() == live_ids.len()
                                && live_ids.iter().all(|id| cached.id_set.contains(id))
                        })
                    };
                    if cached_hit {
                        let map = cache.borrow();
                        check_stubs(&map[&item.parent].stubs)?;
                        return Ok(item);
                    }
                    let stubs = device.sibling_stubs(&item.parent, &live_ids, cancel)?;
                    check_stubs(&stubs)?;
                    let id_set = live_ids.into_iter().collect();
                    cache
                        .borrow_mut()
                        .insert(item.parent.clone(), SiblingCacheEntry { id_set, stubs });
                    return Ok(item);
                }
                let stubs = device.sibling_stubs(&item.parent, &live_ids, cancel)?;
                check_stubs(&stubs)?;
                return Ok(item);
            }
            return Ok(item);
        }
    }

    // Some devices issue different object IDs when reopened. Resolve the exact path in this session.
    let mut parent = storage.id.clone();
    for (index, part) in entry.parts.iter().enumerate() {
        check_cancel(cancel)?;
        let children = device.children(&parent, cancel)?;
        let mut matching = children
            .iter()
            .filter(|item| item.name.eq_ignore_ascii_case(part));
        let item = matching.next().ok_or_else(changed)?;
        if matching.next().is_some() || item.name != *part || item.protected || item.functional {
            return Err(changed());
        }
        if index + 1 == entry.parts.len() {
            if !object_matches(item, entry)
                || (write && !eligible(item, &entry.parts, children.iter()))
            {
                return Err(changed());
            }
            return Ok(item.clone());
        }
        if !item.folder {
            return Err(changed());
        }
        parent.clone_from(&item.id);
    }
    Err(changed())
}

fn object_matches(item: &Object, entry: &Entry) -> bool {
    !item.folder
        && !item.functional
        && !item.protected
        && entry.parts.last() == Some(&item.name)
        && item.size == Some(entry.bytes)
        && item.time == entry.time
        && item.persistent == entry.persistent
}

struct Selected<'a> {
    entry: &'a Entry,
    retain: Option<(&'a Entry, &'a str)>,
}

fn selection<'a>(scan: &'a Scan, keys: &[String]) -> Result<Vec<Selected<'a>>> {
    let requested: HashSet<_> = keys.iter().map(String::as_str).collect();
    let mut retain = HashMap::new();
    for group in &scan.duplicates {
        if !group
            .files
            .iter()
            .any(|file| requested.contains(file.key.as_str()))
        {
            continue;
        }
        let keep = group
            .files
            .iter()
            .find(|file| !requested.contains(file.key.as_str()) && !file.persistent.is_empty())
            .ok_or_else(|| "Keep at least one identifiable copy in each group.".to_string())?;
        for file in &group.files {
            retain.insert(file.key.as_str(), (keep, group.hash.as_str()));
        }
    }
    let mut selected = Vec::new();
    for entry in scan
        .files
        .iter()
        .filter(|entry| requested.contains(entry.key.as_str()))
    {
        if !entry.deletable || !cleanup_path(&entry.parts) || entry.persistent.is_empty() {
            return Err("The selection includes a protected or unsupported file.".into());
        }
        selected.push(Selected {
            entry,
            retain: retain.get(entry.key.as_str()).copied(),
        });
    }
    if selected.is_empty() || selected.len() != requested.len() {
        return Err("Invalid or stale file selection.".into());
    }
    Ok(selected)
}

fn backup_root(app: &AppHandle) -> Result<PathBuf> {
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(message)?
        .join("android-backups"))
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(message)?;
    file.write_all(bytes).map_err(message)?;
    file.sync_all().map_err(message)
}

struct TransferPulse {
    start: Instant,
    last: Option<Instant>,
    channel: Option<Channel<TransferProgress>>,
    total: usize,
    bytes_total: u64,
    bytes_done: u64,
}

impl TransferPulse {
    fn new(channel: Option<Channel<TransferProgress>>, total: usize, bytes_total: u64) -> Self {
        Self {
            start: Instant::now(),
            last: None,
            channel,
            total,
            bytes_total,
            bytes_done: 0,
        }
    }

    fn send(&mut self, force: bool, stage: &'static str, path: &str, completed: usize) {
        let Some(channel) = &self.channel else {
            return;
        };
        let now = Instant::now();
        if !force
            && self
                .last
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(150))
        {
            return;
        }
        self.last = Some(now);
        let elapsed = now.duration_since(self.start);
        let elapsed_secs = elapsed.as_secs_f64();
        let speed_bps = if elapsed_secs > 0.05 {
            (self.bytes_done as f64 / elapsed_secs) as u64
        } else {
            0
        };
        let _ = channel.send(TransferProgress {
            stage,
            path: path.to_string(),
            completed,
            total: self.total,
            bytes_done: self.bytes_done,
            bytes_total: self.bytes_total,
            speed_bps,
            elapsed_ms: elapsed.as_millis() as u64,
        });
    }
}

fn store_backup(
    root: &Path,
    scan: &Scan,
    reader: impl Read,
    entry: &Entry,
    expected: Option<&str>,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u64),
) -> Result<(PathBuf, String)> {
    let id = Uuid::new_v4().to_string();
    let directory = root.join(&id);
    let payload = directory.join(payload_name(&entry.path)?);
    fs::create_dir(&directory).map_err(message)?;
    let manifest = directory.join("backup.json");
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&payload)
            .map_err(message)?;
        let hash = hash_reader_progress(reader, entry.bytes, &mut file, cancel, &mut on_chunk)?;
        check_cancel(cancel)?;
        file.sync_all().map_err(message)?;
        drop(file);
        check_cancel(cancel)?;
        let local_hash = hash_reader(
            File::open(&payload).map_err(message)?,
            entry.bytes,
            std::io::sink(),
            cancel,
        )?;
        check_cancel(cancel)?;
        if local_hash != hash || expected.is_some_and(|expected| hash != expected) {
            return Err("The backup could not be verified.".into());
        }
        let backup = Backup {
            id,
            device: scan.phone.name.clone(),
            original: entry.path.clone(),
            bytes: entry.bytes,
            hash: hash.clone(),
            created: chrono::Utc::now().to_rfc3339(),
            removed: false,
        };
        write_new(&manifest, &serde_json::to_vec(&backup).map_err(message)?)?;
        Ok((directory.clone(), hash))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&manifest);
        let _ = fs::remove_file(&payload);
        let _ = fs::remove_dir(&directory);
    }
    result
}

fn payload_name(original: &str) -> Result<String> {
    let name = original.rsplit('/').next().unwrap_or_default();
    // Prefixing avoids DOS device names, while keeping the name recognizable in Explorer.
    if !safe_name(name) || name.encode_utf16().count() > 200 {
        return Err("Invalid backup filename.".into());
    }
    Ok(format!("backup-{name}"))
}

fn require_plain_directory(path: &Path) -> Result<()> {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let metadata = fs::symlink_metadata(path).map_err(message)?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("The phone backup folder must be a regular local directory.".into());
    }
    Ok(())
}

trait FileSource {
    fn locate(&self, entry: &Entry, write: bool) -> Result<Object>;
    fn read(&self, object: &Object) -> Result<Box<dyn Read>>;
    fn remove(&self, object: &Object) -> Result<()>;
}

struct WpdFileSource<'a> {
    device: Device,
    storage: wpd::Storage,
    cancel: &'a AtomicBool,
    siblings: RefCell<HashMap<String, SiblingCacheEntry>>,
}

impl<'a> WpdFileSource<'a> {
    fn new(device: Device, storage: wpd::Storage, cancel: &'a AtomicBool) -> Self {
        Self {
            device,
            storage,
            cancel,
            siblings: RefCell::new(HashMap::new()),
        }
    }
}

impl FileSource for WpdFileSource<'_> {
    fn locate(&self, entry: &Entry, write: bool) -> Result<Object> {
        resolve_with_cache(
            &self.device,
            &self.storage,
            entry,
            write,
            self.cancel,
            Some(&self.siblings),
        )
    }
    fn read(&self, object: &Object) -> Result<Box<dyn Read>> {
        check_cancel(self.cancel)?;
        Ok(Box::new(self.device.stream(&object.id, false)?))
    }
    fn remove(&self, object: &Object) -> Result<()> {
        check_cancel(self.cancel)?;
        self.device.delete_file(object)?;
        if let Some(entry) = self.siblings.borrow_mut().get_mut(&object.parent) {
            entry.id_set.remove(&object.id);
            entry.stubs.retain(|stub| stub.id != object.id);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CleanupMode {
    Backup,
    Direct,
}

fn prune_scan_after_removal(
    base: &Scan,
    removed_keys: &[String],
    live_free: Option<u64>,
    freed: u64,
) -> Scan {
    let removed: HashSet<&str> = removed_keys.iter().map(String::as_str).collect();
    let files: Vec<Entry> = base
        .files
        .iter()
        .filter(|entry| !removed.contains(entry.key.as_str()))
        .cloned()
        .collect();
    let mut folders = BTreeMap::<String, Usage>::new();
    let mut categories = BTreeMap::<String, Usage>::new();
    let mut deletable_bytes = 0_u64;
    let mut deletable_files = 0_usize;
    let mut screenshots_bytes = 0_u64;
    let mut screenshots_files = 0_usize;
    let mut old_files_bytes = 0_u64;
    let mut old_files_count = 0_usize;
    let cutoff_180d = (chrono::Local::now() - chrono::Duration::days(180))
        .format("%Y-%m-%d")
        .to_string();
    for entry in &files {
        let folder = folders.entry(entry.folder.clone()).or_default();
        folder.files += 1;
        folder.bytes = folder.bytes.saturating_add(entry.bytes);
        let cat = categories.entry(entry.kind.to_string()).or_default();
        cat.files += 1;
        cat.bytes = cat.bytes.saturating_add(entry.bytes);
        if entry.deletable {
            deletable_files += 1;
            deletable_bytes = deletable_bytes.saturating_add(entry.bytes);
        }
        if is_screenshot_entry(entry) {
            screenshots_files += 1;
            screenshots_bytes = screenshots_bytes.saturating_add(entry.bytes);
        }
        if is_older_than_days(entry, &cutoff_180d) {
            old_files_count += 1;
            old_files_bytes = old_files_bytes.saturating_add(entry.bytes);
        }
    }
    let (buckets, social_sources) = compute_buckets_and_social(&files, &cutoff_180d);
    let duplicate_candidates = count_duplicate_candidates(&files, 0);
    let duplicate_candidates_100k = count_duplicate_candidates(&files, DUP_THRESHOLD_100K);
    let duplicate_candidates_1m = count_duplicate_candidates(&files, DUP_THRESHOLD_1M);
    let duplicate_candidates_10m = count_duplicate_candidates(&files, DUP_THRESHOLD_10M);
    let mut months: Vec<_> = files
        .iter()
        .filter_map(|entry| month_for(entry).map(str::to_string))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    months.sort_unstable_by(|left, right| right.cmp(left));
    let duplicates: Vec<DuplicateGroup> = base
        .duplicates
        .iter()
        .filter_map(|group| {
            let remaining: Vec<Entry> = group
                .files
                .iter()
                .filter(|entry| !removed.contains(entry.key.as_str()))
                .cloned()
                .collect();
            (remaining.len() > 1).then_some(DuplicateGroup {
                hash: group.hash.clone(),
                files: remaining,
            })
        })
        .collect();
    let free = live_free.or_else(|| base.free.map(|value| value.saturating_add(freed)));
    let mut phone = base.phone.clone();
    phone.free = free;
    Scan {
        id: Uuid::new_v4().to_string(),
        capacity: base.capacity,
        free,
        folders,
        categories,
        largest: files.iter().take(30).cloned().collect(),
        duplicates,
        duplicate_scan: base.duplicate_scan,
        duplicate_scope: base.duplicate_scope.clone(),
        duplicate_min_bytes: base.duplicate_min_bytes,
        duplicate_candidates,
        duplicate_candidates_100k,
        duplicate_candidates_1m,
        duplicate_candidates_10m,
        deletable_bytes,
        deletable_files,
        screenshots_bytes,
        screenshots_files,
        old_files_bytes,
        old_files_count,
        buckets,
        social_sources,
        history_diff: base.history_diff.clone(),
        compared: base.compared,
        unreadable: base.unreadable,
        months,
        files,
        skipped: base.skipped,
        phone,
        storage: base.storage.clone(),
    }
}

fn clean(
    scan: &Scan,
    root: &Path,
    keys: &[String],
    mode: CleanupMode,
    cancel: &AtomicBool,
    active_device: &Mutex<Option<CancelHandle>>,
    pulse: &mut TransferPulse,
) -> Result<(CleanupResult, Option<u64>)> {
    let selected = selection(scan, keys)?;
    pulse.total = selected.len();
    pulse.bytes_total = selected.iter().map(|item| item.entry.bytes).sum();
    pulse.send(true, "preparing", "", 0);
    let _com = Com::init()?;
    let (device, storage) = checked_device(scan, true)?;
    let _active_guard = ActiveDeviceGuard::register(active_device, &device);
    let source = WpdFileSource::new(device, storage, cancel);
    let report = clean_selection_with_progress(scan, root, selected, &source, mode, cancel, pulse)?;
    let live_free = if report.stopped.is_none() && !report.cancelled {
        source.device.internal_storage().ok().and_then(|s| s.free)
    } else {
        None
    };
    Ok((report, live_free))
}

#[cfg(test)]
fn clean_selection(
    scan: &Scan,
    root: &Path,
    selected: Vec<Selected<'_>>,
    device: &impl FileSource,
    mode: CleanupMode,
) -> Result<CleanupResult> {
    let cancel = AtomicBool::new(false);
    let mut pulse = TransferPulse::new(None, selected.len(), 0);
    clean_selection_with_progress(scan, root, selected, device, mode, &cancel, &mut pulse)
}

fn clean_selection_with_progress(
    scan: &Scan,
    root: &Path,
    selected: Vec<Selected<'_>>,
    device: &impl FileSource,
    mode: CleanupMode,
    cancel: &AtomicBool,
    pulse: &mut TransferPulse,
) -> Result<CleanupResult> {
    if matches!(mode, CleanupMode::Backup) {
        fs::create_dir_all(root).map_err(message)?;
        require_plain_directory(root)?;
    }
    let mut report = CleanupResult::default();
    for (index, Selected { entry, retain }) in selected.into_iter().enumerate() {
        let step: Result<()> = (|| {
            check_cancel(cancel)?;
            pulse.send(
                true,
                if matches!(mode, CleanupMode::Backup) {
                    "copying"
                } else {
                    "verifying"
                },
                &entry.path,
                index,
            );
            let object = device.locate(entry, true)?;
            check_cancel(cancel)?;
            let known_hash = retain.map(|(_, hash)| hash);
            let backup = match mode {
                CleanupMode::Backup => Some(store_backup(
                    root,
                    scan,
                    device.read(&object)?,
                    entry,
                    known_hash,
                    cancel,
                    |chunk| {
                        pulse.bytes_done = pulse.bytes_done.saturating_add(chunk);
                        pulse.send(false, "copying", &entry.path, index);
                    },
                )?),
                CleanupMode::Direct => None,
            };
            check_cancel(cancel)?;
            let undated_hash = if matches!(mode, CleanupMode::Direct)
                && known_hash.is_none()
                && entry.time.is_none()
            {
                Some(hash_reader(
                    device.read(&object)?,
                    entry.bytes,
                    std::io::sink(),
                    cancel,
                )?)
            } else {
                None
            };
            check_cancel(cancel)?;
            let expected = backup
                .as_ref()
                .map(|(_, hash)| hash.as_str())
                .or(known_hash)
                .or(undated_hash.as_deref());
            pulse.send(false, "verifying", &entry.path, index);
            let retained = if let Some((keep, group_hash)) = retain {
                check_cancel(cancel)?;
                let keep_object = device.locate(keep, false)?;
                let keep_hash = hash_reader(
                    device.read(&keep_object)?,
                    keep.bytes,
                    std::io::sink(),
                    cancel,
                )?;
                if keep_hash != group_hash
                    || object.id == keep_object.id
                    || object.persistent == keep_object.persistent
                {
                    return Err("The retained copy changed.".into());
                }
                Some((keep, keep_object.id))
            } else {
                None
            };
            check_cancel(cancel)?;
            let current = device.locate(entry, false)?;
            if let Some(expected) = expected {
                check_cancel(cancel)?;
                let hash =
                    hash_reader(device.read(&current)?, entry.bytes, std::io::sink(), cancel)?;
                if hash != expected {
                    return Err("The file changed before deletion.".into());
                }
            }
            check_cancel(cancel)?;
            let confirmed = device.locate(entry, true)?;
            if confirmed.id != current.id {
                return Err("The file identity changed before deletion.".into());
            }
            if let Some((keep, id)) = retained {
                check_cancel(cancel)?;
                if device.locate(keep, false)?.id != id {
                    return Err("The retained copy changed before deletion.".into());
                }
            }
            check_cancel(cancel)?;
            pulse.send(false, "deleting", &entry.path, index);
            device.remove(&confirmed)?;
            report.removed += 1;
            report.freed = report.freed.saturating_add(entry.bytes);
            report.removed_keys.push(entry.key.clone());
            if matches!(mode, CleanupMode::Direct) {
                pulse.bytes_done = pulse.bytes_done.saturating_add(entry.bytes);
            }
            if let Some((directory, _)) = backup {
                write_new(&directory.join("removed"), b"")?;
            }
            pulse.send(true, "deleting", &entry.path, index + 1);
            Ok(())
        })();
        if let Err(err) = step {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
            } else {
                report.stopped = Some(format!("{}: {err}", entry.path));
            }
            break;
        }
    }
    Ok(report)
}

fn validate_archive_target(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim().replace('/', "\\");
    if trimmed.is_empty()
        || trimmed.starts_with(r"\\")
        || trimmed.contains("..")
        || trimmed.len() < 3
    {
        return Err("Choose a local Windows drive folder for archiving.".into());
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Err("Archive target must be a full local path such as D:\\PhoneArchive.".into());
    }
    let lower = trimmed.trim_end_matches('\\').to_ascii_lowercase();
    let rest = &lower[2..];
    if rest.is_empty()
        || rest == "\\windows"
        || rest.starts_with("\\windows\\")
        || rest == "\\program files"
        || rest.starts_with("\\program files\\")
        || rest == "\\program files (x86)"
        || rest.starts_with("\\program files (x86)\\")
        || rest == "\\programdata"
        || rest.starts_with("\\programdata\\")
        || rest == "\\$recycle.bin"
        || rest.starts_with("\\$recycle.bin\\")
        || rest == "\\system volume information"
    {
        return Err("Archive target cannot be a drive root or Windows system folder.".into());
    }
    let path = PathBuf::from(trimmed.trim_end_matches('\\'));
    fs::create_dir_all(&path).map_err(message)?;
    require_plain_directory(&path)?;
    Ok(path)
}

fn ensure_archive_subdir(root: &Path, folders: &[String]) -> Result<PathBuf> {
    let mut current = root.to_path_buf();
    for segment in folders {
        if !safe_name(segment) {
            return Err("Invalid folder name for archiving.".into());
        }
        current.push(segment);
        if !current.exists() {
            fs::create_dir(&current).map_err(message)?;
        }
        require_plain_directory(&current)?;
    }
    Ok(current)
}

fn unique_archive_path(dir: &Path, filename: &str) -> Result<PathBuf> {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let (stem, ext) = match filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (filename, None),
    };
    for suffix in 2..=999 {
        let next_name = match ext {
            Some(e) => format!("{stem} ({suffix}).{e}"),
            None => format!("{stem} ({suffix})"),
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return Ok(next);
        }
    }
    Err("Too many conflicting filenames in archive folder.".into())
}

fn archive_single_file(
    target_root: &Path,
    reader: impl Read,
    entry: &Entry,
    expected: Option<&str>,
    cancel: &AtomicBool,
    mut on_chunk: impl FnMut(u64),
) -> Result<(PathBuf, String, bool)> {
    if !safe_path(&entry.parts) || entry.bytes == 0 {
        return Err("This file cannot be archived.".into());
    }
    let (name, folders) = entry
        .parts
        .split_last()
        .ok_or_else(|| "Invalid file path.".to_string())?;
    let dest_dir = ensure_archive_subdir(target_root, folders)?;
    let temp = dest_dir.join(format!(".cleandisk-archive-{}.tmp", Uuid::new_v4()));
    let copy_result = (|| -> Result<String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(message)?;
        let hash = hash_reader_progress(reader, entry.bytes, &mut file, cancel, &mut on_chunk)?;
        check_cancel(cancel)?;
        file.sync_all().map_err(message)?;
        drop(file);
        check_cancel(cancel)?;
        let local_hash = hash_reader(
            File::open(&temp).map_err(message)?,
            entry.bytes,
            std::io::sink(),
            cancel,
        )?;
        check_cancel(cancel)?;
        if local_hash != hash || expected.is_some_and(|exp| hash != exp) {
            return Err("Archived copy checksum mismatch.".into());
        }
        Ok(hash)
    })();
    let hash = match copy_result {
        Ok(hash) => hash,
        Err(err) => {
            let _ = fs::remove_file(&temp);
            return Err(err);
        }
    };

    let primary = dest_dir.join(name);
    if primary.is_file() {
        if let Ok(meta) = fs::symlink_metadata(&primary) {
            if meta.len() == entry.bytes {
                if let Ok(existing_hash) = hash_reader(
                    File::open(&primary).map_err(message)?,
                    entry.bytes,
                    std::io::sink(),
                    cancel,
                ) {
                    if existing_hash == hash {
                        let _ = fs::remove_file(&temp);
                        return Ok((primary, hash, true));
                    }
                }
            }
        }
    }
    let final_path = unique_archive_path(&dest_dir, name)?;
    if let Err(err) = fs::rename(&temp, &final_path) {
        let _ = fs::remove_file(&temp);
        return Err(message(err));
    }
    Ok((final_path, hash, false))
}

fn archive_selection(
    scan: &Scan,
    target_root: &Path,
    keys: &[String],
    remove_after: bool,
    device: &impl FileSource,
    cancel: &AtomicBool,
    pulse: &mut TransferPulse,
) -> Result<ArchiveResult> {
    let items: Vec<Selected<'_>> = if remove_after {
        selection(scan, keys)?
    } else {
        let requested: HashSet<_> = keys.iter().map(String::as_str).collect();
        let chosen: Vec<_> = scan
            .files
            .iter()
            .filter(|entry| requested.contains(entry.key.as_str()))
            .map(|entry| Selected {
                entry,
                retain: None,
            })
            .collect();
        if chosen.is_empty() || chosen.len() != requested.len() {
            return Err("Invalid or stale file selection.".into());
        }
        chosen
    };

    pulse.total = items.len();
    pulse.bytes_total = items.iter().map(|item| item.entry.bytes).sum();
    pulse.send(true, "preparing", "", 0);

    let mut report = ArchiveResult {
        target_dir: target_root.to_string_lossy().into_owned(),
        ..Default::default()
    };

    for (index, Selected { entry, retain }) in items.into_iter().enumerate() {
        let step: Result<()> = (|| {
            check_cancel(cancel)?;
            pulse.send(true, "copying", &entry.path, index);
            let object = device.locate(entry, remove_after)?;
            let known_hash = retain.map(|(_, hash)| hash);
            let (_, hash, reused) = archive_single_file(
                target_root,
                device.read(&object)?,
                entry,
                known_hash,
                cancel,
                |chunk| {
                    pulse.bytes_done = pulse.bytes_done.saturating_add(chunk);
                    pulse.send(false, "copying", &entry.path, index);
                },
            )?;
            report.archived += 1;
            if reused {
                report.reused += 1;
            }
            report.bytes_archived = report.bytes_archived.saturating_add(entry.bytes);

            if remove_after {
                check_cancel(cancel)?;
                pulse.send(false, "verifying", &entry.path, index);
                let retained = if let Some((keep, group_hash)) = retain {
                    check_cancel(cancel)?;
                    let keep_object = device.locate(keep, false)?;
                    let keep_hash = hash_reader(
                        device.read(&keep_object)?,
                        keep.bytes,
                        std::io::sink(),
                        cancel,
                    )?;
                    if keep_hash != group_hash
                        || object.id == keep_object.id
                        || object.persistent == keep_object.persistent
                    {
                        return Err("The retained copy changed.".into());
                    }
                    Some((keep, keep_object.id))
                } else {
                    None
                };
                check_cancel(cancel)?;
                let current = device.locate(entry, false)?;
                check_cancel(cancel)?;
                let live_hash =
                    hash_reader(device.read(&current)?, entry.bytes, std::io::sink(), cancel)?;
                if live_hash != hash {
                    return Err("The file changed before deletion.".into());
                }
                check_cancel(cancel)?;
                let confirmed = device.locate(entry, true)?;
                if confirmed.id != current.id {
                    return Err("The file identity changed before deletion.".into());
                }
                if let Some((keep, id)) = retained {
                    check_cancel(cancel)?;
                    if device.locate(keep, false)?.id != id {
                        return Err("The retained copy changed before deletion.".into());
                    }
                }
                check_cancel(cancel)?;
                pulse.send(false, "deleting", &entry.path, index);
                device.remove(&confirmed)?;
                report.removed += 1;
                report.freed = report.freed.saturating_add(entry.bytes);
                report.removed_keys.push(entry.key.clone());
            }
            pulse.send(true, "copying", &entry.path, index + 1);
            Ok(())
        })();
        if let Err(err) = step {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
            } else {
                report.stopped = Some(format!("{}: {err}", entry.path));
            }
            break;
        }
    }
    Ok(report)
}

fn current(state: &AndroidState, id: &str) -> Result<Arc<Scan>> {
    state
        .latest
        .lock()
        .map_err(message)?
        .as_ref()
        .filter(|scan| scan.id == id)
        .cloned()
        .ok_or_else(|| "Scan the phone again before continuing.".into())
}

#[derive(Serialize)]
pub(crate) struct AndroidDiscovery {
    devices: Vec<Phone>,
    detected: bool,
}

#[tauri::command]
pub(crate) async fn android_list_phones() -> Result<AndroidDiscovery> {
    tauri::async_runtime::spawn_blocking(|| {
        let _com = Com::init()?;
        let ids = wpd::usb_devices()?;
        let detected = !ids.is_empty() || wpd::has_present_usb_device();
        let devices = ids
            .into_iter()
            .filter_map(|id| {
                let device = Device::open(&id, false).ok()?;
                let storage = device.internal_storage().ok()?;
                Some(Phone::new(id, &device, &storage))
            })
            .collect();
        Ok(AndroidDiscovery { devices, detected })
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_scan(
    app: AppHandle,
    device_id: String,
    on_progress: Channel<AndroidProgress>,
) -> Result<Arc<Scan>> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AndroidState>();
        let _busy = state
            .busy
            .try_lock()
            .map_err(|_| "A phone operation is already running.")?;
        let mut samples = state.samples.lock().map_err(message)?;
        *state.latest.lock().map_err(message)? = None;
        state.cancel.store(false, Ordering::Relaxed);
        state.scanning.store(true, Ordering::Relaxed);
        let scan = scan_device(
            device_id,
            false,
            &state.cancel,
            Some(&state.active_device),
            &mut AndroidPulse::new(Some(on_progress)),
            &mut samples,
            &state.transfers,
            |inventory| {
                *state.latest.lock().map_err(message)? = Some(inventory);
                Ok(())
            },
        );
        state.scanning.store(false, Ordering::Relaxed);
        let mut scan = scan?;
        if let Ok(dir) = app.path().app_local_data_dir() {
            let history_path = dir.join("android-history-v1.json");
            scan.history_diff = update_android_history(&scan, &history_path);
        }
        let scan = Arc::new(scan);
        *state.latest.lock().map_err(message)? = Some(scan.clone());
        Ok(scan)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_find_duplicates(
    app: AppHandle,
    scan_id: String,
    folder: Option<String>,
    min_bytes: Option<u64>,
    on_progress: Channel<AndroidProgress>,
) -> Result<Arc<Scan>> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AndroidState>();
        let _busy = state
            .busy
            .try_lock()
            .map_err(|_| "A phone operation is already running.")?;
        let _transfer = state.transfers.lock().map_err(message)?;
        let base_scan = current(&state, &scan_id)?;
        let mut samples = state.samples.lock().map_err(message)?;
        let sample_path = app
            .path()
            .app_local_data_dir()
            .ok()
            .map(|dir| dir.join("android-samples-v1.json"));
        if samples.storage.is_empty() {
            if let Some(cache) = sample_path.as_deref().and_then(SampleCache::load) {
                *samples = cache;
            }
        }
        sync_sample_cache(&base_scan, &mut samples);
        state.cancel.store(false, Ordering::Relaxed);
        state.scanning.store(true, Ordering::Relaxed);

        let folder_filter = folder.unwrap_or_default();
        let min_size = min_bytes.unwrap_or(0);
        let full_scope = folder_filter.is_empty() && min_size == 0;
        let scoped_files: Vec<Entry> = base_scan
            .files
            .iter()
            .filter(|entry| {
                (folder_filter.is_empty() || entry.folder == folder_filter)
                    && entry.bytes >= min_size
            })
            .cloned()
            .collect();
        let scoped_bytes: u64 = scoped_files.iter().map(|entry| entry.bytes).sum();
        let total_files = scoped_files.len();
        let total_dirs = base_scan.folders.len();

        let result = (|| -> Result<(Vec<DuplicateGroup>, usize, usize)> {
            let mut pulse = AndroidPulse::new(Some(on_progress));
            pulse.send(true, || AndroidProgress {
                stage: "opening",
                files: total_files,
                directories: total_dirs,
                bytes: scoped_bytes,
                ..Default::default()
            });
            let _com = Com::init()?;
            let (device, storage) = checked_device(&base_scan, false)?;
            let _active_guard = ActiveDeviceGuard::register(&state.active_device, &device);
            let parents = Mutex::new(HashMap::<String, String>::new());
            let resolved_ids = Mutex::new(HashMap::<String, String>::new());
            duplicate_groups(
                &scoped_files,
                &state.cancel,
                |file| {
                    check_cancel(&state.cancel)?;
                    if let Some(live_id) = resolved_ids
                        .lock()
                        .map_err(message)?
                        .get(&file.key)
                        .cloned()
                    {
                        return device.stream(&live_id, false);
                    }
                    let dir = file.path.rsplit_once('/').map_or("", |(folder, _)| folder);
                    let cached_parent = parents.lock().map_err(message)?.get(dir).cloned();
                    let live = cached_parent.and_then(|parent| {
                        if file.persistent.is_empty() {
                            return None;
                        }
                        device.object(&file.object_id).ok().filter(|object| {
                            object.parent == parent && object_matches(object, file)
                        })
                    });
                    let object = match live {
                        Some(object) => object,
                        None => {
                            let object = resolve(&device, &storage, file, false, &state.cancel)?;
                            parents
                                .lock()
                                .map_err(message)?
                                .insert(dir.to_string(), object.parent.clone());
                            object
                        }
                    };
                    resolved_ids
                        .lock()
                        .map_err(message)?
                        .insert(file.key.clone(), object.id.clone());
                    device.stream(&object.id, false)
                },
                |stage, completed, total| {
                    pulse.send(completed == 0 || completed == total, || AndroidProgress {
                        stage,
                        files: total_files,
                        directories: total_dirs,
                        bytes: scoped_bytes,
                        completed,
                        total: Some(total),
                        ..Default::default()
                    });
                },
                &mut samples,
                full_scope,
            )
        })();

        state.scanning.store(false, Ordering::Relaxed);
        if let Some(path) = sample_path.filter(|_| !samples.storage.is_empty()) {
            let _ = samples.save(&path);
        }
        let (duplicates, compared, unreadable) = result?;
        let mut updated = (*base_scan).clone();
        updated.duplicates = duplicates;
        updated.duplicate_scan = true;
        updated.duplicate_scope = folder_filter;
        updated.duplicate_min_bytes = min_size;
        updated.compared = compared;
        updated.unreadable = unreadable;
        let updated = Arc::new(updated);
        *state.latest.lock().map_err(message)? = Some(updated.clone());
        Ok(updated)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) fn android_cancel_scan(state: State<'_, AndroidState>) {
    state.cancel.store(true, Ordering::SeqCst);
    if let Ok(guard) = state.active_device.lock() {
        if let Some(handle) = guard.clone() {
            std::thread::spawn(move || {
                if Com::init().is_ok() {
                    handle.cancel();
                }
            });
        }
    }
}

fn month_for(entry: &Entry) -> Option<&str> {
    entry.time.as_deref().and_then(|time| time.get(..7))
}

#[derive(Deserialize)]
pub(crate) struct FileFilter {
    folder: String,
    #[serde(default)]
    parent: Option<String>,
    kind: String,
    query: String,
    month: String,
    #[serde(default)]
    bucket: String,
    #[serde(default)]
    social_source: String,
    order: String,
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Serialize)]
pub(crate) struct FilePage {
    rows: Vec<Entry>,
    total: usize,
}

#[tauri::command]
pub(crate) fn android_files(
    state: State<'_, AndroidState>,
    scan_id: String,
    filter: FileFilter,
) -> Result<FilePage> {
    let scan = current(&state, &scan_id)?;
    Ok(file_page(&scan, &filter))
}

#[tauri::command]
pub(crate) fn android_filter_keys(
    state: State<'_, AndroidState>,
    scan_id: String,
    filter: FileFilter,
    include_readonly: Option<bool>,
    limit: Option<usize>,
) -> Result<Vec<Entry>> {
    let scan = current(&state, &scan_id)?;
    let allow_readonly = include_readonly.unwrap_or(false);
    let max_items = limit.unwrap_or(2000).clamp(1, 5000);
    let matched = filter_entries(&scan, &filter);
    Ok(matched
        .into_iter()
        .filter(|entry| allow_readonly || entry.deletable)
        .take(max_items)
        .cloned()
        .collect())
}

fn filter_entries<'a>(scan: &'a Scan, filter: &FileFilter) -> Vec<&'a Entry> {
    let query = filter.query.trim().to_lowercase();
    let cutoff_180d = (chrono::Local::now() - chrono::Duration::days(180))
        .format("%Y-%m-%d")
        .to_string();
    let mut files: Vec<_> = scan
        .files
        .iter()
        .filter(|entry| {
            (filter.folder.is_empty() || entry.folder == filter.folder)
                && filter.parent.as_deref().is_none_or(|parent| {
                    entry.path.rsplit_once('/').map_or("", |(dir, _)| dir) == parent
                })
                && (filter.kind.is_empty() || entry.kind == filter.kind)
                && (query.is_empty() || entry.path.to_lowercase().contains(&query))
                && matches_bucket(entry, &filter.bucket, &cutoff_180d)
                && (filter.social_source.is_empty()
                    || social_app_source(entry) == Some(filter.social_source.as_str()))
                && match filter.month.as_str() {
                    "" => true,
                    "unknown" => entry.time.is_none(),
                    month => month_for(entry) == Some(month),
                }
        })
        .collect();
    if matches!(filter.order.as_str(), "newest" | "oldest") {
        files.sort_by(|a, b| match (&a.time, &b.time) {
            (Some(a), Some(b)) if filter.order == "newest" => b.cmp(a),
            (Some(a), Some(b)) => a.cmp(b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
    }
    files
}

fn file_page(scan: &Scan, filter: &FileFilter) -> FilePage {
    let files = filter_entries(scan, filter);
    let total = files.len();
    let take = filter.limit.unwrap_or(25).clamp(1, 100);
    let rows = files
        .into_iter()
        .skip(filter.offset)
        .take(take)
        .cloned()
        .collect();
    FilePage { rows, total }
}

fn with_read_device<T>(
    app: &AppHandle,
    scan_id: &str,
    action: impl FnOnce(&Scan, &Device, &wpd::Storage) -> Result<T>,
) -> Result<T> {
    let state = app.state::<AndroidState>();
    let _transfer = state.transfers.lock().map_err(message)?;
    let scan = current(&state, scan_id)?;
    let _com = Com::init()?;
    let (device, storage) = checked_device(&scan, false)?;
    action(&scan, &device, &storage)
}

fn media_entry<'a>(scan: &'a Scan, key: &str) -> Result<&'a Entry> {
    scan.files
        .iter()
        .find(|entry| entry.key == key && matches!(entry.kind, "image" | "video" | "audio"))
        .ok_or_else(|| "Media file not found in this scan.".into())
}

fn with_media<T>(
    app: &AppHandle,
    scan_id: &str,
    key: &str,
    action: impl FnOnce(&Device, &Object, &Entry) -> Result<T>,
) -> Result<T> {
    with_read_device(app, scan_id, |scan, device, storage| {
        let entry = media_entry(scan, key)?;
        let no_cancel = AtomicBool::new(false);
        let object = resolve(device, storage, entry, false, &no_cancel)?;
        action(device, &object, entry)
    })
}

fn stage_media(
    app: &AppHandle,
    device: &Device,
    object: &Object,
    entry: &Entry,
    limit: u64,
) -> Result<PathBuf> {
    if entry.bytes == 0 || entry.bytes > limit {
        return Err(format!(
            "The file is empty or exceeds the local media limit of {} MiB.",
            limit / (1024 * 1024)
        ));
    }
    let folder = app
        .path()
        .app_local_data_dir()
        .map_err(message)?
        .join("android-preview");
    fs::create_dir_all(&folder).map_err(message)?;
    require_plain_directory(&folder)?;
    for item in fs::read_dir(&folder).map_err(message)?.flatten() {
        let child = item.path();
        if item.file_type().is_ok_and(|kind| kind.is_file())
            && child
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| Uuid::parse_str(stem).is_ok())
            && child
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| matches!(file_kind(name), "image" | "video" | "audio"))
            && item
                .metadata()
                .and_then(|data| data.modified())
                .ok()
                .and_then(|time| time.elapsed().ok())
                .is_some_and(|age| age.as_secs() >= 86_400)
        {
            let _ = fs::remove_file(child);
        }
    }
    let path = folder.join(format!("{}.{}", Uuid::new_v4(), extension(&object.name)));
    let copy = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(message)?;
        hash_reader(
            device.stream(&object.id, false)?,
            entry.bytes,
            &mut file,
            &AtomicBool::new(false),
        )?;
        Ok(path.clone())
    })();
    if copy.is_err() {
        let _ = fs::remove_file(&path);
    }
    copy
}

enum Thumbnail {
    Embedded(String),
    Video(PathBuf, bool),
}

impl Thumbnail {
    fn finish(self) -> Result<String> {
        match self {
            Self::Embedded(data) => Ok(data),
            Self::Video(path, high_res) => {
                let result = (|| {
                    let _shell = Com::init_shell()?;
                    media::Imaging::new()?.video_thumbnail(&path, high_res)
                })();
                let _ = fs::remove_file(path);
                result
            }
        }
    }
}

fn is_browser_native_image(name: &str) -> bool {
    matches!(
        extension(name).as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "avif"
    )
}

fn read_thumbnail(
    app: &AppHandle,
    imaging: &media::Imaging,
    device: &Device,
    object: &Object,
    entry: &Entry,
    video_limit: u64,
    high_res: bool,
) -> Result<Thumbnail> {
    if !matches!(entry.kind, "image" | "video") {
        return Err("Choose an image or video.".into());
    }
    let embedded_bytes = device
        .stream(&object.id, true)
        .and_then(|stream| media::read_bounded(stream, media::THUMBNAIL_LIMIT))
        .ok();
    if let Some(bytes) = embedded_bytes {
        let should_upgrade_video = high_res
            && entry.kind == "video"
            && entry.bytes <= HIGH_RES_VIDEO_THUMBNAIL_LIMIT
            && imaging
                .image_dimensions(&bytes)
                .map_or(true, |(w, h)| w.max(h) < 360);
        if !should_upgrade_video {
            if let Ok(data) = imaging.thumbnail(&bytes) {
                return Ok(Thumbnail::Embedded(data));
            }
        } else if let Ok(staged) =
            stage_media(app, device, object, entry, HIGH_RES_VIDEO_THUMBNAIL_LIMIT)
        {
            return Ok(Thumbnail::Video(staged, true));
        } else if let Ok(data) = imaging.thumbnail(&bytes) {
            return Ok(Thumbnail::Embedded(data));
        }
    }
    if entry.kind == "image" && entry.bytes <= media::IMAGE_LIMIT {
        let bytes = media::read_bounded(device.stream(&object.id, false)?, media::IMAGE_LIMIT)?;
        return imaging.thumbnail(&bytes).map(Thumbnail::Embedded);
    }
    if entry.kind == "video" && entry.bytes <= video_limit {
        return stage_media(app, device, object, entry, video_limit)
            .map(|path| Thumbnail::Video(path, high_res));
    }
    Err("The phone did not supply a thumbnail for this file.".into())
}

fn thumb_cache_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_local_data_dir()
        .ok()
        .map(|dir| dir.join("android-thumb-cache-v1"))
}

fn thumb_cache_key(scan: &Scan, entry: &Entry) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(storage_fingerprint(scan).as_bytes());
    hasher.update(b"|");
    hasher.update(entry.key.as_bytes());
    hasher.update(b"|");
    hasher.update(&entry.bytes.to_le_bytes());
    hasher.update(b"|");
    if let Some(time) = &entry.time {
        hasher.update(time.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn load_cached_thumb_bytes(app: &AppHandle, scan: &Scan, entry: &Entry) -> Option<Vec<u8>> {
    let path = thumb_cache_dir(app)?.join(format!("{}.png", thumb_cache_key(scan, entry)));
    let file = File::open(&path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 || len > THUMB_CACHE_MAX_ENTRY_BYTES {
        return None;
    }
    let bytes = media::read_bounded(file, THUMB_CACHE_MAX_ENTRY_BYTES).ok()?;
    bytes.starts_with(b"\x89PNG").then_some(bytes)
}

fn load_cached_thumb(app: &AppHandle, scan: &Scan, entry: &Entry) -> Option<String> {
    load_cached_thumb_bytes(app, scan, entry).map(|bytes| media::png_to_data_url(&bytes))
}

fn prune_thumb_cache(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total_bytes = 0_u64;
    for item in entries.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        if let Ok(meta) = item.metadata() {
            if meta.is_file() {
                let len = meta.len();
                let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                total_bytes = total_bytes.saturating_add(len);
                files.push((path, len, modified));
            }
        }
    }
    if files.len() <= THUMB_CACHE_MAX_FILES && total_bytes <= THUMB_CACHE_MAX_BYTES {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    let mut remaining_files = files.len();
    for (path, len, _) in files {
        if remaining_files <= THUMB_CACHE_MAX_FILES && total_bytes <= THUMB_CACHE_MAX_BYTES {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            remaining_files = remaining_files.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

fn save_cached_thumb(app: &AppHandle, scan: &Scan, entry: &Entry, data_url: &str) {
    let Some(bytes) = media::data_url_to_png(data_url) else {
        return;
    };
    if bytes.is_empty() || bytes.len() as u64 > THUMB_CACHE_MAX_ENTRY_BYTES {
        return;
    }
    let Some(dir) = thumb_cache_dir(app) else {
        return;
    };
    if fs::create_dir_all(&dir).is_err() || require_plain_directory(&dir).is_err() {
        return;
    }
    let target = dir.join(format!("{}.png", thumb_cache_key(scan, entry)));
    let temp = dir.join(format!("thumb-{}.tmp", Uuid::new_v4()));
    let write_ok = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .and_then(|mut file| file.write_all(&bytes))
        .is_ok();
    if write_ok {
        if fs::rename(&temp, &target).is_err() {
            let _ = fs::remove_file(&temp);
        } else {
            prune_thumb_cache(&dir);
        }
    } else {
        let _ = fs::remove_file(&temp);
    }
}

#[tauri::command]
pub(crate) async fn android_thumbnail(
    app: AppHandle,
    scan_id: String,
    key: String,
    high_res: Option<bool>,
) -> Result<String> {
    let high_res = high_res.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let (scan, entry) = {
            let state = app.state::<AndroidState>();
            let scan = current(&state, &scan_id)?;
            let entry = media_entry(&scan, &key)?.clone();
            (scan, entry)
        };
        if let Some(bytes) = load_cached_thumb_bytes(&app, &scan, &entry) {
            let reuse_cached = !high_res
                || entry.kind != "video"
                || entry.bytes > HIGH_RES_VIDEO_THUMBNAIL_LIMIT
                || Com::init()
                    .and_then(|_| media::Imaging::new()?.image_dimensions(&bytes))
                    .is_ok_and(|(w, h)| w.max(h) >= 480);
            if reuse_cached {
                return Ok(media::png_to_data_url(&bytes));
            }
        }
        if !high_res && entry.kind == "video" {
            if let Ok(_shell) = Com::init_shell() {
                if let Ok(imaging) = media::Imaging::new() {
                    if let Some(src) = imaging.shell_cached_phone_thumbnail(
                        &scan.phone.id,
                        &scan.storage,
                        &entry.folder_persistents,
                        &entry.persistent,
                        &entry.parts,
                    ) {
                        save_cached_thumb(&app, &scan, &entry, &src);
                        return Ok(src);
                    }
                }
            }
        }
        let src = with_media(&app, &scan_id, &key, |device, object, entry| {
            read_thumbnail(
                &app,
                &media::Imaging::new()?,
                device,
                object,
                entry,
                VIDEO_THUMBNAIL_LIMIT,
                high_res,
            )
        })?
        .finish()?;
        if entry.kind == "video" {
            save_cached_thumb(&app, &scan, &entry, &src);
        }
        Ok(src)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_preview_image(
    app: AppHandle,
    scan_id: String,
    key: String,
) -> Result<Response> {
    tauri::async_runtime::spawn_blocking(move || {
        with_media(&app, &scan_id, &key, |device, object, entry| {
            if entry.kind != "image" {
                return Err("Choose an image to preview.".into());
            }
            if entry.bytes > 0 && entry.bytes <= media::PREVIEW_IMAGE_LIMIT {
                if let Ok(bytes) = device
                    .stream(&object.id, false)
                    .and_then(|stream| media::read_bounded(stream, media::PREVIEW_IMAGE_LIMIT))
                {
                    if is_browser_native_image(&object.name) {
                        return Ok(Response::new(bytes));
                    }
                    let imaging = media::Imaging::new()?;
                    if let Ok(png) = imaging.preview_png(&bytes, media::PREVIEW_MAX_EDGE) {
                        return Ok(Response::new(png));
                    }
                }
            }
            let thumb = device
                .stream(&object.id, true)
                .and_then(|stream| media::read_bounded(stream, media::THUMBNAIL_LIMIT))?;
            let png = media::Imaging::new()?.preview_png(&thumb, media::PREVIEW_MAX_EDGE)?;
            Ok(Response::new(png))
        })
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_thumbnails(
    app: AppHandle,
    scan_id: String,
    keys: Vec<String>,
) -> Result<HashMap<String, String>> {
    if keys.len() > 4 {
        return Err("Too many thumbnails requested.".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let scan = {
            let state = app.state::<AndroidState>();
            current(&state, &scan_id)?
        };
        let mut results = HashMap::new();
        let mut missing = Vec::new();
        for key in keys {
            if let Ok(entry) = media_entry(&scan, &key) {
                if let Some(cached) = load_cached_thumb(&app, &scan, entry) {
                    results.insert(key, cached);
                    continue;
                }
            }
            missing.push(key);
        }
        if missing.is_empty() {
            return Ok(results);
        }
        let (thumbnails, shell_candidates) =
            with_read_device(&app, &scan_id, |scan, device, storage| {
                let imaging = media::Imaging::new()?;
                let mut found = Vec::new();
                let mut shell_fallback = Vec::new();
                let no_cancel = AtomicBool::new(false);
                for key in missing {
                    let Ok(entry) = media_entry(scan, &key) else {
                        continue;
                    };
                    let Ok(object) = resolve(device, storage, entry, false, &no_cancel) else {
                        continue;
                    };
                    match read_thumbnail(
                        &app,
                        &imaging,
                        device,
                        &object,
                        entry,
                        INLINE_VIDEO_THUMBNAIL_LIMIT,
                        false,
                    ) {
                        Ok(thumbnail) => found.push((entry.clone(), thumbnail)),
                        Err(_) if entry.kind == "video" => shell_fallback.push(entry.clone()),
                        Err(_) => {}
                    }
                }
                Ok((found, shell_fallback))
            })?;
        for (entry, thumb) in thumbnails {
            if let Ok(src) = thumb.finish() {
                if entry.kind == "video" {
                    save_cached_thumb(&app, &scan, &entry, &src);
                }
                results.insert(entry.key, src);
            }
        }
        if !shell_candidates.is_empty() {
            if let Ok(_shell) = Com::init_shell() {
                if let Ok(imaging) = media::Imaging::new() {
                    for entry in shell_candidates {
                        if let Some(src) = imaging.shell_cached_phone_thumbnail(
                            &scan.phone.id,
                            &scan.storage,
                            &entry.folder_persistents,
                            &entry.persistent,
                            &entry.parts,
                        ) {
                            save_cached_thumb(&app, &scan, &entry, &src);
                            results.insert(entry.key, src);
                        }
                    }
                }
            }
        }
        Ok(results)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_read_audio(
    app: AppHandle,
    scan_id: String,
    key: String,
) -> Result<Response> {
    tauri::async_runtime::spawn_blocking(move || {
        with_media(&app, &scan_id, &key, |device, object, entry| {
            read_audio_bytes(device, object, entry).map(Response::new)
        })
    })
    .await
    .map_err(message)?
}

fn read_audio_bytes(device: &Device, object: &Object, entry: &Entry) -> Result<Vec<u8>> {
    if entry.kind != "audio" || entry.bytes == 0 || entry.bytes > AUDIO_PREVIEW_LIMIT {
        return Err("The audio file is empty or exceeds the preview limit.".into());
    }
    let bytes = media::read_bounded(device.stream(&object.id, false)?, entry.bytes)?;
    if bytes.len() as u64 != entry.bytes {
        return Err("The audio file could not be read completely.".into());
    }
    Ok(bytes)
}

#[tauri::command]
pub(crate) async fn android_open_media(
    app: AppHandle,
    scan_id: String,
    key: String,
    choose_app: Option<bool>,
) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = with_media(&app, &scan_id, &key, |device, object, entry| {
            stage_media(&app, device, object, entry, entry.bytes)
        })?;
        let _shell = Com::init_shell()?;
        media::open_default(&path, choose_app.unwrap_or(false))
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_open_location(
    app: AppHandle,
    scan_id: String,
    key: String,
) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AndroidState>();
        let scan = current(&state, &scan_id)?;
        let entry = scan
            .files
            .iter()
            .find(|item| item.key == key)
            .cloned()
            .ok_or_else(|| "File not found in this scan.".to_string())?;
        let _shell = Com::init_shell()?;
        media::open_phone_location(
            &scan.phone.id,
            &scan.storage,
            &entry.folder_persistents,
            &entry.persistent,
            &entry.parts,
        )
    })
    .await
    .map_err(message)?
}

const SIMILAR_IMAGE_LIMIT: usize = 3000;

#[derive(Clone, Serialize)]
pub(crate) struct SimilarGroup {
    files: Vec<Entry>,
    recommended_key: String,
    sharpness: HashMap<String, f32>,
}

#[derive(Serialize)]
pub(crate) struct SimilarReport {
    groups: Vec<SimilarGroup>,
    examined: usize,
    cached_hits: usize,
    unreadable: usize,
    limited: bool,
    scope: String,
}

#[derive(Clone, Serialize)]
pub(crate) struct QualityIssue {
    file: Entry,
    reason: &'static str,
    sharpness: f32,
    luma_mean: f32,
    luma_std: f32,
}

#[derive(Serialize)]
pub(crate) struct QualityReport {
    items: Vec<QualityIssue>,
    examined: usize,
    cached_hits: usize,
    unreadable: usize,
    limited: bool,
    scope: String,
    sensitivity: String,
}

fn image_cache_key(entry: &Entry) -> Option<String> {
    let time = entry.time.as_deref()?;
    if !entry.time_modified || entry.persistent.is_empty() {
        return None;
    }
    Some(
        blake3::hash(format!("{}\0{}\0{time}", entry.persistent, entry.bytes).as_bytes())
            .to_hex()
            .to_string(),
    )
}

fn best_shot_score(entry: &Entry, sig: &media::ImageSignature) -> f32 {
    let sharp = (sig.sharpness.max(1.0)).ln() * 2.2;
    let size = (entry.bytes.max(1) as f32).ln() * 0.9;
    let dcim_bonus = if entry.folder.eq_ignore_ascii_case("dcim") {
        0.8
    } else {
        0.0
    };
    let readonly_bonus = if !entry.deletable { 0.5 } else { 0.0 };
    sharp + size + dcim_bonus + readonly_bonus
}

fn classify_quality_issue(sig: &media::ImageSignature, sensitivity: &str) -> Option<&'static str> {
    if sig.luma_mean < 22.0 && sig.luma_std < 18.0 {
        return Some("dark");
    }
    if sig.luma_mean > 240.0 && sig.luma_std < 16.0 {
        return Some("overexposed");
    }
    let blur_threshold = match sensitivity {
        "strict" => 18.0,
        "loose" => 55.0,
        _ => 32.0,
    };
    if sig.sharpness < blur_threshold {
        return Some("blurry");
    }
    None
}

fn resolve_or_cache_signature<'a>(
    device: &Device,
    storage: &wpd::Storage,
    imaging: &media::Imaging,
    entry: &'a Entry,
    parents: &mut HashMap<&'a str, String>,
    cache: &mut ImageCache,
    cancel: &AtomicBool,
) -> (Result<media::ImageSignature>, bool) {
    let key = image_cache_key(entry);
    if let Some(cached) = key.as_ref().and_then(|k| cache.signatures.get(k)).copied() {
        return (Ok(cached), true);
    }
    let computed = (|| {
        check_cancel(cancel)?;
        let folder = entry.path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let cached_parent = parents.get(folder).and_then(|parent| {
            if entry.persistent.is_empty() {
                return None;
            }
            device
                .object(&entry.object_id)
                .ok()
                .filter(|object| &object.parent == parent && object_matches(object, entry))
        });
        let object = match cached_parent {
            Some(object) => object,
            None => {
                let object = resolve(device, storage, entry, false, cancel)?;
                parents.insert(folder, object.parent.clone());
                object
            }
        };
        let signature = |thumbnail, limit| {
            device
                .stream(&object.id, thumbnail)
                .and_then(|stream| media::read_bounded(stream, limit))
                .and_then(|bytes| imaging.signature(&bytes))
        };
        signature(true, media::THUMBNAIL_LIMIT).or_else(|err| {
            if entry.bytes <= media::IMAGE_LIMIT {
                signature(false, media::IMAGE_LIMIT)
            } else {
                Err(err)
            }
        })
    })();
    if let Ok(sig) = computed {
        if let Some(k) = key {
            if cache.signatures.len() < MAX_OBJECTS {
                cache.signatures.insert(k, sig);
            }
        }
    }
    (computed, false)
}

fn find_similar(
    scan: &Scan,
    folder_filter: Option<&str>,
    cancel: &AtomicBool,
    active_device: &Mutex<Option<CancelHandle>>,
    pulse: &mut AndroidPulse,
    cache: &mut ImageCache,
) -> Result<SimilarReport> {
    let scope = folder_filter.unwrap_or("").trim();
    pulse.send(true, || AndroidProgress {
        stage: "opening",
        ..Default::default()
    });
    let _com = Com::init()?;
    let (device, storage) = checked_device(scan, false)?;
    let _active_guard = ActiveDeviceGuard::register(active_device, &device);
    let imaging = media::Imaging::new()?;
    let exact_copies: HashSet<_> = scan
        .duplicates
        .iter()
        .flat_map(|group| group.files.iter().skip(1).map(|entry| entry.key.as_str()))
        .collect();
    let mut candidates: Vec<_> = scan
        .files
        .iter()
        .filter(|entry| {
            entry.kind == "image"
                && entry.bytes > 0
                && (scope.is_empty() || entry.folder == scope)
                && !exact_copies.contains(entry.key.as_str())
        })
        .collect();
    candidates.sort_by(|a, b| b.time.cmp(&a.time));
    let limited = candidates.len() > SIMILAR_IMAGE_LIMIT;
    let total = candidates.len().min(SIMILAR_IMAGE_LIMIT);
    pulse.send(true, || AndroidProgress {
        stage: "similar",
        total: Some(total),
        ..Default::default()
    });
    let mut groups: Vec<(media::ImageSignature, Vec<(Entry, media::ImageSignature)>)> = Vec::new();
    let mut parents = HashMap::<&str, String>::new();
    let mut examined = 0;
    let mut cached_hits = 0;
    let mut unreadable = 0;
    for entry in candidates.into_iter().take(SIMILAR_IMAGE_LIMIT) {
        check_cancel(cancel)?;
        examined += 1;
        let (signature, hit) = resolve_or_cache_signature(
            &device,
            &storage,
            &imaging,
            entry,
            &mut parents,
            cache,
            cancel,
        );
        if hit {
            cached_hits += 1;
        }
        pulse.send(false, || AndroidProgress {
            stage: "similar",
            path: entry.path.clone(),
            completed: examined,
            total: Some(total),
            ..Default::default()
        });
        let Ok(signature) = signature else {
            unreadable += 1;
            continue;
        };
        if let Some((_, files)) = groups
            .iter_mut()
            .filter_map(|(head, files)| signature.distance(*head).map(|distance| (distance, files)))
            .min_by_key(|(distance, _)| *distance)
        {
            files.push((entry.clone(), signature));
        } else {
            groups.push((signature, vec![(entry.clone(), signature)]));
        }
    }
    let mut groups: Vec<SimilarGroup> = groups
        .into_iter()
        .filter_map(|(_, group)| {
            if group.len() <= 1 {
                return None;
            }
            let recommended_key = group
                .iter()
                .max_by(|(a_entry, a_sig), (b_entry, b_sig)| {
                    best_shot_score(a_entry, a_sig)
                        .total_cmp(&best_shot_score(b_entry, b_sig))
                        .then_with(|| a_entry.time.cmp(&b_entry.time))
                })
                .map(|(entry, _)| entry.key.clone())
                .unwrap_or_default();
            let mut sharpness = HashMap::new();
            let mut files = Vec::with_capacity(group.len());
            for (entry, sig) in group {
                sharpness.insert(entry.key.clone(), (sig.sharpness * 10.0).round() / 10.0);
                files.push(entry);
            }
            Some(SimilarGroup {
                files,
                recommended_key,
                sharpness,
            })
        })
        .collect();
    groups.sort_by_key(|group| std::cmp::Reverse(group.files.len()));
    Ok(SimilarReport {
        groups,
        examined,
        cached_hits,
        unreadable,
        limited,
        scope: scope.to_string(),
    })
}

fn find_quality_issues(
    scan: &Scan,
    folder_filter: Option<&str>,
    sensitivity: &str,
    cancel: &AtomicBool,
    active_device: &Mutex<Option<CancelHandle>>,
    pulse: &mut AndroidPulse,
    cache: &mut ImageCache,
) -> Result<QualityReport> {
    let scope = folder_filter.unwrap_or("").trim();
    pulse.send(true, || AndroidProgress {
        stage: "opening",
        ..Default::default()
    });
    let _com = Com::init()?;
    let (device, storage) = checked_device(scan, false)?;
    let _active_guard = ActiveDeviceGuard::register(active_device, &device);
    let imaging = media::Imaging::new()?;
    let mut candidates: Vec<_> = scan
        .files
        .iter()
        .filter(|entry| {
            entry.kind == "image"
                && entry.bytes > 0
                && !is_screenshot_entry(entry)
                && (scope.is_empty() || entry.folder == scope)
        })
        .collect();
    candidates.sort_by(|a, b| b.time.cmp(&a.time));
    let limited = candidates.len() > SIMILAR_IMAGE_LIMIT;
    let total = candidates.len().min(SIMILAR_IMAGE_LIMIT);
    pulse.send(true, || AndroidProgress {
        stage: "quality",
        total: Some(total),
        ..Default::default()
    });
    let mut items = Vec::new();
    let mut parents = HashMap::<&str, String>::new();
    let mut examined = 0;
    let mut cached_hits = 0;
    let mut unreadable = 0;
    for entry in candidates.into_iter().take(SIMILAR_IMAGE_LIMIT) {
        check_cancel(cancel)?;
        examined += 1;
        let (signature, hit) = resolve_or_cache_signature(
            &device,
            &storage,
            &imaging,
            entry,
            &mut parents,
            cache,
            cancel,
        );
        if hit {
            cached_hits += 1;
        }
        pulse.send(false, || AndroidProgress {
            stage: "quality",
            path: entry.path.clone(),
            completed: examined,
            total: Some(total),
            ..Default::default()
        });
        let Ok(sig) = signature else {
            unreadable += 1;
            continue;
        };
        if let Some(reason) = classify_quality_issue(&sig, sensitivity) {
            items.push(QualityIssue {
                file: entry.clone(),
                reason,
                sharpness: (sig.sharpness * 10.0).round() / 10.0,
                luma_mean: (sig.luma_mean * 10.0).round() / 10.0,
                luma_std: (sig.luma_std * 10.0).round() / 10.0,
            });
        }
    }
    items.sort_by(|a, b| {
        let rank = |reason: &str| match reason {
            "dark" => 0,
            "overexposed" => 1,
            _ => 2,
        };
        rank(a.reason)
            .cmp(&rank(b.reason))
            .then_with(|| a.sharpness.total_cmp(&b.sharpness))
    });
    Ok(QualityReport {
        items,
        examined,
        cached_hits,
        unreadable,
        limited,
        scope: scope.to_string(),
        sensitivity: sensitivity.to_string(),
    })
}

fn load_image_cache(app: &AppHandle, scan: &Scan, cache: &mut ImageCache) -> Option<PathBuf> {
    let cache_path = app
        .path()
        .app_local_data_dir()
        .ok()
        .map(|dir| dir.join("android-image-cache-v1.json"));
    if cache.storage.is_empty() {
        if let Some(loaded) = cache_path.as_deref().and_then(ImageCache::load) {
            *cache = loaded;
        }
    }
    sync_image_cache(scan, cache);
    cache_path
}

#[tauri::command]
pub(crate) async fn android_find_similar(
    app: AppHandle,
    scan_id: String,
    folder: Option<String>,
    on_progress: Channel<AndroidProgress>,
) -> Result<SimilarReport> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AndroidState>();
        let _busy = state
            .busy
            .try_lock()
            .map_err(|_| "A phone operation is already running.")?;
        let _transfer = state.transfers.lock().map_err(message)?;
        let scan = current(&state, &scan_id)?;
        let mut images = state.images.lock().map_err(message)?;
        let cache_path = load_image_cache(&app, &scan, &mut images);
        state.cancel.store(false, Ordering::Relaxed);
        state.scanning.store(true, Ordering::Relaxed);
        let result = find_similar(
            &scan,
            folder.as_deref(),
            &state.cancel,
            &state.active_device,
            &mut AndroidPulse::new(Some(on_progress)),
            &mut images,
        );
        state.scanning.store(false, Ordering::Relaxed);
        if let Some(path) = cache_path.filter(|_| !images.storage.is_empty()) {
            let _ = images.save(&path);
        }
        result
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_find_quality_issues(
    app: AppHandle,
    scan_id: String,
    folder: Option<String>,
    sensitivity: Option<String>,
    on_progress: Channel<AndroidProgress>,
) -> Result<QualityReport> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AndroidState>();
        let _busy = state
            .busy
            .try_lock()
            .map_err(|_| "A phone operation is already running.")?;
        let _transfer = state.transfers.lock().map_err(message)?;
        let scan = current(&state, &scan_id)?;
        let mut images = state.images.lock().map_err(message)?;
        let cache_path = load_image_cache(&app, &scan, &mut images);
        let level = match sensitivity.as_deref() {
            Some("strict") => "strict",
            Some("loose") => "loose",
            _ => "balanced",
        };
        state.cancel.store(false, Ordering::Relaxed);
        state.scanning.store(true, Ordering::Relaxed);
        let result = find_quality_issues(
            &scan,
            folder.as_deref(),
            level,
            &state.cancel,
            &state.active_device,
            &mut AndroidPulse::new(Some(on_progress)),
            &mut images,
        );
        state.scanning.store(false, Ordering::Relaxed);
        if let Some(path) = cache_path.filter(|_| !images.storage.is_empty()) {
            let _ = images.save(&path);
        }
        result
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_cleanup(
    app: AppHandle,
    scan_id: String,
    keys: Vec<String>,
    mode: CleanupMode,
    on_progress: Channel<TransferProgress>,
) -> Result<CleanupResult> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AndroidState>();
        let _busy = state
            .busy
            .try_lock()
            .map_err(|_| "A phone operation is already running.")?;
        let _transfer = state.transfers.lock().map_err(message)?;
        let scan = current(&state, &scan_id)?;
        *state.latest.lock().map_err(message)? = None;
        state.cancel.store(false, Ordering::Relaxed);
        state.scanning.store(true, Ordering::Relaxed);
        let mut pulse = TransferPulse::new(Some(on_progress), keys.len(), 0);
        let outcome = clean(
            &scan,
            &backup_root(&app)?,
            &keys,
            mode,
            &state.cancel,
            &state.active_device,
            &mut pulse,
        );
        state.scanning.store(false, Ordering::Relaxed);
        let (mut report, live_free) = outcome?;
        if report.stopped.is_none() {
            let updated = Arc::new(prune_scan_after_removal(
                &scan,
                &report.removed_keys,
                live_free,
                report.freed,
            ));
            *state.latest.lock().map_err(message)? = Some(updated.clone());
            report.updated_scan = Some(updated);
        }
        Ok(report)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_archive(
    app: AppHandle,
    scan_id: String,
    keys: Vec<String>,
    target_dir: String,
    remove_after: bool,
    on_progress: Channel<TransferProgress>,
) -> Result<ArchiveResult> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AndroidState>();
        let _busy = state
            .busy
            .try_lock()
            .map_err(|_| "A phone operation is already running.")?;
        let _transfer = state.transfers.lock().map_err(message)?;
        let scan = current(&state, &scan_id)?;
        let target_root = validate_archive_target(&target_dir)?;
        if remove_after {
            *state.latest.lock().map_err(message)? = None;
        }
        state.cancel.store(false, Ordering::Relaxed);
        state.scanning.store(true, Ordering::Relaxed);
        let outcome = (|| -> Result<(ArchiveResult, Option<u64>)> {
            let _com = Com::init()?;
            let (device, storage) = checked_device(&scan, remove_after)?;
            let _active_guard = ActiveDeviceGuard::register(&state.active_device, &device);
            let source = WpdFileSource::new(device, storage, &state.cancel);
            let mut pulse = TransferPulse::new(Some(on_progress), keys.len(), 0);
            let report = archive_selection(
                &scan,
                &target_root,
                &keys,
                remove_after,
                &source,
                &state.cancel,
                &mut pulse,
            )?;
            let live_free = if remove_after && report.stopped.is_none() && !report.cancelled {
                source.device.internal_storage().ok().and_then(|s| s.free)
            } else {
                None
            };
            Ok((report, live_free))
        })();
        state.scanning.store(false, Ordering::Relaxed);
        let (mut report, live_free) = outcome?;
        if remove_after && report.stopped.is_none() {
            let updated = Arc::new(prune_scan_after_removal(
                &scan,
                &report.removed_keys,
                live_free,
                report.freed,
            ));
            *state.latest.lock().map_err(message)? = Some(updated.clone());
            report.updated_scan = Some(updated);
        }
        Ok(report)
    })
    .await
    .map_err(message)?
}

fn read_backup(folder: &Path) -> Result<Backup> {
    require_plain_directory(folder)?;
    let json = fs::read(folder.join("backup.json")).map_err(message)?;
    let mut backup: Backup = serde_json::from_slice(&json).map_err(message)?;
    if folder.file_name().and_then(|name| name.to_str()) != Some(backup.id.as_str())
        || !folder.join(payload_name(&backup.original)?).is_file()
    {
        return Err("The local backup is incomplete.".into());
    }
    backup.removed = folder.join("removed").is_file();
    Ok(backup)
}

#[tauri::command]
pub(crate) async fn android_list_backups(app: AppHandle) -> Result<Vec<Backup>> {
    tauri::async_runtime::spawn_blocking(move || {
        let entries = match fs::read_dir(backup_root(&app)?) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.to_string()),
        };
        let mut backups: Vec<_> = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                if !entry.file_type().ok()?.is_dir() {
                    return None;
                }
                read_backup(&entry.path()).ok()
            })
            .collect();
        backups.sort_by(|left, right| right.created.cmp(&left.created));
        Ok(backups)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn android_show_backup(app: AppHandle, id: String) -> Result<()> {
    let id = Uuid::parse_str(&id).map_err(message)?.to_string();
    let root = backup_root(&app)?;
    let path = tauri::async_runtime::spawn_blocking(move || {
        require_plain_directory(&root)?;
        let folder = root.join(id);
        let backup = read_backup(&folder)?;
        let path = folder.join(payload_name(&backup.original)?);
        let hash = hash_reader(
            File::open(&path).map_err(message)?,
            backup.bytes,
            std::io::sink(),
            &AtomicBool::new(false),
        )?;
        if hash != backup.hash {
            return Err("The backup checksum does not match.".to_string());
        }
        Ok(path.to_string_lossy().into_owned())
    })
    .await
    .map_err(message)??;
    super::commands::open_in_explorer(path, Some(true)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::io::Cursor;

    const PHOTO: &[u8] = b"\x89PNG\r\n\x1a\nfixture";

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("cleandisk-android-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn backups(&self) -> Vec<Backup> {
            fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| read_backup(&entry.unwrap().path()).unwrap())
                .collect()
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct TestPhone<'a> {
        backup: &'a TestDirectory,
        files: HashMap<&'static str, Vec<u8>>,
        removed: RefCell<Vec<String>>,
        reject_delete: bool,
        expect_backup: bool,
        reads: Cell<usize>,
        change_second_read: bool,
    }

    impl FileSource for TestPhone<'_> {
        fn locate(&self, entry: &Entry, _: bool) -> Result<Object> {
            let bytes = self
                .files
                .get(entry.key.as_str())
                .ok_or("File is no longer present")?;
            Ok(Object {
                id: entry.key.clone(),
                name: entry.parts.last().unwrap().clone(),
                parent: "parent".into(),
                persistent: entry.persistent.clone(),
                size: Some(bytes.len() as u64),
                time: entry.time.clone(),
                time_modified: entry.time_modified,
                folder: false,
                functional: false,
                protected: false,
                deletable: true,
            })
        }

        fn read(&self, object: &Object) -> Result<Box<dyn Read>> {
            self.reads.set(self.reads.get() + 1);
            let mut bytes = self.files[object.id.as_str()].clone();
            if self.change_second_read && self.reads.get() == 2 {
                bytes[0] ^= 1;
            }
            Ok(Box::new(Cursor::new(bytes)))
        }

        fn remove(&self, object: &Object) -> Result<()> {
            let backups = self.backup.backups();
            assert_eq!(backups.len(), usize::from(self.expect_backup));
            if self.expect_backup {
                assert_eq!(
                    backups[0].hash,
                    blake3::hash(&self.files[object.id.as_str()])
                        .to_hex()
                        .to_string()
                );
                assert!(!backups[0].removed);
            }
            if self.reject_delete {
                return Err("The phone disconnected".into());
            }
            self.removed.borrow_mut().push(object.id.clone());
            Ok(())
        }
    }

    fn fixture() -> Scan {
        let files: Vec<_> = ["original", "duplicate"]
            .into_iter()
            .map(|name| {
                let file = format!("{name}.png");
                Entry {
                    key: name.into(),
                    path: format!("DCIM/Camera/{file}"),
                    bytes: PHOTO.len() as u64,
                    kind: "image",
                    deletable: true,
                    folder: "DCIM".into(),
                    time: Some("2026-12-12T10:00:00".into()),
                    time_modified: true,
                    parts: vec!["DCIM".into(), "Camera".into(), file],
                    folder_persistents: vec!["dcim-puid".into(), "camera-puid".into()],
                    persistent: name.into(),
                    object_id: name.into(),
                }
            })
            .collect();
        Scan {
            id: "scan".into(),
            capacity: None,
            free: None,
            folders: BTreeMap::new(),
            categories: BTreeMap::new(),
            largest: Vec::new(),
            files: files.clone(),
            duplicate_scan: true,
            duplicate_scope: String::new(),
            duplicate_min_bytes: 0,
            duplicate_candidates: files.len(),
            duplicate_candidates_100k: 0,
            duplicate_candidates_1m: 0,
            duplicate_candidates_10m: 0,
            deletable_bytes: files.iter().map(|entry| entry.bytes).sum(),
            deletable_files: files.len(),
            screenshots_bytes: 0,
            screenshots_files: 0,
            old_files_bytes: 0,
            old_files_count: 0,
            buckets: Vec::new(),
            social_sources: Vec::new(),
            history_diff: None,
            compared: files.len(),
            unreadable: 0,
            months: vec!["2026-12".into()],
            duplicates: vec![DuplicateGroup {
                hash: blake3::hash(PHOTO).to_hex().to_string(),
                files,
            }],
            skipped: 0,
            phone: Phone {
                id: "phone".into(),
                name: "Test Android".into(),
                model: "Example model".into(),
                manufacturer: "Example".into(),
                capacity: None,
                free: None,
            },
            storage: "internal".into(),
        }
    }

    fn phone(backup: &TestDirectory) -> TestPhone<'_> {
        TestPhone {
            backup,
            files: HashMap::from([("original", PHOTO.to_vec()), ("duplicate", PHOTO.to_vec())]),
            removed: RefCell::new(Vec::new()),
            reject_delete: false,
            expect_backup: true,
            reads: Cell::new(0),
            change_second_read: false,
        }
    }

    #[test]
    #[ignore = "requires a connected, unlocked Android device in USB file transfer mode"]
    fn connected_phone_read_only() {
        let _com = Com::init().expect("WPD COM initialization failed");
        let mut failures = Vec::new();
        for id in wpd::usb_devices().expect("WPD device discovery failed") {
            let verify_contents = std::env::var_os("CLEANDISK_ANDROID_VERIFY_CONTENT").is_some();
            let verify_media =
                verify_contents || std::env::var_os("CLEANDISK_ANDROID_VERIFY_MEDIA").is_some();
            let started = Instant::now();
            match scan_device(
                id,
                verify_contents,
                &AtomicBool::new(false),
                None,
                &mut AndroidPulse::new(None),
                &mut SampleCache::default(),
                &Mutex::new(()),
                |_| {
                    println!(
                        "Android inventory ready in {:.1}s",
                        started.elapsed().as_secs_f64()
                    );
                    Ok(())
                },
            ) {
                Ok(scan) => {
                    println!(
                        "Android WPD scan succeeded in {:.1}s: {} shared folders, {} files",
                        started.elapsed().as_secs_f64(),
                        scan.folders.len(),
                        scan.folders.values().map(|usage| usage.files).sum::<u64>()
                    );
                    println!(
                        "Storage metadata: model {}, capacity {}, free space {}, dated files {}",
                        !scan.phone.model.is_empty(),
                        scan.capacity.is_some(),
                        scan.free.is_some(),
                        scan.files
                            .iter()
                            .filter(|entry| entry.time.is_some())
                            .count()
                    );
                    if verify_media {
                        let (device, storage) =
                            checked_device(&scan, false).expect("Open the Android phone again");
                        for kind in ["image", "video", "audio"] {
                            if let Some(entry) = scan.files.iter().rev().find(|entry| {
                                entry.kind == kind
                                    && entry.bytes > 0
                                    && (kind != "audio"
                                        || (entry.path.to_ascii_lowercase().ends_with(".m4a")
                                            && entry.bytes <= AUDIO_PREVIEW_LIMIT))
                            }) {
                                let no_cancel = AtomicBool::new(false);
                                let object = resolve(&device, &storage, entry, false, &no_cancel)
                                    .expect("Resolve the media file");
                                let sample = entry.bytes.min(4096);
                                let stream =
                                    device.stream(&object.id, false).expect("Read media stream");
                                hash_reader(
                                    stream.take(sample),
                                    sample,
                                    std::io::sink(),
                                    &AtomicBool::new(false),
                                )
                                .expect("Read media bytes");
                                println!("Android {kind} stream read succeeded");
                                if kind == "audio" {
                                    let complete = read_audio_bytes(&device, &object, entry)
                                        .expect("Read the M4A for in-app playback");
                                    println!(
                                        "Android M4A read completely: {} bytes",
                                        complete.len()
                                    );
                                    continue;
                                }
                                let imaging =
                                    media::Imaging::new().expect("Open Windows Imaging Component");
                                let thumbnail = device
                                    .stream(&object.id, true)
                                    .and_then(|stream| {
                                        media::read_bounded(stream, media::THUMBNAIL_LIMIT)
                                    })
                                    .and_then(|bytes| imaging.thumbnail(&bytes));
                                println!(
                                    "Android {kind} device thumbnail decoded: {}",
                                    thumbnail.is_ok()
                                );
                                if kind == "video"
                                    && thumbnail.is_err()
                                    && entry.bytes <= INLINE_VIDEO_THUMBNAIL_LIMIT
                                {
                                    let temp = TestDirectory::new();
                                    let path =
                                        temp.0.join(format!("sample.{}", extension(&object.name)));
                                    hash_reader(
                                        device
                                            .stream(&object.id, false)
                                            .expect("Open video stream for thumbnail"),
                                        entry.bytes,
                                        File::create(&path).expect("Create temporary video sample"),
                                        &AtomicBool::new(false),
                                    )
                                    .expect("Copy video for thumbnail");
                                    let image = std::thread::spawn(move || {
                                        let _shell = Com::init_shell()?;
                                        media::Imaging::new()?.video_thumbnail(&path, false)
                                    })
                                    .join()
                                    .expect("Run Windows video thumbnail provider");
                                    println!(
                                        "Android video thumbnail generated by Windows: {}",
                                        image.is_ok()
                                    );
                                }
                            }
                        }
                        if verify_contents {
                            println!("Duplicate check: {} candidates, {} unreadable, {} groups; {} eligible files",
                                scan.compared, scan.unreadable, scan.duplicates.len(), scan.files.iter().filter(|entry| entry.deletable).count());
                        }
                    }
                    if std::env::var_os("CLEANDISK_ANDROID_VERIFY_SIMILAR").is_some() {
                        let similar = find_similar(
                            &scan,
                            None,
                            &AtomicBool::new(false),
                            &Mutex::new(None),
                            &mut AndroidPulse::new(None),
                            &mut ImageCache::default(),
                        )
                        .expect("Run similar-image scan");
                        println!(
                            "Similar images: {} candidates, {} unreadable, {} groups",
                            similar.examined,
                            similar.unreadable,
                            similar.groups.len()
                        );
                    }
                    return;
                }
                Err(error) => failures.push(error),
            }
        }
        panic!(
            "No Android phone was accessible for a read-only scan. USB portable device present: {}. WPD reported: {failures:?}",
            wpd::has_present_usb_device()
        );
    }

    #[test]
    fn rejects_protected_paths_and_selection_of_the_last_copy() {
        for path in [
            "Android/media/duplicate.png",
            "Pictures/App/duplicate.png",
            "Pictures/com.tencent.mm/duplicate.png",
            "DCIM/Camera/.hidden.jpg",
            "DCIM/Camera/../../test.jpg",
            "DCIM/Camera/test.jpg:other",
            "Documents/active.db",
        ] {
            assert!(!cleanup_path(
                &path.split('/').map(str::to_string).collect::<Vec<_>>()
            ));
        }
        assert!(cleanup_path(&[
            "Pictures".into(),
            "Screenshots".into(),
            "截屏.png".into()
        ]));
        assert!(selection(&fixture(), &["original".into(), "duplicate".into()]).is_err());
        assert!(selection(&fixture(), &["unknown".into()]).is_err());
        let unknown_folder = ["自建相册".into(), "旅行.jpg".into()];
        assert!(safe_path(&unknown_folder));
        assert!(!cleanup_path(&unknown_folder));
        assert!(cleanup_path(&[
            "Sounds".into(),
            "CallRecord".into(),
            "call.m4a".into()
        ]));
        assert!(!cleanup_path(&[
            "Sounds".into(),
            "CallRecord".into(),
            "call.db".into()
        ]));
        assert!(!cleanup_path(&[
            "Sounds".into(),
            "com.android.phone".into(),
            "call.m4a".into()
        ]));
    }

    #[test]
    fn backs_up_and_removes_a_standalone_disk_image() {
        let mut scan = fixture();
        scan.duplicates.clear();
        let entry = &mut scan.files[0];
        entry.path = "Documents/disk.iso".into();
        entry.parts = vec!["Documents".into(), "disk.iso".into()];
        entry.kind = file_kind("disk.iso");
        let root = TestDirectory::new();
        let phone = phone(&root);
        let report = clean_selection(
            &scan,
            &root.0,
            selection(&scan, &["original".into()]).unwrap(),
            &phone,
            CleanupMode::Backup,
        )
        .unwrap();
        assert_eq!(report.removed, 1);
        assert_eq!(root.backups()[0].original, "Documents/disk.iso");
    }

    #[test]
    fn directly_removes_an_undated_file_without_a_backup_only_when_bytes_match() {
        let mut scan = fixture();
        scan.duplicates.clear();
        scan.files[0].time = None;
        let keys = ["original".into()];
        for changed in [false, true] {
            let root = TestDirectory::new();
            let mut phone = phone(&root);
            phone.expect_backup = false;
            phone.change_second_read = changed;
            let report = clean_selection(
                &scan,
                &root.0,
                selection(&scan, &keys).unwrap(),
                &phone,
                CleanupMode::Direct,
            )
            .unwrap();
            assert_eq!(phone.reads.get(), 2);
            assert_eq!(report.removed, usize::from(!changed));
            assert_eq!(report.stopped.is_some(), changed);
            assert_eq!(phone.removed.borrow().is_empty(), changed);
            assert!(root.backups().is_empty());
        }
    }

    #[test]
    fn filters_by_month_and_sorts_undated_files_last() {
        let mut scan = fixture();
        scan.files[0].time = None;
        scan.files[1].time = Some("2026-11-01T09:05:00".into());
        let mut filter = FileFilter {
            folder: "DCIM".into(),
            parent: None,
            kind: "image".into(),
            query: String::new(),
            month: String::new(),
            bucket: String::new(),
            social_source: String::new(),
            order: "oldest".into(),
            offset: 0,
            limit: None,
        };
        assert_eq!(file_page(&scan, &filter).rows[0].key, "duplicate");
        filter.month = "2026-11".into();
        assert_eq!(file_page(&scan, &filter).total, 1);
        filter.month = "unknown".into();
        assert_eq!(file_page(&scan, &filter).rows[0].key, "original");
        filter.parent = Some("DCIM".into());
        assert_eq!(file_page(&scan, &filter).total, 0);
        filter.parent = Some("DCIM/Camera".into());
        assert_eq!(file_page(&scan, &filter).total, 1);
    }

    #[test]
    fn confirms_duplicates_across_extensions_and_checks_the_full_tail() {
        let mut scan = fixture();
        let mut original = vec![1; FULL_READ_LIMIT as usize + 1];
        scan.files
            .iter_mut()
            .for_each(|entry| entry.bytes = original.len() as u64);
        let mut third = scan.files[0].clone();
        third.key = "different-tail".into();
        third.persistent = third.key.clone();
        third.path = "Documents/archive.zip".into();
        scan.files[1].path = "Download/copy.bin".into();
        scan.files[1].deletable = false;
        scan.files.push(third);
        let same = original.clone();
        *original.last_mut().unwrap() = 2;
        let mut progress = Vec::new();
        let (groups, checked, unreadable) = duplicate_groups(
            &scan.files,
            &AtomicBool::new(false),
            |file| {
                Ok(Cursor::new(if file.key == "different-tail" {
                    original.clone()
                } else {
                    same.clone()
                }))
            },
            |stage, done, total| progress.push((stage, done, total)),
            &mut SampleCache::default(),
            true,
        )
        .unwrap();
        assert_eq!(checked, 3);
        assert_eq!(unreadable, 0);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2);
        assert!(groups[0].files.iter().any(|file| !file.deletable));
        assert_eq!(progress.first(), Some(&("sampling", 0, 3)));
        assert_eq!(progress.last(), Some(&("verifying", 3, 3)));
    }

    #[test]
    fn cached_samples_skip_mismatches_but_recheck_duplicate_contents() {
        let mut scan = fixture();
        let mut other = scan.files[0].clone();
        other.key = "other".into();
        other.persistent = "other".into();
        scan.files.push(other);
        let mut cache = SampleCache::default();
        let opens = Cell::new(0);
        for pass in 0..2 {
            opens.set(0);
            let (groups, _, _) = duplicate_groups(
                &scan.files,
                &AtomicBool::new(false),
                |file| {
                    opens.set(opens.get() + 1);
                    let mut bytes = PHOTO.to_vec();
                    if file.key == "other" || (pass == 1 && file.key == "duplicate") {
                        bytes[0] ^= 1;
                    }
                    Ok(Cursor::new(bytes))
                },
                |_, _, _| {},
                &mut cache,
                true,
            )
            .unwrap();
            assert_eq!(opens.get(), if pass == 0 { 3 } else { 2 });
            assert_eq!(groups.len(), usize::from(pass == 0));
        }
    }

    #[test]
    fn scoped_duplicate_scan_preserves_cache_and_counts_candidates_by_threshold() {
        let mut scan = fixture();
        scan.files[0].bytes = DUP_THRESHOLD_1M + 10;
        scan.files[1].bytes = DUP_THRESHOLD_1M + 10;
        let mut small_a = scan.files[0].clone();
        small_a.key = "small-a".into();
        small_a.persistent = "small-a".into();
        small_a.bytes = 512;
        small_a.folder = "Pictures".into();
        let mut small_b = small_a.clone();
        small_b.key = "small-b".into();
        small_b.persistent = "small-b".into();
        scan.files.push(small_a);
        scan.files.push(small_b);
        assert_eq!(count_duplicate_candidates(&scan.files, 0), 4);
        assert_eq!(
            count_duplicate_candidates(&scan.files, DUP_THRESHOLD_100K),
            2
        );
        assert_eq!(count_duplicate_candidates(&scan.files, DUP_THRESHOLD_1M), 2);
        assert_eq!(
            count_duplicate_candidates(&scan.files, DUP_THRESHOLD_10M),
            0
        );

        let mut cache = SampleCache {
            storage: "test".into(),
            hashes: HashMap::from([("existing-other-folder".into(), "abc".into())]),
        };
        let scoped: Vec<Entry> = scan
            .files
            .iter()
            .filter(|entry| entry.folder == "Pictures")
            .cloned()
            .collect();
        let (groups, compared, _) = duplicate_groups(
            &scoped,
            &AtomicBool::new(false),
            |_| Ok(Cursor::new(vec![7_u8; 512])),
            |_, _, _| {},
            &mut cache,
            false,
        )
        .unwrap();
        assert_eq!(compared, 2);
        assert_eq!(groups.len(), 1);
        assert!(cache.hashes.contains_key("existing-other-folder"));
    }

    #[test]
    fn filename_free_sample_cache_replaces_the_previous_copy() {
        let directory = TestDirectory::new();
        let path = directory.0.join("android-samples-v1.json");
        let mut cache = SampleCache {
            storage: "storage-fingerprint".into(),
            hashes: HashMap::from([("metadata-fingerprint".into(), "old".into())]),
        };
        cache.save(&path).unwrap();
        cache
            .hashes
            .insert("metadata-fingerprint".into(), "new".into());
        cache.save(&path).unwrap();
        let restored = SampleCache::load(&path).unwrap();
        assert_eq!(restored.storage, cache.storage);
        assert_eq!(restored.hashes, cache.hashes);
    }

    #[test]
    fn records_verified_backup_before_deleting_only_the_selected_duplicate() {
        let scan = fixture();
        let root = TestDirectory::new();
        let phone = phone(&root);
        let report = clean_selection(
            &scan,
            &root.0,
            selection(&scan, &["duplicate".into()]).unwrap(),
            &phone,
            CleanupMode::Backup,
        )
        .unwrap();
        assert_eq!(report.removed, 1);
        assert_eq!(report.freed, PHOTO.len() as u64);
        assert_eq!(*phone.removed.borrow(), ["duplicate"]);
        assert!(root.backups()[0].removed);
    }

    #[test]
    fn changed_source_or_failed_backup_prevents_deletion() {
        let scan = fixture();
        let root = TestDirectory::new();
        let mut phone = phone(&root);
        phone.files.get_mut("duplicate").unwrap()[8] = b'X';
        let report = clean_selection(
            &scan,
            &root.0,
            selection(&scan, &["duplicate".into()]).unwrap(),
            &phone,
            CleanupMode::Backup,
        )
        .unwrap();
        assert!(report.stopped.is_some());
        assert!(root.backups().is_empty());
        assert!(phone.removed.borrow().is_empty());
        let blocked = root.0.join("not-a-directory");
        fs::write(&blocked, b"occupied").unwrap();
        assert!(clean_selection(
            &scan,
            &blocked,
            selection(&scan, &["duplicate".into()]).unwrap(),
            &phone,
            CleanupMode::Backup,
        )
        .is_err());
        assert!(phone.removed.borrow().is_empty());
    }

    #[test]
    fn changed_retained_copy_or_disconnection_leaves_recoverable_backup() {
        let scan = fixture();
        for disconnect in [false, true] {
            let root = TestDirectory::new();
            let mut phone = phone(&root);
            if disconnect {
                phone.reject_delete = true;
            } else {
                phone.files.get_mut("original").unwrap()[8] = b'X';
            }
            let report = clean_selection(
                &scan,
                &root.0,
                selection(&scan, &["duplicate".into()]).unwrap(),
                &phone,
                CleanupMode::Backup,
            )
            .unwrap();
            assert!(report.stopped.is_some());
            assert_eq!(report.removed, 0);
            assert!(phone.removed.borrow().is_empty());
            let backups = root.backups();
            assert_eq!(backups.len(), 1);
            assert!(!backups[0].removed);
        }
    }

    #[test]
    fn smart_buckets_and_social_sources_classify_shared_entries() {
        let mut scan = fixture();
        let make = |key: &str, path: &str, bytes: u64, time: Option<&str>| {
            let parts: Vec<String> = path.split('/').map(str::to_string).collect();
            let folder = parts[0].clone();
            let name = parts.last().unwrap().clone();
            Entry {
                key: key.into(),
                path: path.into(),
                bytes,
                kind: file_kind(&name),
                deletable: true,
                folder,
                time: time.map(str::to_string),
                time_modified: true,
                parts,
                folder_persistents: Vec::new(),
                persistent: key.into(),
                object_id: key.into(),
            }
        };
        scan.files = vec![
            make(
                "vid",
                "DCIM/Camera/trip.mp4",
                60 * 1024 * 1024,
                Some("2025-01-01T10:00:00"),
            ),
            make(
                "scr",
                "Pictures/Screenshots/Screenshot_2026.jpg",
                500_000,
                Some("2026-12-01T10:00:00"),
            ),
            make(
                "rec",
                "Pictures/ScreenRecordings/SVID_2026.mp4",
                20 * 1024 * 1024,
                Some("2026-12-01T10:00:00"),
            ),
            make(
                "dy",
                "Pictures/douyin/comment/comment_1.png",
                98_000,
                Some("2026-12-10T10:00:00"),
            ),
            make(
                "tb",
                "Pictures/tb_image_share_123.png",
                120_000,
                Some("2026-12-10T10:00:00"),
            ),
            make(
                "apk",
                "Download/app-release.apk",
                30 * 1024 * 1024,
                Some("2026-10-01T10:00:00"),
            ),
            make(
                "aud",
                "Sounds/CallRecord/call.m4a",
                2_000_000,
                Some("2026-11-01T10:00:00"),
            ),
        ];
        let (buckets, social) = compute_buckets_and_social(&scan.files, "2026-06-01");
        let ids: HashSet<&str> = buckets.iter().map(|b| b.id).collect();
        assert!(ids.contains("large_video"));
        assert!(ids.contains("screenshots"));
        assert!(ids.contains("screen_recordings"));
        assert!(ids.contains("social_media"));
        assert!(ids.contains("installers"));
        assert!(ids.contains("recordings"));
        assert!(ids.contains("old_large"));
        let social_ids: HashSet<&str> = social.iter().map(|s| s.id).collect();
        assert!(social_ids.contains("douyin"));
        assert!(social_ids.contains("taobao"));
    }

    #[test]
    fn history_diff_tracks_growth_and_anonymizes_custom_folders() {
        let dir = TestDirectory::new();
        let path = dir.0.join("android-history-v1.json");
        let mut scan = fixture();
        scan.capacity = Some(500 * 1024 * 1024 * 1024);
        scan.free = Some(300 * 1024 * 1024 * 1024);
        scan.folders.insert(
            "DCIM".into(),
            Usage {
                files: 10,
                bytes: 10 * 1024 * 1024,
            },
        );
        scan.folders.insert(
            "MySecretAlbum".into(),
            Usage {
                files: 2,
                bytes: 5 * 1024 * 1024,
            },
        );
        assert!(update_android_history(&scan, &path).is_none());

        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("MySecretAlbum"));
        assert!(raw.contains("__custom__"));

        scan.free = Some(298 * 1024 * 1024 * 1024);
        scan.folders.get_mut("DCIM").unwrap().bytes = 25 * 1024 * 1024;
        let diff = update_android_history(&scan, &path).unwrap();
        assert_eq!(diff.used_delta_bytes, Some(2 * 1024 * 1024 * 1024));
        assert_eq!(diff.scanned_delta_bytes, 15 * 1024 * 1024);
        assert_eq!(diff.top_growers[0].folder, "DCIM");
    }

    #[test]
    fn structured_archive_preserves_hierarchy_reuses_identical_and_rejects_system_dirs() {
        assert!(validate_archive_target(r"C:\Windows\Temp").is_err());
        assert!(validate_archive_target(r"\\server\share\dir").is_err());
        assert!(validate_archive_target("relative\\path").is_err());

        let scan = fixture();
        let backup_dir = TestDirectory::new();
        let archive_dir = TestDirectory::new();
        let mut dev = phone(&backup_dir);
        dev.expect_backup = false;
        let cancel = AtomicBool::new(false);
        let mut pulse = TransferPulse::new(None, 1, 0);

        // 1. Copy-only archive keeps original on phone and preserves DCIM/Camera structure
        let first = archive_selection(
            &scan,
            &archive_dir.0,
            &["duplicate".into()],
            false,
            &dev,
            &cancel,
            &mut pulse,
        )
        .unwrap();
        assert_eq!(first.archived, 1);
        assert_eq!(first.reused, 0);
        assert_eq!(first.removed, 0);
        assert!(dev.removed.borrow().is_empty());
        let expected_file = archive_dir
            .0
            .join("DCIM")
            .join("Camera")
            .join("duplicate.png");
        assert_eq!(fs::read(&expected_file).unwrap(), PHOTO);

        // 2. Re-archiving identical file with remove_after=true reuses verified copy and removes phone duplicate
        let second = archive_selection(
            &scan,
            &archive_dir.0,
            &["duplicate".into()],
            true,
            &dev,
            &cancel,
            &mut pulse,
        )
        .unwrap();
        assert_eq!(second.archived, 1);
        assert_eq!(second.reused, 1);
        assert_eq!(second.removed, 1);
        assert_eq!(*dev.removed.borrow(), ["duplicate"]);

        // 3. Different existing content at destination gets collision-safe suffix instead of overwrite
        fs::write(&expected_file, b"different-bytes!").unwrap();
        let third = archive_selection(
            &scan,
            &archive_dir.0,
            &["duplicate".into()],
            false,
            &dev,
            &cancel,
            &mut pulse,
        )
        .unwrap();
        assert_eq!(third.archived, 1);
        assert_eq!(third.reused, 0);
        let suffixed = archive_dir
            .0
            .join("DCIM")
            .join("Camera")
            .join("duplicate (2).png");
        assert_eq!(fs::read(&suffixed).unwrap(), PHOTO);
        assert_eq!(fs::read(&expected_file).unwrap(), b"different-bytes!");
    }

    #[test]
    fn quality_issue_and_best_shot_scoring_work_as_expected() {
        let dark = media::ImageSignature {
            hash: 0,
            rgb: [5, 5, 5],
            ratio: 1.0,
            sharpness: 2.0,
            luma_mean: 10.0,
            luma_std: 4.0,
        };
        let over = media::ImageSignature {
            hash: 0,
            rgb: [250, 250, 250],
            ratio: 1.0,
            sharpness: 3.0,
            luma_mean: 248.0,
            luma_std: 3.0,
        };
        let blurry = media::ImageSignature {
            hash: 0,
            rgb: [120, 120, 120],
            ratio: 1.0,
            sharpness: 14.0,
            luma_mean: 120.0,
            luma_std: 30.0,
        };
        let sharp = media::ImageSignature {
            hash: 0,
            rgb: [120, 120, 120],
            ratio: 1.0,
            sharpness: 420.0,
            luma_mean: 120.0,
            luma_std: 50.0,
        };
        assert_eq!(classify_quality_issue(&dark, "balanced"), Some("dark"));
        assert_eq!(
            classify_quality_issue(&over, "balanced"),
            Some("overexposed")
        );
        assert_eq!(classify_quality_issue(&blurry, "balanced"), Some("blurry"));
        assert_eq!(classify_quality_issue(&sharp, "balanced"), None);

        let scan = fixture();
        assert!(best_shot_score(&scan.files[0], &sharp) > best_shot_score(&scan.files[1], &blurry));
    }

    #[test]
    fn prunes_scan_snapshot_and_duplicate_groups_after_removal() {
        let mut scan = fixture();
        let mut third = scan.files[1].clone();
        third.key = "third-copy".into();
        third.persistent = "third-copy".into();
        third.path = "Download/third.png".into();
        third.folder = "Download".into();
        scan.files.push(third.clone());
        scan.duplicates[0].files.push(third);
        scan.free = Some(1000);
        let old_id = scan.id.clone();

        // Removing 1 of 3 copies keeps a 2-copy duplicate group intact and updates stats.
        let after_one =
            prune_scan_after_removal(&scan, &["duplicate".into()], None, PHOTO.len() as u64);
        assert_ne!(after_one.id, old_id);
        assert_eq!(after_one.files.len(), 2);
        assert_eq!(after_one.duplicates.len(), 1);
        assert_eq!(after_one.duplicates[0].files.len(), 2);
        assert_eq!(after_one.free, Some(1000 + PHOTO.len() as u64));

        // Removing a second copy leaves 1 file -> duplicate group is dropped.
        let after_two = prune_scan_after_removal(
            &after_one,
            &["third-copy".into()],
            Some(2048),
            PHOTO.len() as u64,
        );
        assert_eq!(after_two.files.len(), 1);
        assert!(after_two.duplicates.is_empty());
        assert_eq!(after_two.free, Some(2048));
        assert!(!after_two.folders.contains_key("Download"));
    }

    #[test]
    fn cancel_flag_stops_cleanup_cleanly_without_error_or_deleting() {
        let scan = fixture();
        let root = TestDirectory::new();
        let phone = phone(&root);
        let cancel = AtomicBool::new(true);
        let mut pulse = TransferPulse::new(None, 1, PHOTO.len() as u64);
        let report = clean_selection_with_progress(
            &scan,
            &root.0,
            selection(&scan, &["duplicate".into()]).unwrap(),
            &phone,
            CleanupMode::Backup,
            &cancel,
            &mut pulse,
        )
        .unwrap();
        assert!(report.cancelled);
        assert!(report.stopped.is_none());
        assert_eq!(report.removed, 0);
        assert!(phone.removed.borrow().is_empty());
        assert!(root.backups().is_empty());
    }
}
