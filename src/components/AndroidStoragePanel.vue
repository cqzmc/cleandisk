<script setup lang="ts">
import { computed, nextTick, onActivated, onDeactivated, onMounted, onUnmounted, ref, watch, type ObjectDirective } from "vue";
import { Channel, invoke } from "@tauri-apps/api/core";
import { aiAndroidStorageState, androidLocateHandler, toMiB, toSignedMiB, type AiContextItem, type AiLocalItemMeta } from "../aiContext";
import { formatBytes, formatSignedBytes } from "../format";
import { pushToast, requestConfirm, revealInExplorer } from "../uiFeedback";
import type { VolumeInfo } from "../types";
import Icon from "./Icon.vue";
import DatePicker from "./DatePicker.vue";
import FolderTreePicker from "./FolderTreePicker.vue";
import RightDrawer from "./RightDrawer.vue";
import ScanPulseCard from "./ScanPulseCard.vue";
import AndroidCompareModal, { type CompareFile } from "./AndroidCompareModal.vue";

interface Phone { id: string; name: string; model: string; manufacturer: string; capacity: number | null; free: number | null }
interface AndroidDiscovery { devices: Phone[]; detected: boolean }
type Kind = "image" | "video" | "audio" | "document" | "archive" | "disk_image" | "installer" | "other";
interface FolderUsage { files: number; bytes: number }
interface FileEntry { key: string; path: string; bytes: number; kind: Kind; deletable: boolean; folder?: string; time: string | null }
interface DuplicateGroup { hash: string; files: FileEntry[] }
interface SmartBucket { id: string; files: number; bytes: number; deletable_files: number; deletable_bytes: number }
interface SocialSourceStat { id: string; files: number; bytes: number }
interface AndroidFolderDelta { folder: string; previous_bytes: number; current_bytes: number; delta_bytes: number }
interface AndroidHistoryDiff {
  previous_at: string;
  used_delta_bytes: number | null;
  scanned_delta_bytes: number;
  files_delta: number;
  top_growers: AndroidFolderDelta[];
  top_shrinkers: AndroidFolderDelta[];
}
interface PhoneScan {
  id: string;
  capacity: number | null;
  free: number | null;
  folders: Record<string, FolderUsage>;
  categories: Record<string, FolderUsage>;
  largest: FileEntry[];
  duplicates: DuplicateGroup[];
  duplicate_scan: boolean;
  duplicate_scope: string;
  duplicate_min_bytes: number;
  duplicate_candidates: number;
  duplicate_candidates_100k: number;
  duplicate_candidates_1m: number;
  duplicate_candidates_10m: number;
  deletable_bytes: number;
  deletable_files: number;
  screenshots_bytes: number;
  screenshots_files: number;
  old_files_bytes: number;
  old_files_count: number;
  buckets: SmartBucket[];
  social_sources: SocialSourceStat[];
  history_diff: AndroidHistoryDiff | null;
  compared: number;
  unreadable: number;
  months: string[];
  skipped: number;
}
interface FilePage { rows: FileEntry[]; total: number }
interface SimilarGroup { files: FileEntry[]; recommended_key: string; sharpness: Record<string, number> }
interface SimilarReport { groups: SimilarGroup[]; examined: number; cached_hits: number; unreadable: number; limited: boolean; scope?: string }
interface QualityIssue { file: FileEntry; reason: "dark" | "overexposed" | "blurry"; sharpness: number; luma_mean: number; luma_std: number }
interface QualityReport { items: QualityIssue[]; examined: number; cached_hits: number; unreadable: number; limited: boolean; scope?: string; sensitivity: string }
interface AndroidProgress {
  stage: "opening" | "inventory" | "sampling" | "verifying" | "similar" | "quality";
  path: string; elapsed_ms: number; files: number; directories: number; bytes: number;
  completed: number; total: number | null; folders: Record<string, FolderUsage>; rows: FileEntry[];
  inventory?: PhoneScan;
}
interface TransferProgress {
  stage: "preparing" | "copying" | "verifying" | "deleting";
  path: string;
  completed: number;
  total: number;
  bytes_done: number;
  bytes_total: number;
  speed_bps: number;
  elapsed_ms: number;
}
interface CleanupResult { removed: number; freed: number; stopped: string | null; removed_keys?: string[]; updated_scan?: PhoneScan | null }
interface ArchiveResult { archived: number; reused: number; removed: number; bytes_archived: number; freed: number; target_dir: string; stopped: string | null; removed_keys?: string[]; updated_scan?: PhoneScan | null }
type CleanupMode = "backup" | "direct";
interface PreviewState {
  file: FileEntry;
  src: string;
  loading: boolean;
  upgrading: boolean;
  failed: boolean;
  zoomed: boolean;
}
interface CompareState {
  title: string;
  files: FileEntry[];
  recommendedKey?: string;
  sharpness?: Record<string, number>;
}

const props = withDefaults(defineProps<{
  locale: "zh" | "en";
  volumes?: VolumeInfo[];
}>(), {
  volumes: () => [],
});

const t = (zh: string, en: string) => props.locale === "zh" ? zh : en;
const kindLabels: Record<Kind, [string, string]> = {
  image: ["图片", "Images"], video: ["视频", "Videos"], audio: ["音频", "Audio"],
  document: ["文档", "Documents"], archive: ["压缩包", "Archives"], disk_image: ["镜像", "Disk images"],
  installer: ["安装包", "Installers"], other: ["其他", "Other"],
};
const kindLabel = (kind: Kind) => t(...kindLabels[kind]);

const bucketMeta: Record<string, { zh: string; en: string; tipZh: string; tipEn: string }> = {
  large_video: { zh: "大视频", en: "Large videos", tipZh: "≥ 50 MB 视频", tipEn: "Videos ≥ 50 MB" },
  social_media: { zh: "应用媒体", en: "App media", tipZh: "应用导出媒体", tipEn: "App-exported media" },
  screenshots: { zh: "截屏", en: "Screenshots", tipZh: "屏幕截图", tipEn: "Screenshots" },
  screen_recordings: { zh: "录屏", en: "Recordings", tipZh: "屏幕录制", tipEn: "Screen recordings" },
  recordings: { zh: "音频", en: "Audio", tipZh: "音频与录音", tipEn: "Audio & recordings" },
  installers: { zh: "安装包", en: "Installers", tipZh: "应用安装包", tipEn: "App installer packages" },
  old_large: { zh: "陈旧大文件", en: "Aged files", tipZh: "> 180 天且 ≥ 5 MB", tipEn: "> 180d & ≥ 5 MB" },
};
const socialSourceLabels: Record<string, [string, string]> = {
  douyin: ["抖音", "Douyin"],
  wechat_export: ["微信导出", "WeChat"],
  qq: ["QQ", "QQ"],
  xiaohongshu: ["小红书", "Xiaohongshu"],
  weibo: ["微博", "Weibo"],
  taobao: ["淘宝", "Taobao"],
  bilibili: ["B站", "Bilibili"],
  kuaishou: ["快手", "Kuaishou"],
  zhihu: ["知乎", "Zhihu"],
  toutiao: ["资讯", "News"],
};
const knownFormats = new Set(["iso", "zip", "7z", "rar", "apk", "apks", "xapk", "mp4", "mov", "webm", "mkv", "jpg", "jpeg", "png", "webp", "heic", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "mp3", "m4a", "wav", "flac"]);
const standardRootRoles: Record<string, [string, string]> = {
  dcim: ["DCIM（相机与相册）", "DCIM (Camera & gallery)"],
  pictures: ["Pictures（图片与截屏）", "Pictures & screenshots"],
  movies: ["Movies（视频）", "Movies"],
  download: ["Download（下载）", "Download"],
  downloads: ["Downloads（下载）", "Downloads"],
  documents: ["Documents（文档）", "Documents"],
  sounds: ["Sounds（录音与音频）", "Sounds"],
  recordings: ["Recordings（录音）", "Recordings"],
  music: ["Music（音乐）", "Music"],
  bluetooth: ["Bluetooth（蓝牙接收）", "Bluetooth"],
  screenshots: ["Screenshots（截屏）", "Screenshots"],
  screenrecordings: ["ScreenRecordings（录屏）", "ScreenRecordings"],
  podcasts: ["Podcasts（播客）", "Podcasts"],
  audiobooks: ["Audiobooks（有声书）", "Audiobooks"],
  ringtones: ["Ringtones（铃声）", "Ringtones"],
  alarms: ["Alarms（闹钟）", "Alarms"],
  notifications: ["Notifications（通知音）", "Notifications"],
  ".": ["存储根目录（只读）", "Storage root (read-only)"],
};
const LIST_BATCH = 20;
const VIDEO_BG_THUMB_LIMIT = 512 * 1024 * 1024;
const HIGH_RES_VIDEO_RECHECK_LIMIT = 64 * 1024 * 1024;

function formatHint(file: FileEntry) {
  const ext = file.path.split("/").at(-1)?.split(".").at(-1)?.toLowerCase() ?? "";
  return knownFormats.has(ext) ? `format=.${ext}` : undefined;
}

function anonymizedFolderRole(file: FileEntry): string {
  const root = file.path.includes("/") ? file.path.split("/")[0].toLowerCase() : ".";
  const lower = file.path.toLowerCase();
  if (root === "pictures" && (lower.includes("screenshots/") || lower.includes("/screenshot"))) {
    return "role=Pictures/Screenshots";
  }
  if (root === "dcim" && lower.includes("camera/")) return "role=DCIM/Camera";
  if (root === "sounds" && lower.includes("callrecord/")) return "role=Sounds/CallRecord";
  if (root in standardRootRoles) return `role=${root === "." ? "storage_root_readonly" : root}`;
  return "role=custom_folder_readonly";
}

function ageDaysFor(time: string | null): number | undefined {
  if (!time) return undefined;
  const parsed = Date.parse(time);
  if (!Number.isFinite(parsed)) return undefined;
  return Math.max(0, Math.floor((Date.now() - parsed) / 86_400_000));
}

function formatRelativeAgo(iso: string): string {
  const ms = Date.now() - Date.parse(iso);
  if (!Number.isFinite(ms) || ms < 0) return t("刚才", "just now");
  const mins = Math.floor(ms / 60_000);
  if (mins < 60) return t(`${Math.max(1, mins)} 分钟前`, `${Math.max(1, mins)}m ago`);
  const hours = Math.floor(mins / 60);
  if (hours < 48) return t(`${hours} 小时前`, `${hours}h ago`);
  return t(`${Math.floor(hours / 24)} 天前`, `${Math.floor(hours / 24)}d ago`);
}

function detectImageMime(bytes: ArrayBuffer, path: string): string {
  const view = new Uint8Array(bytes, 0, Math.min(12, bytes.byteLength));
  if (view.length >= 4 && view[0] === 0x89 && view[1] === 0x50 && view[2] === 0x4e && view[3] === 0x47) return "image/png";
  if (view.length >= 2 && view[0] === 0xff && view[1] === 0xd8) return "image/jpeg";
  if (view.length >= 12 && view[0] === 0x52 && view[1] === 0x49 && view[2] === 0x46 && view[3] === 0x46 && view[8] === 0x57 && view[9] === 0x45 && view[10] === 0x42 && view[11] === 0x50) return "image/webp";
  if (view.length >= 4 && view[0] === 0x47 && view[1] === 0x49 && view[2] === 0x46 && view[3] === 0x38) return "image/gif";
  if (view.length >= 2 && view[0] === 0x42 && view[1] === 0x4d) return "image/bmp";
  const ext = path.split(".").at(-1)?.toLowerCase() ?? "";
  if (ext === "avif") return "image/avif";
  if (ext === "jpg" || ext === "jpeg") return "image/jpeg";
  if (ext === "webp") return "image/webp";
  return "image/png";
}

const phones = ref<Phone[]>([]);
const deviceId = ref("");
const isSelectedPhone = (item: Phone) => item.id.toLowerCase() === deviceId.value.toLowerCase();
const phone = computed(() => phones.value.find(isSelectedPhone));
const detecting = ref(false);
const detected = ref(false);
const checkedPresence = ref(false);
const detectionError = ref("");
const report = ref<PhoneScan | null>(null);
const progress = ref<AndroidProgress | null>(null);
const transferProgress = ref<TransferProgress | null>(null);
const similar = ref<SimilarReport | null>(null);
const quality = ref<QualityReport | null>(null);
const busy = ref<"scan" | "duplicates" | "similar" | "quality" | "confirm" | "clean" | "archive" | "">("");
const openingMedia = ref(false);
const openingLocation = ref(false);
const mediaAvailable = computed(() => !!report.value && !busy.value);
const cancelling = ref(false);
const selected = ref(new Map<string, FileEntry>());
const tab = ref<"files" | "duplicates" | "photos">("files");
const photoMode = ref<"similar" | "quality">("similar");
const dupSelectMenuOpen = ref(false);
const dupSelectMenuRef = ref<HTMLElement | null>(null);

const folder = ref("");
const parent = ref<string | null>(null);
const bucket = ref("");
const socialSource = ref("");
const filePanel = ref<HTMLElement | null>(null);
const kind = ref("");
const queryInput = ref("");
const query = ref("");
const order = ref("newest");
const month = ref("");
const lastAnchorKey = ref<string | null>(null);
let queryDebounceTimer: number | undefined;
const dupFolder = ref("");
const dupMinBytes = ref(0);
const photoFolder = ref("");
const qualitySensitivity = ref<"strict" | "balanced" | "loose">("balanced");
const qualityReasonFilter = ref<"" | "dark" | "overexposed" | "blurry">("");

const files = ref<FilePage>({ rows: [], total: 0 });
const fileLoading = ref(false);
const loadingMore = ref(false);
const fileError = ref("");
const selectingFiltered = ref(false);
const groupLimit = ref(20);
const qualityLimit = ref(20);
const lastArchiveDir = ref("");
const error = ref("");
const preview = ref<PreviewState | null>(null);
const compareModal = ref<CompareState | null>(null);
const archiveDrawerOpen = ref(false);
const archiveTargetDir = ref("");
const archiveRemoveAfter = ref(false);

const thumbnails = ref(new Map<string, string | null>());
const highResPreviews = new Map<string, string>();
const knownFiles = new Map<string, FileEntry>();
const visibleThumbs = new Set<string>();
const pendingVideoThumbs = new Set<string>();
const loadingVideoThumbKey = ref("");
let loadingThumbs = false;
let loadingVideoThumb = false;
let previewRequest = 0;

const isActiveOperation = computed(() =>
  busy.value === "scan" || busy.value === "duplicates" || busy.value === "similar" || busy.value === "quality"
);
const isTransferring = computed(() => busy.value === "clean" || busy.value === "archive");

const progressPercent = computed(() => {
  if (isTransferring.value && transferProgress.value) {
    const tp = transferProgress.value;
    if (tp.bytes_total > 0) return Math.min(100, Math.round((tp.bytes_done * 100) / tp.bytes_total));
    if (tp.total > 0) return Math.min(100, Math.round((tp.completed * 100) / tp.total));
    return null;
  }
  const value = progress.value;
  return value?.total ? Math.min(100, Math.round(value.completed * 100 / value.total)) : null;
});
const progressTitle = computed(() => {
  if (cancelling.value) return t("正在取消…", "Cancelling…");
  if (isTransferring.value) {
    const stage = transferProgress.value?.stage;
    if (busy.value === "archive") {
      if (stage === "verifying") return t("校验导出副本", "Verifying exported copy");
      if (stage === "deleting") return t("移除设备原件", "Removing device originals");
      return t("导出文件至本地", "Exporting to PC");
    }
    if (stage === "copying") return t("备份至本地", "Backing up to PC");
    if (stage === "verifying") return t("校验完整性", "Verifying checksums");
    return t("清理设备文件", "Cleaning device files");
  }
  switch (progress.value?.stage) {
    case "inventory": return t("扫描存储索引", "Indexing storage");
    case "sampling": return t("抽样比对重复项", "Sampling duplicate candidates");
    case "verifying": return t("校验重复副本", "Verifying duplicate hashes");
    case "similar": return t("分析相似照片", "Analyzing similar photos");
    case "quality": return t("检测低质照片", "Screening photo quality");
    default: return t("连接设备", "Connecting device");
  }
});

const liveFolders = computed(() => Object.entries(progress.value?.folders ?? {}).sort((a, b) => b[1].bytes - a[1].bytes).slice(0, 8));
let filesRequest = 0;
let detectionTimer: number | undefined;
let active = false;
let missed = 0;

const folderRows = computed(() => Object.entries(report.value?.folders ?? {}).sort((a, b) => b[1].bytes - a[1].bytes));
const scannedBytes = computed(() => folderRows.value.reduce((total, [, value]) => total + value.bytes, 0));
const usedStoragePercent = computed(() => {
  const cap = phone.value?.capacity;
  const free = phone.value?.free;
  if (!cap || free == null || cap <= 0) return null;
  return Math.max(0, Math.min(100, Math.round(((cap - free) / cap) * 100)));
});
const selectedBytes = computed(() => [...selected.value.values()].reduce((total, file) => total + file.bytes, 0));
const selectedKeySet = computed(() => new Set(selected.value.keys()));
const hasActiveFileFilter = computed(() =>
  !!(folder.value || parent.value !== null || bucket.value || socialSource.value || kind.value || queryInput.value.trim() || query.value.trim() || month.value)
);
const activeSelectableList = computed<FileEntry[]>(() => {
  if (tab.value === "files") return files.value.rows;
  if (tab.value === "duplicates") {
    return (report.value?.duplicates ?? []).slice(0, groupLimit.value).flatMap((g) => g.files);
  }
  if (photoMode.value === "similar") {
    return (similar.value?.groups ?? []).slice(0, groupLimit.value).flatMap((g) => g.files);
  }
  return filteredQualityItems.value.slice(0, qualityLimit.value).map((item) => item.file);
});
const previewList = computed<FileEntry[]>(() =>
  activeSelectableList.value.filter((f) => canPreview(f) || f.kind === "audio")
);
const previewIndex = computed(() =>
  preview.value ? previewList.value.findIndex((f) => f.key === preview.value?.file.key) : -1
);
const folderShare = (bytes: number) => {
  const total = scannedBytes.value;
  if (total <= 0 || bytes <= 0) return 0;
  return Math.max(2, Math.min(100, Math.round((bytes / total) * 100)));
};
const remainingFilesCount = computed(() => Math.max(0, files.value.total - files.value.rows.length));
const photoBadgeCount = computed(() => {
  const sim = similar.value?.groups.length ?? 0;
  const qual = quality.value?.items.length ?? 0;
  return sim + qual;
});
const duplicateReclaimableBytes = computed(() =>
  (report.value?.duplicates ?? []).reduce((total, group) => total + Math.max(0, group.files.length - 1) * (group.files[0]?.bytes ?? 0), 0)
);
const groupByKey = computed(() => {
  const groups = new Map<string, DuplicateGroup>();
  for (const group of report.value?.duplicates ?? []) {
    for (const file of group.files) groups.set(file.key, group);
  }
  return groups;
});
const filteredQualityItems = computed(() => {
  const items = quality.value?.items ?? [];
  if (!qualityReasonFilter.value) return items;
  return items.filter((item) => item.reason === qualityReasonFilter.value);
});
const qualityReasonCounts = computed(() => {
  const counts = { dark: 0, overexposed: 0, blurry: 0 };
  for (const item of quality.value?.items ?? []) {
    counts[item.reason] += 1;
  }
  return counts;
});
const historyDiffTooltip = computed(() => {
  const diff = report.value?.history_diff;
  if (!diff) return "";
  const parts: string[] = [
    t(`较上次（${formatRelativeAgo(diff.previous_at)}）`, `Since last (${formatRelativeAgo(diff.previous_at)})`),
  ];
  if (diff.used_delta_bytes != null) {
    parts.push(t(`已用 ${formatSignedBytes(diff.used_delta_bytes)}`, `Used ${formatSignedBytes(diff.used_delta_bytes)}`));
  }
  parts.push(t(`共享 ${formatSignedBytes(diff.scanned_delta_bytes)}`, `Shared ${formatSignedBytes(diff.scanned_delta_bytes)}`));
  if (diff.top_growers.length) {
    const growers = diff.top_growers
      .slice(0, 2)
      .map((g) => `${g.folder === "__custom__" ? t("自定义", "Custom") : g.folder} ${formatSignedBytes(g.delta_bytes)}`)
      .join(" / ");
    parts.push(t(`增长：${growers}`, `Growth: ${growers}`));
  }
  return parts.join("｜");
});

const defaultArchiveDrive = computed(() => {
  const nonSys = props.volumes.find((v) => !v.is_system_drive && v.drive_type === "Fixed");
  return nonSys?.root ?? props.volumes[0]?.root ?? "D:\\";
});

const showMonth = (file: FileEntry) => file.time?.slice(0, 7) || t("未知", "Unknown");
const showTime = (file: FileEntry) => file.time?.replace("T", " ").slice(0, 16) || t("未知", "Unknown");
const bucketLabel = (id: string) => (bucketMeta[id] ? t(bucketMeta[id].zh, bucketMeta[id].en) : id);
const bucketTooltip = (sb: SmartBucket) => {
  const meta = bucketMeta[sb.id];
  const desc = meta ? t(meta.tipZh, meta.tipEn) : sb.id;
  return t(`${desc} · ${sb.files} 项（可清理 ${sb.deletable_files}）`, `${desc} · ${sb.files} items (${sb.deletable_files} eligible)`);
};
const fileExtBadge = (file: FileEntry) => {
  const name = fileName(file);
  const dot = name.lastIndexOf(".");
  if (dot > 0 && dot < name.length - 1) {
    const ext = name.slice(dot + 1).toUpperCase();
    if (ext.length <= 4) return ext;
  }
  switch (file.kind) {
    case "document": return "DOC";
    case "archive": return "ZIP";
    case "disk_image": return "ISO";
    case "installer": return "PKG";
    default: return "FILE";
  }
};
const socialLabel = (id: string) => (socialSourceLabels[id] ? t(...socialSourceLabels[id]) : id);
const qualityReasonLabel = (reason: QualityIssue["reason"]) => {
  if (reason === "dark") return t("曝光不足", "Underexposed");
  if (reason === "overexposed") return t("曝光过度", "Overexposed");
  return t("画面模糊", "Blurry");
};

function registerKnownFiles(entries: FileEntry[]) {
  for (const entry of entries) {
    knownFiles.set(entry.key, entry);
  }
}

watch([report, similar, quality, () => props.locale], () => {
  const scan = report.value;
  if (!scan) { aiAndroidStorageState.value = null; return; }
  const items: AiContextItem[] = [];
  const localMeta: Record<number, AiLocalItemMeta> = {};

  const customAgg = { files: 0, bytes: 0, folders: 0 };
  const standardBuckets: Array<{ key: string; label: string; files: number; bytes: number }> = [];
  for (const [name, usage] of folderRows.value) {
    const low = name.toLowerCase();
    if (low in standardRootRoles) {
      standardBuckets.push({ key: name, label: t(...standardRootRoles[low]), files: usage.files, bytes: usage.bytes });
    } else {
      customAgg.files += usage.files;
      customAgg.bytes += usage.bytes;
      customAgg.folders += 1;
    }
  }
  if (customAgg.bytes > 0) {
    standardBuckets.push({
      key: "__custom__",
      label: t(`自定义目录（只读，${customAgg.folders} 个）`, `Custom folders (read-only, ${customAgg.folders})`),
      files: customAgg.files,
      bytes: customAgg.bytes,
    });
  }
  standardBuckets.sort((a, b) => b.bytes - a.bytes);
  const scannedTotal = Math.max(1, scannedBytes.value);
  for (const b of standardBuckets.slice(0, 4)) {
    const id = items.length + 1;
    const pct = ((b.bytes / scannedTotal) * 100).toFixed(1);
    const isReadOnly = b.key === "__custom__" || b.key === ".";
    const growth = scan.history_diff?.top_growers.find((g) => g.folder.toLowerCase() === b.key.toLowerCase());
    items.push({
      id,
      label: b.label,
      category: "folder_usage",
      size_mib: toMiB(b.bytes),
      delta_mib: growth ? toSignedMiB(growth.delta_bytes) : undefined,
      count: b.files,
      risk_tag: isReadOnly ? "read_only" : "info",
      detail: `${pct}% of scanned`,
    });
    localMeta[id] = {
      title: b.label,
      subtitle: t(`${b.files.toLocaleString()} 项 · 占已扫描 ${pct}%`, `${b.files.toLocaleString()} items · ${pct}% of scanned`),
      metricText: formatBytes(b.bytes),
    };
  }

  for (const sb of (scan.buckets ?? []).slice().sort((a, b) => b.bytes - a.bytes).slice(0, 3)) {
    const id = items.length + 1;
    items.push({
      id,
      label: bucketLabel(sb.id),
      category: `bucket_${sb.id}`,
      size_mib: toMiB(sb.bytes),
      count: sb.files,
      risk_tag: sb.id === "installers" ? "low" : "review",
      detail: `deletable=${toMiB(sb.deletable_bytes)}MiB (${sb.deletable_files}/${sb.files})`,
    });
    localMeta[id] = {
      title: bucketLabel(sb.id),
      subtitle: t(`${sb.files} 项`, `${sb.files} items`),
      metricText: formatBytes(sb.bytes),
    };
  }

  const sortedDuplicates = [...scan.duplicates]
    .sort((a, b) => (b.files.length - 1) * (b.files[0]?.bytes ?? 0) - (a.files.length - 1) * (a.files[0]?.bytes ?? 0))
    .slice(0, 4);
  for (const group of sortedDuplicates) {
    const first = group.files[0];
    if (!first) continue;
    const id = items.length + 1;
    const removable = group.files.filter((file) => file.deletable).length;
    const reclaimable = (group.files.length - 1) * first.bytes;
    items.push({
      id,
      label: t(`重复${kindLabel(first.kind)}`, `Duplicate ${kindLabel(first.kind)}`),
      category: "exact_duplicate",
      size_mib: toMiB(first.bytes),
      count: group.files.length,
      age_days: ageDaysFor(first.time),
      risk_tag: removable > 0 ? "low" : "read_only",
      detail: [`reclaimable=${toMiB(reclaimable)}MiB`, `removable=${removable}/${group.files.length}`, formatHint(first), anonymizedFolderRole(first)].filter(Boolean).join(" · "),
    });
    localMeta[id] = {
      title: fileName(first),
      subtitle: t(`${group.files.length} 份相同 · 可释放 ${formatBytes(reclaimable)}`, `${group.files.length} copies · saves ${formatBytes(reclaimable)}`),
      localPath: `android:${first.key}`,
      metricText: formatBytes(reclaimable),
    };
  }

  const sortedSimilar = [...(similar.value?.groups ?? [])]
    .sort((a, b) => b.files.reduce((s, f) => s + f.bytes, 0) - a.files.reduce((s, f) => s + f.bytes, 0))
    .slice(0, 2);
  for (const group of sortedSimilar) {
    const first = group.files[0];
    if (!first) continue;
    const totalGroupBytes = group.files.reduce((s, f) => s + f.bytes, 0);
    const id = items.length + 1;
    items.push({
      id,
      label: t("相似照片组", "Similar photo group"),
      category: "similar_photos",
      size_mib: toMiB(totalGroupBytes),
      count: group.files.length,
      age_days: ageDaysFor(first.time),
      risk_tag: "review",
      detail: `${anonymizedFolderRole(first)} · best_shot_scored`,
    });
    localMeta[id] = {
      title: t(`相似照片 · ${fileName(first)}`, `Similar · ${fileName(first)}`),
      subtitle: t(`共 ${group.files.length} 张`, `${group.files.length} photos`),
      localPath: `android:${first.key}`,
      metricText: formatBytes(totalGroupBytes),
    };
  }

  const remainingSlots = Math.max(0, 20 - items.length);
  for (const file of scan.largest.slice(0, remainingSlots)) {
    const id = items.length + 1;
    const detail = [formatHint(file), anonymizedFolderRole(file)].filter(Boolean).join(" · ");
    items.push({
      id,
      label: kindLabel(file.kind),
      category: "large_file",
      size_mib: toMiB(file.bytes),
      age_days: ageDaysFor(file.time),
      risk_tag: file.deletable ? "review" : "read_only",
      detail: detail || undefined,
    });
    localMeta[id] = {
      title: fileName(file),
      subtitle: `${parentPath(file)} · ${showTime(file)}`,
      localPath: `android:${file.key}`,
      metricText: formatBytes(file.bytes),
    };
  }

  const totalFiles = folderRows.value.reduce((total, [, data]) => total + data.files, 0);
  const usedBytes = scan.capacity != null && scan.free != null ? Math.max(0, scan.capacity - scan.free) : null;
  const unscannedGapBytes = usedBytes != null ? Math.max(0, usedBytes - scannedBytes.value) : null;
  const freePct = scan.capacity && scan.free != null ? Math.round((scan.free / scan.capacity) * 100) : null;
  const readOnlyBytes = Math.max(0, scannedBytes.value - (scan.deletable_bytes ?? 0));
  const summaryMetrics = [
    ...(scan.capacity == null ? [] : [{ key: "device_capacity_mib", value: String(toMiB(scan.capacity)) }]),
    ...(usedBytes == null ? [] : [{ key: "device_used_mib", value: String(toMiB(usedBytes)) }]),
    ...(scan.free == null ? [] : [{ key: "device_free_mib", value: `${toMiB(scan.free)}${freePct == null ? "" : ` (${freePct}%)`}` }]),
    { key: "scanned_mib", value: String(toMiB(scannedBytes.value)) },
    { key: "scanned_files", value: String(totalFiles) },
    ...(unscannedGapBytes == null ? [] : [{ key: "unscanned_system_apps_mib", value: String(toMiB(unscannedGapBytes)) }]),
    { key: "deletable_mib", value: `${toMiB(scan.deletable_bytes ?? 0)} (${scan.deletable_files ?? 0} files)` },
    { key: "read_only_mib", value: String(toMiB(readOnlyBytes)) },
    ...(scan.history_diff
      ? [{
          key: "since_last_scan_delta_mib",
          value: `scanned=${toSignedMiB(scan.history_diff.scanned_delta_bytes)}${scan.history_diff.used_delta_bytes != null ? `, used=${toSignedMiB(scan.history_diff.used_delta_bytes)}` : ""}`,
        }]
      : []),
    { key: "duplicate_scan", value: scan.duplicate_scan ? `enabled (${scan.duplicates.length} groups, ${toMiB(duplicateReclaimableBytes.value)} MiB)` : `disabled (${scan.duplicate_candidates} cand, ${scan.duplicate_candidates_1m} >=1MB)` },
    { key: "similar_scan", value: similar.value ? `enabled (${similar.value.groups.length} groups)` : "disabled" },
    ...(quality.value ? [{ key: "quality_issues", value: `${quality.value.items.length} low-quality photos` }] : []),
    ...(scan.screenshots_files > 0 ? [{ key: "screenshots_mib", value: `${toMiB(scan.screenshots_bytes)} (${scan.screenshots_files} files)` }] : []),
    ...(scan.old_files_count > 0 ? [{ key: "old_files_over_180d_mib", value: `${toMiB(scan.old_files_bytes)} (${scan.old_files_count} files)` }] : []),
  ];

  aiAndroidStorageState.value = {
    fingerprint: `${scan.id}:${scan.duplicate_scan}:${scan.duplicates.length}:${similar.value?.groups.length ?? -1}:${quality.value?.items.length ?? -1}:${props.locale}`,
    summaryMetrics,
    items,
    localMeta,
  };
}, { flush: "sync" });

function currentFilter(offsetValue = 0, limitValue = LIST_BATCH) {
  return {
    folder: folder.value,
    parent: parent.value,
    kind: kind.value,
    query: query.value,
    month: month.value,
    bucket: bucket.value,
    social_source: socialSource.value,
    order: order.value,
    offset: offsetValue,
    limit: limitValue,
  };
}

watch([report, folder, parent, bucket, socialSource, kind, query, order, month], async (_, __, onCleanup) => {
  const scan = report.value;
  const request = ++filesRequest;
  let stillActive = true;
  onCleanup(() => { stillActive = false; });
  if (!scan) {
    files.value = { rows: [], total: 0 };
    fileLoading.value = false;
    loadingMore.value = false;
    return;
  }
  fileLoading.value = true;
  loadingMore.value = false;
  fileError.value = "";
  try {
    const page = await invoke<FilePage>("android_files", { scanId: scan.id, filter: currentFilter(0, LIST_BATCH) });
    if (request === filesRequest && stillActive) {
      files.value = page;
      registerKnownFiles(page.rows);
    }
  } catch (cause) {
    if (request === filesRequest && stillActive) fileError.value = String(cause);
  } finally {
    if (request === filesRequest && stillActive) fileLoading.value = false;
  }
});

async function loadMoreFiles() {
  const scan = report.value;
  if (!scan || fileLoading.value || loadingMore.value || files.value.rows.length >= files.value.total) return;
  const request = filesRequest;
  loadingMore.value = true;
  fileError.value = "";
  try {
    const nextOffset = files.value.rows.length;
    const page = await invoke<FilePage>("android_files", { scanId: scan.id, filter: currentFilter(nextOffset, LIST_BATCH) });
    if (request === filesRequest && report.value?.id === scan.id) {
      const seen = new Set(files.value.rows.map((r) => r.key));
      const appended = page.rows.filter((r) => !seen.has(r.key));
      files.value = {
        rows: [...files.value.rows, ...appended],
        total: page.total,
      };
      registerKnownFiles(appended);
    }
  } catch (cause) {
    if (request === filesRequest) fileError.value = String(cause);
  } finally {
    loadingMore.value = false;
  }
}

function rememberHighResPreview(key: string, url: string) {
  const existing = highResPreviews.get(key);
  if (existing && existing !== url) URL.revokeObjectURL(existing);
  highResPreviews.delete(key);
  highResPreviews.set(key, url);
  while (highResPreviews.size > 8) {
    const oldestKey = highResPreviews.keys().next().value;
    if (!oldestKey) break;
    const oldestUrl = highResPreviews.get(oldestKey);
    if (oldestUrl && preview.value?.src !== oldestUrl) {
      URL.revokeObjectURL(oldestUrl);
    }
    highResPreviews.delete(oldestKey);
  }
}

function clearHighResPreviews() {
  for (const url of highResPreviews.values()) {
    URL.revokeObjectURL(url);
  }
  highResPreviews.clear();
}

function closePreview() {
  ++previewRequest;
  if (preview.value?.src.startsWith("blob:") && ![...highResPreviews.values()].includes(preview.value.src)) {
    URL.revokeObjectURL(preview.value.src);
  }
  preview.value = null;
  void loadVideoThumbnails();
}

watch(queryInput, (val) => {
  window.clearTimeout(queryDebounceTimer);
  const trimmed = val.trim();
  if (!trimmed) {
    query.value = "";
    return;
  }
  queryDebounceTimer = window.setTimeout(() => {
    query.value = val;
  }, 150);
});

watch([tab, photoMode, folder, parent, bucket, socialSource, kind, query, order, month], () => {
  lastAnchorKey.value = null;
});

function clearSelection() {
  selected.value = new Map();
  lastAnchorKey.value = null;
}

function resetFileFilters() {
  window.clearTimeout(queryDebounceTimer);
  folder.value = "";
  parent.value = null;
  bucket.value = "";
  socialSource.value = "";
  kind.value = "";
  queryInput.value = "";
  query.value = "";
  month.value = "";
}

function resetReport() {
  report.value = null;
  similar.value = null;
  quality.value = null;
  compareModal.value = null;
  archiveDrawerOpen.value = false;
  dupSelectMenuOpen.value = false;
  thumbnails.value = new Map();
  knownFiles.clear();
  pendingVideoThumbs.clear();
  loadingVideoThumbKey.value = "";
  clearHighResPreviews();
  selected.value = new Map();
  closePreview();
  tab.value = "files";
  photoMode.value = "similar";
  resetFileFilters();
  dupFolder.value = "";
  dupMinBytes.value = 0;
  photoFolder.value = "";
  qualityReasonFilter.value = "";
  groupLimit.value = 20;
  qualityLimit.value = 20;
}

async function detect() {
  if (busy.value || detecting.value || !active) return;
  detecting.value = true;
  try {
    const discovery = await invoke<AndroidDiscovery>("android_list_phones");
    if (!active || busy.value) return;
    const next = discovery.devices;
    detected.value = discovery.detected;
    detectionError.value = "";
    if (deviceId.value && !next.some(isSelectedPhone)) {
      if (++missed < 2) return;
    } else { missed = 0; }
    phones.value = next;
    if (next.some(isSelectedPhone)) return;
    changePhone(next.length === 1 ? next[0].id : "");
  } catch (cause) {
    detectionError.value = String(cause);
  } finally { detecting.value = false; checkedPresence.value = true; }
}

function changePhone(id: string) {
  if (id === deviceId.value) return;
  deviceId.value = id;
  missed = 0;
  error.value = "";
  lastArchiveDir.value = "";
  resetReport();
}

function startDetection() {
  if (active) return;
  active = true;
  androidLocateHandler.value = (fileKey: string) => { void openPhoneLocationByKey(fileKey); };
  void detect();
  detectionTimer = window.setInterval(() => { if (!document.hidden) void detect(); }, 2000);
  window.addEventListener("focus", detect);
}

function stopDetection() {
  active = false;
  window.clearInterval(detectionTimer);
  window.removeEventListener("focus", detect);
  closePreview();
  compareModal.value = null;
  dupSelectMenuOpen.value = false;
}

async function scan() {
  if (busy.value || !deviceId.value) return;
  busy.value = "scan";
  cancelling.value = false;
  lastArchiveDir.value = "";
  error.value = "";
  resetReport();
  progress.value = null;
  const onProgress = new Channel<AndroidProgress>((value) => {
    if (busy.value !== "scan") return;
    progress.value = value;
    if (value.inventory) report.value = value.inventory;
  });
  try {
    const next = await invoke<PhoneScan>("android_scan", { deviceId: deviceId.value, onProgress });
    report.value = next;
    if (next.duplicate_candidates > 300 && next.duplicate_candidates_1m > 0) {
      dupMinBytes.value = 1048576;
    } else if (next.duplicate_candidates > 300 && next.duplicate_candidates_100k > 0) {
      dupMinBytes.value = 102400;
    } else {
      dupMinBytes.value = 0;
    }
    photoFolder.value = "DCIM" in next.folders ? "DCIM" : "";
  } catch (cause) {
    if (cancelling.value) pushToast(t("扫描已取消", "Scan cancelled"), "info", 2600);
    else error.value = String(cause);
  } finally { busy.value = ""; cancelling.value = false; progress.value = null; }
}

async function scanDuplicates() {
  if (busy.value || !report.value) return;
  busy.value = "duplicates";
  cancelling.value = false;
  error.value = "";
  progress.value = null;
  const onProgress = new Channel<AndroidProgress>((value) => {
    if (busy.value === "duplicates") progress.value = value;
  });
  try {
    const updated = await invoke<PhoneScan>("android_find_duplicates", {
      scanId: report.value.id,
      folder: dupFolder.value || null,
      minBytes: dupMinBytes.value,
      onProgress,
    });
    report.value = updated;
    for (const group of updated.duplicates) registerKnownFiles(group.files);
    groupLimit.value = 20;
    const nextSel = new Map(selected.value);
    for (const group of updated.duplicates) {
      if (group.files.every((f) => nextSel.has(f.key))) {
        nextSel.delete(group.files[0].key);
      }
    }
    selected.value = nextSel;
  } catch (cause) {
    if (cancelling.value) pushToast(t("查重已取消（已缓存指纹）", "Duplicate scan cancelled (cache preserved)"), "info", 3000);
    else error.value = String(cause);
  } finally { busy.value = ""; cancelling.value = false; progress.value = null; }
}

async function cancelScan() {
  cancelling.value = true;
  try { await invoke("android_cancel_scan"); }
  catch (cause) { cancelling.value = false; error.value = String(cause); }
}

async function scanSimilar() {
  if (busy.value || !report.value) return;
  busy.value = "similar";
  cancelling.value = false;
  error.value = "";
  progress.value = null;
  const onProgress = new Channel<AndroidProgress>((value) => { if (busy.value === "similar") progress.value = value; });
  try {
    const res = await invoke<SimilarReport>("android_find_similar", {
      scanId: report.value.id,
      folder: photoFolder.value || null,
      onProgress,
    });
    similar.value = res;
    for (const group of res.groups) registerKnownFiles(group.files);
    groupLimit.value = 20;
  } catch (cause) {
    if (cancelling.value) pushToast(t("相似照片检测已取消（已缓存特征）", "Similar scan cancelled (cache preserved)"), "info", 3000);
    else error.value = String(cause);
  } finally { busy.value = ""; cancelling.value = false; progress.value = null; }
}

async function scanQuality() {
  if (busy.value || !report.value) return;
  busy.value = "quality";
  cancelling.value = false;
  error.value = "";
  progress.value = null;
  const onProgress = new Channel<AndroidProgress>((value) => { if (busy.value === "quality") progress.value = value; });
  try {
    const res = await invoke<QualityReport>("android_find_quality_issues", {
      scanId: report.value.id,
      folder: photoFolder.value || null,
      sensitivity: qualitySensitivity.value,
      onProgress,
    });
    quality.value = res;
    registerKnownFiles(res.items.map((item) => item.file));
    qualityReasonFilter.value = "";
    qualityLimit.value = 20;
  } catch (cause) {
    if (cancelling.value) pushToast(t("画质筛选已取消（已缓存特征）", "Quality scan cancelled (cache preserved)"), "info", 3000);
    else error.value = String(cause);
  } finally { busy.value = ""; cancelling.value = false; progress.value = null; }
}

function canSelectInMap(map: Map<string, FileEntry>, file: Pick<FileEntry, "key" | "deletable">) {
  if (!report.value || !file.deletable) return false;
  if (map.has(file.key)) return true;
  const group = groupByKey.value.get(file.key);
  return !group || group.files.some((peer) => peer.key !== file.key && !map.has(peer.key));
}

function canSelect(file: Pick<FileEntry, "key" | "deletable">) {
  return canSelectInMap(selected.value, file);
}

function toggle(file: FileEntry, shiftKey = false) {
  const next = new Map(selected.value);
  const wantSelected = !next.has(file.key);
  if (shiftKey && lastAnchorKey.value) {
    const list = activeSelectableList.value;
    const start = list.findIndex((item) => item.key === lastAnchorKey.value);
    const end = list.findIndex((item) => item.key === file.key);
    if (start >= 0 && end >= 0) {
      const [lo, hi] = start <= end ? [start, end] : [end, start];
      for (let i = lo; i <= hi; i += 1) {
        const item = list[i];
        if (wantSelected) {
          if (canSelectInMap(next, item)) next.set(item.key, item);
        } else {
          next.delete(item.key);
        }
      }
      selected.value = next;
      lastAnchorKey.value = file.key;
      return;
    }
  }
  if (!wantSelected) next.delete(file.key);
  else if (canSelectInMap(next, file)) next.set(file.key, file);
  selected.value = next;
  lastAnchorKey.value = file.key;
}

function onCheckboxClick(file: FileEntry, event: MouseEvent) {
  const input = event.currentTarget as HTMLInputElement | null;
  if (busy.value || (tab.value === "files" && fileLoading.value)) {
    if (input) input.checked = selected.value.has(file.key);
    return;
  }
  if (!selected.value.has(file.key) && !canSelect(file)) {
    if (input) input.checked = false;
    return;
  }
  toggle(file, event.shiftKey);
  if (input) input.checked = selected.value.has(file.key);
}

function onRowClick(file: FileEntry, event: MouseEvent) {
  if (busy.value || (tab.value === "files" && fileLoading.value)) return;
  const target = event.target as HTMLElement | null;
  if (target?.closest("button, input, a")) return;
  if (!event.shiftKey && window.getSelection()?.toString()) return;
  if (!selected.value.has(file.key) && !canSelect(file)) return;
  if (event.shiftKey) event.preventDefault();
  toggle(file, event.shiftKey);
}

function stepPreview(delta: number) {
  const list = previewList.value;
  const idx = previewIndex.value;
  if (idx < 0 || !list.length) return;
  const next = list[idx + delta];
  if (next) void showMedia(next);
}

function applyPostRemovalSnapshot(updated: PhoneScan, removedKeys: string[]) {
  const removedSet = new Set(removedKeys);
  if (updated.free != null) {
    phones.value = phones.value.map((p) => (isSelectedPhone(p) ? { ...p, free: updated.free } : p));
  }
  const nextSel = new Map<string, FileEntry>();
  for (const [k, v] of selected.value) {
    if (!removedSet.has(k)) nextSel.set(k, v);
  }
  selected.value = nextSel;
  lastAnchorKey.value = null;

  const nextThumbs = new Map(thumbnails.value);
  for (const key of removedSet) {
    nextThumbs.delete(key);
    knownFiles.delete(key);
    pendingVideoThumbs.delete(key);
    const url = highResPreviews.get(key);
    if (url) {
      URL.revokeObjectURL(url);
      highResPreviews.delete(key);
    }
  }
  thumbnails.value = nextThumbs;

  if (preview.value && removedSet.has(preview.value.file.key)) {
    closePreview();
  }
  if (compareModal.value) {
    const kept = compareModal.value.files.filter((f) => !removedSet.has(f.key));
    compareModal.value = kept.length > 1 ? { ...compareModal.value, files: kept } : null;
  }

  if (similar.value) {
    const groups = similar.value.groups
      .map((g) => {
        const kept = g.files.filter((f) => !removedSet.has(f.key));
        if (kept.length <= 1) return null;
        const rec = kept.some((f) => f.key === g.recommended_key) ? g.recommended_key : kept[0].key;
        return { ...g, files: kept, recommended_key: rec };
      })
      .filter((g): g is SimilarGroup => g !== null);
    similar.value = { ...similar.value, groups };
  }
  if (quality.value) {
    const items = quality.value.items.filter((item) => !removedSet.has(item.file.key));
    quality.value = { ...quality.value, items };
  }

  if (folder.value && !(folder.value in updated.folders)) {
    folder.value = "";
    parent.value = null;
  }
  if (bucket.value && !updated.buckets.some((b) => b.id === bucket.value)) {
    bucket.value = "";
    socialSource.value = "";
  }
  report.value = updated;
}

function toggleCompareFile(file: CompareFile) {
  const match = compareModal.value?.files.find((item) => item.key === file.key);
  if (match) toggle(match);
}

function smartSelectDuplicates(policy: "oldest" | "newest" | "dcim") {
  dupSelectMenuOpen.value = false;
  const groups = report.value?.duplicates ?? [];
  if (!groups.length) return;
  const next = new Map(selected.value);
  let picked = 0;
  for (const group of groups) {
    for (const file of group.files) next.delete(file.key);
    const ranked = [...group.files].sort((a, b) => {
      if (policy === "dcim") {
        const aScore = (a.path.toLowerCase().startsWith("dcim/") ? 0 : 1) * 10 + a.path.split("/").length;
        const bScore = (b.path.toLowerCase().startsWith("dcim/") ? 0 : 1) * 10 + b.path.split("/").length;
        if (aScore !== bScore) return aScore - bScore;
      }
      if (policy === "newest") {
        return (b.time ?? "").localeCompare(a.time ?? "");
      }
      return (a.time ?? "9999").localeCompare(b.time ?? "9999");
    });
    const keep = ranked.find((f) => !f.deletable) ?? ranked[0];
    for (const file of ranked) {
      if (file.key !== keep.key && file.deletable) {
        next.set(file.key, file);
        picked += 1;
      }
    }
  }
  selected.value = next;
  pushToast(t(`已选中 ${picked} 项冗余副本（每组保留 1 份）`, `Selected ${picked} duplicate copies (1 kept per group)`), "ok", 2800);
}

function smartSelectSimilarNonBest() {
  const groups = similar.value?.groups ?? [];
  if (!groups.length) return;
  const next = new Map(selected.value);
  let picked = 0;
  for (const group of groups) {
    for (const file of group.files) {
      if (file.key === group.recommended_key) {
        next.delete(file.key);
      } else if (file.deletable) {
        next.set(file.key, file);
        picked += 1;
      }
    }
  }
  selected.value = next;
  pushToast(t(`已选中 ${picked} 项非推荐照片`, `Selected ${picked} non-best photos`), "ok", 2800);
}

function selectAllFilteredQuality() {
  const next = new Map(selected.value);
  let picked = 0;
  for (const item of filteredQualityItems.value) {
    if (item.file.deletable && !next.has(item.file.key)) {
      next.set(item.file.key, item.file);
      picked += 1;
    }
  }
  selected.value = next;
  pushToast(
    picked
      ? t(`已选中 ${picked} 项低质照片`, `Selected ${picked} low-quality photos`)
      : t("当前结果已全部选中", "All eligible items already selected"),
    "info",
    2600
  );
}

async function selectCurrentFilteredFiles() {
  if (!report.value || selectingFiltered.value || busy.value) return;
  selectingFiltered.value = true;
  error.value = "";
  try {
    const matched = await invoke<FileEntry[]>("android_filter_keys", {
      scanId: report.value.id,
      filter: currentFilter(0, LIST_BATCH),
      includeReadonly: false,
      limit: 2000,
    });
    const next = new Map(selected.value);
    let added = 0;
    for (const file of matched) {
      if (!file.deletable || next.has(file.key)) continue;
      const group = groupByKey.value.get(file.key);
      if (group && !group.files.some((peer) => peer.key !== file.key && !next.has(peer.key))) continue;
      next.set(file.key, file);
      added += 1;
    }
    selected.value = next;
    pushToast(
      added
        ? t(`已选中 ${added} 项可清理文件`, `Selected ${added} eligible files`)
        : t("当前筛选无新增可清理项", "No additional eligible files in filter"),
      added ? "ok" : "info",
      2400
    );
  } catch (cause) {
    error.value = String(cause);
  } finally {
    selectingFiltered.value = false;
  }
}

function openCompareGroup(title: string, groupFiles: FileEntry[], recommendedKey?: string, sharpness?: Record<string, number>) {
  compareModal.value = { title, files: groupFiles, recommendedKey, sharpness };
}

function selectBucket(id: string) {
  if (!id || bucket.value === id) {
    bucket.value = "";
    socialSource.value = "";
    return;
  }
  bucket.value = id;
  socialSource.value = "";
  kind.value = "";
  parent.value = null;
  if (id === "large_video" || id === "old_large") order.value = "size";
}

function onKindChange() {
  if (kind.value && bucket.value) {
    bucket.value = "";
    socialSource.value = "";
  }
}

const canPreview = (file: FileEntry) => file.kind === "image" || file.kind === "video";
const thumbnailObserver = new IntersectionObserver((entries) => {
  for (const { target, isIntersecting } of entries) {
    const key = (target as HTMLElement).dataset.thumb;
    if (!key) continue;
    if (isIntersecting && target.isConnected) visibleThumbs.add(key);
    else visibleThumbs.delete(key);
  }
  void loadThumbnails();
  void loadVideoThumbnails();
}, { rootMargin: "120px 0px" });

const vThumbnail: ObjectDirective<HTMLElement, string> = {
  mounted(element, { value }) {
    element.dataset.thumb = value;
    thumbnailObserver.observe(element);
  },
  updated(element, { value, oldValue }) {
    if (value !== oldValue) {
      if (oldValue) visibleThumbs.delete(oldValue);
      element.dataset.thumb = value;
    }
  },
  unmounted(element, { value }) {
    thumbnailObserver.unobserve(element);
    visibleThumbs.delete(value);
  },
};

const isThumbnail = (src: string | undefined): src is string => !!src && src.startsWith("data:image/png;base64,");

function rememberThumbnail(key: string, src: string | null) {
  const next = new Map(thumbnails.value);
  next.set(key, src);
  if (next.size > 160) {
    for (const old of next.keys()) {
      if (visibleThumbs.has(old)) continue;
      next.delete(old);
      if (next.size <= 160) break;
    }
  }
  thumbnails.value = next;
}

async function loadThumbnails() {
  const scanId = report.value?.id;
  if (!scanId || !active || loadingThumbs || !mediaAvailable.value) return;
  const keys = [...visibleThumbs]
    .filter((key) => !thumbnails.value.has(key) && !pendingVideoThumbs.has(key))
    .slice(0, 4);
  if (!keys.length) {
    void loadVideoThumbnails();
    return;
  }
  loadingThumbs = true;
  let images: Record<string, string> = {};
  try { images = await invoke("android_thumbnails", { scanId, keys }); }
  catch { /* Unavailable thumbnails retain fallback media icon. */ }
  finally {
    if (report.value?.id === scanId) {
      for (const key of keys) {
        if (thumbnails.value.has(key)) continue;
        if (isThumbnail(images[key])) {
          rememberThumbnail(key, images[key]);
        } else {
          const meta = knownFiles.get(key);
          if (meta && meta.kind === "video" && meta.bytes > 0 && meta.bytes <= VIDEO_BG_THUMB_LIMIT) {
            pendingVideoThumbs.add(key);
          } else {
            rememberThumbnail(key, null);
          }
        }
      }
    }
    loadingThumbs = false;
    const moreFast = [...visibleThumbs].some((key) => !thumbnails.value.has(key) && !pendingVideoThumbs.has(key));
    if (moreFast) void loadThumbnails();
    else void loadVideoThumbnails();
  }
}

async function loadVideoThumbnails() {
  const scanId = report.value?.id;
  if (!scanId || !active || loadingThumbs || loadingVideoThumb || !mediaAvailable.value || preview.value) return;
  const nextKey = [...pendingVideoThumbs].find((key) => visibleThumbs.has(key) && !thumbnails.value.has(key));
  if (!nextKey) return;
  loadingVideoThumb = true;
  loadingVideoThumbKey.value = nextKey;
  try {
    const src = await invoke<string>("android_thumbnail", { scanId, key: nextKey, highRes: false });
    if (report.value?.id === scanId) {
      rememberThumbnail(nextKey, isThumbnail(src) ? src : null);
    }
  } catch {
    if (report.value?.id === scanId) {
      rememberThumbnail(nextKey, null);
    }
  } finally {
    pendingVideoThumbs.delete(nextKey);
    loadingVideoThumb = false;
    if (loadingVideoThumbKey.value === nextKey) loadingVideoThumbKey.value = "";
    if ([...visibleThumbs].some((key) => !thumbnails.value.has(key) && !pendingVideoThumbs.has(key))) {
      void loadThumbnails();
    } else {
      void loadVideoThumbnails();
    }
  }
}

watch(mediaAvailable, () => {
  void loadThumbnails();
  void loadVideoThumbnails();
});

function changeFolder(next: string) {
  folder.value = next;
  parent.value = null;
}

function goToFolder(file: FileEntry) {
  closePreview();
  const slash = file.path.lastIndexOf("/");
  folder.value = slash < 0 ? "." : file.path.split("/")[0];
  parent.value = slash < 0 ? "" : file.path.slice(0, slash);
  bucket.value = "";
  socialSource.value = "";
  tab.value = "files";
  kind.value = "";
  window.clearTimeout(queryDebounceTimer);
  queryInput.value = "";
  query.value = "";
  month.value = "";
  void nextTick(() => filePanel.value?.scrollIntoView({ block: "start" }));
}

async function openPhoneLocationByKey(key: string) {
  if (!report.value || openingLocation.value) return;
  openingLocation.value = true;
  error.value = "";
  try {
    await invoke("android_open_location", { scanId: report.value.id, key });
  } catch (cause) {
    pushToast(t(`无法定位设备目录：${String(cause)}`, `Cannot reveal device folder: ${String(cause)}`), "error");
  } finally {
    openingLocation.value = false;
  }
}

async function openPhoneLocation(file: Pick<FileEntry, "key">) {
  await openPhoneLocationByKey(file.key);
}

const audioTypes: Record<string, string> = {
  m4a: "audio/mp4", mp3: "audio/mpeg", wav: "audio/wav", ogg: "audio/ogg",
  opus: "audio/ogg", aac: "audio/aac", flac: "audio/flac", amr: "audio/amr", wma: "audio/x-ms-wma",
};

async function showMedia(file: FileEntry) {
  if (!mediaAvailable.value || !report.value || !(canPreview(file) || file.kind === "audio")) return;
  closePreview();
  const request = previewRequest;
  const scanId = report.value.id;
  const audio = file.kind === "audio";

  if (file.kind === "image") {
    const cachedHiRes = highResPreviews.get(file.key);
    if (cachedHiRes) {
      preview.value = { file, src: cachedHiRes, loading: false, upgrading: false, failed: false, zoomed: false };
      return;
    }
    const existingThumb = thumbnails.value.get(file.key) ?? "";
    preview.value = { file, src: existingThumb, loading: !existingThumb, upgrading: true, failed: false, zoomed: false };
    try {
      const bytes = await invoke<ArrayBuffer>("android_preview_image", { scanId, key: file.key });
      if (request !== previewRequest) return;
      if (!bytes.byteLength) throw Error("Empty image");
      const url = URL.createObjectURL(new Blob([bytes], { type: detectImageMime(bytes, file.path) }));
      rememberHighResPreview(file.key, url);
      preview.value = { file, src: url, loading: false, upgrading: false, failed: false, zoomed: false };
    } catch {
      if (request !== previewRequest) return;
      if (existingThumb) {
        preview.value = { file, src: existingThumb, loading: false, upgrading: false, failed: false, zoomed: false };
      } else {
        preview.value = { file, src: "", loading: false, upgrading: false, failed: true, zoomed: false };
      }
    }
    return;
  }

  if (audio) {
    preview.value = { file, src: "", loading: true, upgrading: false, failed: false, zoomed: false };
    try {
      const bytes = await invoke<ArrayBuffer>("android_read_audio", { scanId, key: file.key });
      if (request !== previewRequest) return;
      if (!bytes.byteLength) throw Error("Empty audio");
      const ext = file.path.split(".").at(-1)?.toLowerCase() ?? "";
      const src = URL.createObjectURL(new Blob([bytes], { type: audioTypes[ext] ?? "" }));
      preview.value = { file, src, loading: false, upgrading: false, failed: false, zoomed: false };
    } catch {
      if (request === previewRequest) preview.value = { file, src: "", loading: false, upgrading: false, failed: true, zoomed: false };
    }
    return;
  }

  const existing = thumbnails.value.get(file.key) ?? "";
  if (existing && file.bytes > HIGH_RES_VIDEO_RECHECK_LIMIT) {
    preview.value = { file, src: existing, loading: false, upgrading: false, failed: false, zoomed: false };
    return;
  }
  preview.value = { file, src: existing, loading: !existing, upgrading: !!existing, failed: false, zoomed: false };
  try {
    const src = await invoke<string>("android_thumbnail", { scanId, key: file.key, highRes: true });
    if (request !== previewRequest) return;
    if (!isThumbnail(src)) throw Error("Invalid thumbnail");
    rememberThumbnail(file.key, src);
    pendingVideoThumbs.delete(file.key);
    preview.value = { file, src, loading: false, upgrading: false, failed: false, zoomed: false };
  } catch {
    if (request !== previewRequest) return;
    if (existing) {
      preview.value = { file, src: existing, loading: false, upgrading: false, failed: false, zoomed: false };
    } else {
      preview.value = { file, src: "", loading: false, upgrading: false, failed: true, zoomed: false };
    }
  }
}

function audioFailed() {
  if (preview.value?.file.kind === "audio") preview.value.failed = true;
}

async function openMedia(file: { key: string; kind: string }) {
  if (!report.value || !mediaAvailable.value || openingMedia.value) return;
  openingMedia.value = true;
  error.value = "";
  try { await invoke("android_open_media", { scanId: report.value.id, key: file.key, chooseApp: file.kind === "audio" }); }
  catch (cause) { pushToast(String(cause), "error"); }
  finally { openingMedia.value = false; }
}

function openArchiveDrawer() {
  if (!selected.value.size || busy.value) return;
  if (!archiveTargetDir.value.trim()) {
    const safeModel = (phone.value?.model || phone.value?.name || "Phone").replace(/[\\/:*?"<>|]+/g, "_").trim() || "Phone";
    const root = defaultArchiveDrive.value.replace(/[\\/]+$/, "");
    archiveTargetDir.value = `${root}\\PhoneArchive\\${safeModel}`;
  }
  archiveDrawerOpen.value = true;
}

async function runArchive() {
  if (busy.value || !report.value || !selected.value.size || !archiveTargetDir.value.trim()) return;
  const scanId = report.value.id;
  const keys = [...selected.value.keys()];
  const targetDir = archiveTargetDir.value.trim();
  const removeAfter = archiveRemoveAfter.value;
  const bytes = formatBytes(selectedBytes.value);

  if (removeAfter) {
    busy.value = "confirm";
    const accepted = await requestConfirm({
      title: t("导出并清理所选文件？", "Export and remove selected files?"),
      message: t(`已选 ${keys.length} 项（${bytes}），目标路径：${targetDir}`, `${keys.length} items (${bytes}) -> ${targetDir}`),
      detail: t("逐文件复制并完成 BLAKE3 校验后再移除设备原件；同名冲突自动重命名。", "Each file is copied and BLAKE3-verified before removing the device original; collisions auto-rename."),
      warning: t("操作期间请保持 USB 连接。若启用云相册双向同步，移除原件可能影响云端状态。", "Keep USB connected. Removing originals may affect two-way cloud sync."),
      confirmText: t("确认导出并清理", "Export & remove"),
      tone: "danger",
      icon: "archive",
    });
    busy.value = "";
    if (!accepted) return;
  }

  archiveDrawerOpen.value = false;
  busy.value = "archive";
  cancelling.value = false;
  error.value = "";
  lastArchiveDir.value = "";
  transferProgress.value = null;

  const onProgress = new Channel<TransferProgress>((value) => {
    if (busy.value === "archive") transferProgress.value = value;
  });
  try {
    const outcome = await invoke<ArchiveResult>("android_archive", {
      scanId,
      keys,
      targetDir,
      removeAfter,
      onProgress,
    });
    lastArchiveDir.value = outcome.target_dir;
    if (removeAfter) {
      if (outcome.updated_scan && !outcome.stopped) {
        applyPostRemovalSnapshot(outcome.updated_scan, outcome.removed_keys ?? []);
      } else {
        resetReport();
      }
      pushToast(
        t(
          `已导出 ${outcome.archived} 项（${formatBytes(outcome.bytes_archived)}），释放设备空间 ${formatBytes(outcome.freed)}`,
          `Exported ${outcome.archived} items (${formatBytes(outcome.bytes_archived)}), freed ${formatBytes(outcome.freed)}`
        ),
        "ok",
        5000
      );
    } else {
      pushToast(
        t(
          `已导出 ${outcome.archived} 项（${formatBytes(outcome.bytes_archived)}），设备原件已保留`,
          `Exported ${outcome.archived} items (${formatBytes(outcome.bytes_archived)}), originals kept`
        ),
        "ok",
        4500
      );
      clearSelection();
    }
    if (outcome.stopped) {
      error.value = t(`导出中止：${outcome.stopped}`, `Export stopped: ${outcome.stopped}`);
    }
  } catch (cause) {
    if (removeAfter) resetReport();
    error.value = String(cause);
  } finally {
    busy.value = "";
    cancelling.value = false;
    transferProgress.value = null;
  }
}

async function clean(mode: CleanupMode) {
  if (busy.value || !report.value || !selected.value.size) return;
  const scanId = report.value.id;
  const keys = [...selected.value.keys()];
  const bytes = formatBytes(selectedBytes.value);
  const backup = mode === "backup";
  busy.value = "confirm";
  try {
    const accepted = await requestConfirm({
      title: backup ? t("备份并清理所选文件？", "Back up and clean selected files?") : t("永久删除所选文件？", "Permanently delete selected files?"),
      message: t(`已选 ${keys.length} 项，共 ${bytes}。`, `${keys.length} items selected (${bytes}).`),
      detail: backup
        ? t("先创建本地校验备份（恢复中心 → 手机备份），校验通过后移除原件。", "Creates a verified local backup (Recovery → Phone backups) before removing originals.")
        : t("不创建本地备份，直接永久移除原件且不可通过 CleanDisk 恢复。", "Removes device originals permanently without creating a local backup."),
      warning: t("操作期间请保持 USB 连接。移除共享媒体可能影响相册与云同步引用。", "Keep USB connected. Removing shared media may affect gallery or cloud sync references."),
      confirmText: backup ? t("备份清理", "Back up & clean") : t("永久删除", "Delete permanently"),
      tone: "danger",
      icon: backup ? "archive" : "trash",
    });
    if (!accepted) return;
    busy.value = "clean";
    cancelling.value = false;
    error.value = "";
    lastArchiveDir.value = "";
    transferProgress.value = null;
    const onProgress = new Channel<TransferProgress>((value) => {
      if (busy.value === "clean") transferProgress.value = value;
    });
    const outcome = await invoke<CleanupResult>("android_cleanup", { scanId, keys, mode, onProgress });
    if (outcome.updated_scan && !outcome.stopped) {
      applyPostRemovalSnapshot(outcome.updated_scan, outcome.removed_keys ?? []);
    } else {
      resetReport();
    }
    pushToast(
      t(`已清理 ${outcome.removed} 项，释放 ${formatBytes(outcome.freed)}`, `Removed ${outcome.removed} items, freed ${formatBytes(outcome.freed)}`),
      "ok",
      5000
    );
    if (outcome.stopped) error.value = t(`清理中止：${outcome.stopped}`, `Cleanup stopped: ${outcome.stopped}`);
  } catch (cause) {
    resetReport();
    error.value = String(cause);
  }
  finally { busy.value = ""; cancelling.value = false; transferProgress.value = null; }
}

function handleDocumentClick(event: MouseEvent) {
  const target = event.target as Node | null;
  if (dupSelectMenuOpen.value && dupSelectMenuRef.value && target && !dupSelectMenuRef.value.contains(target)) {
    dupSelectMenuOpen.value = false;
  }
}

function handleDocumentKeydown(event: KeyboardEvent) {
  if (event.key === "Escape") {
    dupSelectMenuOpen.value = false;
    return;
  }
  if (!preview.value || compareModal.value || busy.value) return;
  const activeTag = (document.activeElement as HTMLElement | null)?.tagName;
  if (activeTag === "INPUT" || activeTag === "TEXTAREA" || activeTag === "SELECT" || activeTag === "AUDIO") return;
  if (preview.value.file.kind === "audio") return;
  if (event.key === "ArrowLeft") {
    event.preventDefault();
    stepPreview(-1);
  } else if (event.key === "ArrowRight") {
    event.preventDefault();
    stepPreview(1);
  }
}

const fileName = (file: FileEntry) => file.path.split("/").at(-1) ?? file.path;
const parentPath = (file: FileEntry) => {
  const slash = file.path.lastIndexOf("/");
  return slash < 0 ? t("存储根目录", "Storage root") : file.path.slice(0, slash);
};
const minSizeLabel = (bytes: number) => {
  if (bytes >= 10 * 1024 * 1024) return "≥ 10 MB";
  if (bytes >= 1024 * 1024) return "≥ 1 MB";
  if (bytes >= 100 * 1024) return "≥ 100 KB";
  return t("全部体积", "All sizes");
};

onMounted(() => {
  document.addEventListener("click", handleDocumentClick);
  document.addEventListener("keydown", handleDocumentKeydown);
});
onActivated(startDetection);
onDeactivated(stopDetection);
onUnmounted(() => {
  window.clearTimeout(queryDebounceTimer);
  document.removeEventListener("click", handleDocumentClick);
  document.removeEventListener("keydown", handleDocumentKeydown);
  stopDetection();
  clearHighResPreviews();
  androidLocateHandler.value = null;
  thumbnailObserver.disconnect();
});
</script>

<template>
  <section class="android-panel" :aria-busy="!!busy">
    <!-- Compact Unified Device + Storage Summary Header -->
    <header class="android-surface android-header-card">
      <div class="android-header-row">
        <div class="android-device">
          <Icon name="phone" :size="18" />
          <div v-if="phone" class="min-w-0">
            <strong class="truncate">{{ phone.model || phone.name }}</strong>
            <small class="truncate">{{ phone.manufacturer ? `${phone.manufacturer} · ` : "" }}USB</small>
          </div>
          <strong v-else-if="!checkedPresence">{{ t("检测设备中…", "Detecting device…") }}</strong>
          <strong v-else>{{ phones.length > 1 ? t("选择设备", "Select device") : detected ? t("等待存储授权", "Awaiting storage access") : t("未连接设备", "No device connected") }}</strong>
        </div>

        <div v-if="phone" class="android-storage-inline">
          <div class="android-storage-metrics">
            <span>{{ t("总容量", "Capacity") }} <b>{{ phone.capacity == null ? "—" : formatBytes(phone.capacity) }}</b></span>
            <span class="android-dot">·</span>
            <span>{{ t("可用", "Free") }} <b>{{ phone.free == null ? "—" : formatBytes(phone.free) }}</b></span>
            <template v-if="report || busy === 'scan'">
              <span class="android-dot">·</span>
              <span>{{ t("已扫描", "Scanned") }} <b>{{ formatBytes(report ? scannedBytes : progress?.bytes ?? 0) }}</b></span>
            </template>
            <span
              v-if="report?.history_diff"
              class="android-delta-pill"
              :class="{ 'is-grow': (report.history_diff.used_delta_bytes ?? report.history_diff.scanned_delta_bytes) > 0 }"
              :title="historyDiffTooltip"
            >
              {{ t("较上次", "Δ") }} {{ formatSignedBytes(report.history_diff.used_delta_bytes ?? report.history_diff.scanned_delta_bytes) }}
            </span>
          </div>
          <div v-if="usedStoragePercent != null" class="android-capacity-track" :title="t(`已用 ${usedStoragePercent}%`, `${usedStoragePercent}% used`)">
            <div class="android-capacity-fill" :class="{ 'is-high': usedStoragePercent >= 85 }" :style="{ width: usedStoragePercent + '%' }" />
          </div>
        </div>

        <div class="android-header-actions">
          <button
            v-if="lastArchiveDir && !isActiveOperation && !isTransferring"
            type="button"
            class="cd-button cd-button-outline cd-button-sm"
            :title="lastArchiveDir"
            @click="revealInExplorer(lastArchiveDir, locale)"
          >
            <Icon name="folder" :size="13" />{{ t("导出目录", "Exports") }}
          </button>
          <button v-if="isActiveOperation || isTransferring" type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="cancelling" @click="cancelScan">
            {{ t("取消", "Cancel") }}
          </button>
          <button
            v-else
            type="button"
            class="cd-button cd-button-primary cd-button-sm"
            :disabled="!!busy || !phone"
            :title="t('索引设备共享存储', 'Index shared storage')"
            @click="scan"
          >
            <Icon name="search" :size="14" />{{ report ? t("重新扫描", "Rescan") : t("扫描", "Scan") }}
          </button>
        </div>
      </div>

      <div v-if="phones.length > 1" class="android-toolbar android-device-choices">
        <button v-for="item in phones" :key="item.id" type="button" class="cd-button cd-button-outline cd-button-xs" :aria-pressed="isSelectedPhone(item)" :disabled="!!busy" @click="changePhone(item.id)">
          {{ item.model || item.name }}
        </button>
      </div>
      <p v-if="checkedPresence && !phones.length && detected" class="android-header-hint">
        {{ t("请解锁设备并在系统提示中允许 USB 文件传输。", "Unlock the device and allow USB File Transfer.") }}
      </p>
      <p v-else-if="checkedPresence && !phones.length && !detectionError" class="android-header-hint">
        {{ t("通过 USB 连接手机并授权文件传输。", "Connect your phone via USB and allow file transfer.") }}
      </p>
      <p v-if="detectionError" class="android-error android-header-hint" role="status">{{ detectionError }}</p>
    </header>

    <ScanPulseCard v-if="isActiveOperation || isTransferring" :title="progressTitle"
      :detail="isTransferring ? transferProgress?.path : progress?.path"
      :elapsed-ms="isTransferring ? (transferProgress?.elapsed_ms ?? 0) : (progress?.elapsed_ms ?? 0)"
      :percent="cancelling ? null : progressPercent">
      <div class="cd-work-stats cd-code">
        <template v-if="isTransferring && transferProgress">
          <span>{{ t("文件", "Files") }} <strong>{{ transferProgress.completed }} / {{ transferProgress.total }}</strong></span>
          <span v-if="transferProgress.bytes_total > 0">{{ t("传输", "Transferred") }} <strong>{{ formatBytes(transferProgress.bytes_done) }} / {{ formatBytes(transferProgress.bytes_total) }}</strong></span>
          <span v-if="transferProgress.speed_bps > 0">{{ t("速率", "Speed") }} <strong>{{ formatBytes(transferProgress.speed_bps) }}/s</strong></span>
        </template>
        <template v-else-if="busy === 'scan'">
          <span>{{ t("文件", "Files") }} <strong>{{ (progress?.files ?? 0).toLocaleString() }}</strong></span>
          <span>{{ t("目录", "Folders") }} <strong>{{ (progress?.directories ?? 0).toLocaleString() }}</strong></span>
          <span>{{ t("体积", "Size") }} <strong>{{ formatBytes(progress?.bytes ?? 0) }}</strong></span>
        </template>
        <span v-else-if="progress?.total != null">{{ t("进度", "Progress") }} <strong>{{ progress.completed }} / {{ progress.total }}</strong></span>
      </div>
    </ScanPulseCard>

    <p v-if="error" class="android-error android-error-banner" role="alert">{{ error }}</p>

    <section v-if="busy === 'scan' && !report && progress?.rows.length" class="android-surface android-browser" :aria-label="t('实时索引', 'Live index')">
      <div class="android-folders android-live-folders">
        <h3>{{ t("已索引目录", "Indexed folders") }}</h3>
        <div v-for="[name, data] in liveFolders" :key="name"><span :title="name">{{ name === '.' ? t('存储根目录', 'Storage root') : name }}</span><strong>{{ formatBytes(data.bytes) }}</strong></div>
      </div>
      <div class="android-files">
        <h3>{{ t("已索引文件", "Indexed files") }}</h3>
        <ul class="android-list">
          <li v-for="file in progress.rows.slice(0, 12)" :key="file.key" class="android-live-file">
            <span class="android-file-name"><span><strong :title="file.path">{{ fileName(file) }}</strong><small>{{ parentPath(file) }}</small></span></span>
            <span class="android-file-size">{{ formatBytes(file.bytes) }}</span>
          </li>
        </ul>
      </div>
    </section>

    <template v-if="report">
      <!-- Consolidated 3-Tab + 2-Action Bar -->
      <div class="android-results-header">
        <nav class="cd-tabs" :aria-label="t('视图切换', 'Views')">
          <button type="button" :aria-pressed="tab === 'files'" @click="tab = 'files'">{{ t("文件", "Files") }}</button>
          <button type="button" :aria-pressed="tab === 'duplicates'" @click="tab = 'duplicates'; groupLimit = 20">
            {{ t("重复文件", "Duplicates") }}<template v-if="report.duplicate_scan"> ({{ report.duplicates.length }})</template>
          </button>
          <button type="button" :aria-pressed="tab === 'photos'" @click="tab = 'photos'; groupLimit = 20; qualityLimit = 20">
            {{ t("照片筛选", "Photo review") }}<template v-if="similar || quality"> ({{ photoBadgeCount }})</template>
          </button>
        </nav>

        <div class="android-action-group">
          <button
            type="button"
            class="cd-button cd-button-outline cd-button-sm"
            :disabled="!!busy || !selected.size"
            :title="t('按目录结构导出并校验', 'Export with checksum verification')"
            @click="openArchiveDrawer"
          >
            <Icon name="move" :size="13" />{{ t("导出", "Export") }}
          </button>

          <button
            type="button"
            class="cd-button cd-button-primary cd-button-sm"
            :disabled="!!busy || !selected.size"
            :title="t('校验备份后移除原件', 'Verify backup, then remove')"
            @click="clean('backup')"
          >
            <Icon name="archive" :size="13" />{{ t("备份清理", "Back up & clean") }}<template v-if="selected.size"> ({{ selected.size }})</template>
          </button>

          <button
            type="button"
            class="cd-button cd-button-outline cd-button-sm android-btn-danger"
            :disabled="!!busy || !selected.size"
            :title="t('永久删除（无备份）', 'Delete without backup')"
            @click="clean('direct')"
          >
            <Icon name="trash" :size="13" />{{ t("直接删除", "Delete") }}
          </button>
        </div>
      </div>

      <!-- Preview Drawer (aligned to AI Analysis drawer width) -->
      <RightDrawer :open="!!preview" :locale="locale" :title="preview ? fileName(preview.file) : ''"
        :subtitle="preview ? parentPath(preview.file) : ''" @close="closePreview">
        <template v-if="preview">
          <div class="android-preview">
            <div class="android-preview-meta">
              <small>{{ showTime(preview.file) }} · {{ formatBytes(preview.file.bytes) }}</small>
              <div class="android-preview-controls">
                <small v-if="preview.upgrading" class="android-preview-badge">{{ t("加载原图…", "Loading…") }}</small>
                <div v-if="previewIndex >= 0 && previewList.length > 1" class="android-preview-nav">
                  <button
                    type="button"
                    class="android-preview-nav-btn"
                    :disabled="previewIndex <= 0"
                    :title="t('上一项', 'Previous')"
                    @click="stepPreview(-1)"
                  >
                    <Icon name="chevron-left" :size="13" />
                  </button>
                  <span class="cd-code">{{ previewIndex + 1 }}/{{ previewList.length }}</span>
                  <button
                    type="button"
                    class="android-preview-nav-btn"
                    :disabled="previewIndex >= previewList.length - 1"
                    :title="t('下一项', 'Next')"
                    @click="stepPreview(1)"
                  >
                    <Icon name="chevron-right" :size="13" />
                  </button>
                </div>
                <button
                  type="button"
                  class="cd-button cd-button-xs"
                  :class="selected.has(preview.file.key) ? 'cd-button-primary' : 'cd-button-outline'"
                  :disabled="!!busy || (!selected.has(preview.file.key) && !canSelect(preview.file))"
                  :title="selected.has(preview.file.key) ? t('取消勾选', 'Unselect') : preview.file.deletable ? t('加入待清理', 'Select for cleanup') : t('只读受保护', 'Read-only')"
                  @click="toggle(preview.file)"
                >
                  <Icon name="check" :size="12" />{{ selected.has(preview.file.key) ? t("已选", "Selected") : preview.file.deletable ? t("勾选", "Select") : t("只读", "RO") }}
                </button>
              </div>
            </div>
            <p v-if="preview.loading && !preview.src" role="status">{{ preview.file.kind === 'audio' ? t('加载音频…', 'Loading audio…') : t('加载预览…', 'Loading preview…') }}</p>
            <p v-else-if="preview.failed && !preview.src" role="status">{{ preview.file.kind === 'audio' ? t('音频无法播放。', 'Audio playback unavailable.') : t('预览不可用。', 'Preview unavailable.') }}</p>
            <audio v-else-if="preview.file.kind === 'audio'" :src="preview.src" controls autoplay
              :aria-label="t('音频播放器', 'Audio player')" @error="audioFailed" />
            <div v-else class="android-preview-stage" :class="{ 'is-zoomed': preview.zoomed }">
              <img :src="preview.src" :alt="fileName(preview.file)"
                :title="preview.file.kind === 'image' ? (preview.zoomed ? t('适应窗口', 'Fit window') : t('1:1 原图', 'Actual size')) : undefined"
                @click="preview.file.kind === 'image' && (preview.zoomed = !preview.zoomed)" />
            </div>
          </div>
        </template>
        <template #footer>
          <template v-if="preview">
            <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="openingLocation" :title="t('资源管理器定位', 'Reveal in Explorer')" @click="openPhoneLocation(preview.file)">
              <Icon name="folder" :size="13" />{{ openingLocation ? t('定位中…', 'Opening…') : t('定位目录', 'Reveal') }}
            </button>
            <button type="button" class="cd-button cd-button-quiet cd-button-sm" :title="t('筛选此目录', 'Filter folder')" @click="goToFolder(preview.file)">{{ t('筛选', 'Filter') }}</button>
            <button v-if="preview.file.kind === 'image' && preview.src" type="button" class="cd-button cd-button-quiet cd-button-sm" @click="preview.zoomed = !preview.zoomed">
              {{ preview.zoomed ? t('适应', 'Fit') : t('1:1', '1:1') }}
            </button>
            <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="!mediaAvailable || openingMedia" @click="openMedia(preview.file)">
              {{ openingMedia ? t('读取中…', 'Loading…') : preview.file.kind === 'audio' ? t('选择应用', 'Open with') : t('系统打开', 'Open') }}
            </button>
          </template>
        </template>
      </RightDrawer>

      <!-- Export / Archive Drawer (aligned to AI Analysis drawer width) -->
      <RightDrawer :open="archiveDrawerOpen" :locale="locale" :title="t('导出至本地', 'Export to PC')"
        :subtitle="t(`已选 ${selected.size} 项 · ${formatBytes(selectedBytes)}`, `${selected.size} selected · ${formatBytes(selectedBytes)}`)"
        @close="archiveDrawerOpen = false">
        <div class="android-archive-form">
          <div class="android-archive-field">
            <label>{{ t("目标目录", "Destination folder") }}</label>
            <FolderTreePicker v-model="archiveTargetDir" :drive="defaultArchiveDrive" :volumes="volumes" :locale="locale"
              :show-free-space="true" :placeholder="t('选择或输入本地目录（如 D:\\PhoneArchive）', 'Choose a local folder (e.g. D:\\PhoneArchive)')" />
            <small>{{ t("保留原始目录层级并执行 BLAKE3 校验；同名不同内容自动重命名，不覆盖现有文件。", "Preserves folder hierarchy with BLAKE3 verification; auto-renames on name collision.") }}</small>
          </div>
          <div class="android-archive-modes">
            <label class="android-radio-card" :class="{ 'is-active': !archiveRemoveAfter }">
              <input v-model="archiveRemoveAfter" type="radio" :value="false" />
              <div>
                <strong>{{ t("仅导出副本", "Export copy only") }}</strong>
                <small>{{ t("保留设备端原件，不执行删除操作。", "Keeps device originals untouched.") }}</small>
              </div>
            </label>
            <label class="android-radio-card" :class="{ 'is-active': archiveRemoveAfter }">
              <input v-model="archiveRemoveAfter" type="radio" :value="true" />
              <div>
                <strong>{{ t("导出并清理", "Export & remove") }}</strong>
                <small>{{ t("单文件落盘并经 BLAKE3 校验通过后，移除设备端原件。", "Removes each device original only after local BLAKE3 verification passes.") }}</small>
              </div>
            </label>
          </div>
        </div>
        <template #footer>
          <button type="button" class="cd-button cd-button-outline cd-button-sm" @click="archiveDrawerOpen = false">{{ t("取消", "Cancel") }}</button>
          <button type="button" class="cd-button cd-button-primary cd-button-sm" :disabled="!archiveTargetDir.trim() || !selected.size || !!busy" @click="runArchive">
            <Icon name="move" :size="13" />{{ archiveRemoveAfter ? t("导出并清理", "Export & remove") : t("开始导出", "Start export") }}
          </button>
        </template>
      </RightDrawer>

      <!-- Side-by-side Comparison Modal -->
      <AndroidCompareModal
        :open="!!compareModal"
        :locale="locale"
        :scan-id="report.id"
        :title="compareModal?.title ?? ''"
        :files="compareModal?.files ?? []"
        :recommended-key="compareModal?.recommendedKey"
        :sharpness="compareModal?.sharpness"
        :selected-keys="selectedKeySet"
        :can-select="canSelect"
        :thumbnails="thumbnails"
        @close="compareModal = null"
        @toggle="toggleCompareFile"
        @open-location="openPhoneLocation"
        @open-media="openMedia"
      />

      <!-- Tab 1: Files (Unified Split-Pane Card) -->
      <div v-if="tab === 'files'" class="android-surface android-browser">
        <nav class="android-folders" :aria-label="t('目录列表', 'Folders')">
          <div class="android-folders-sticky">
            <button type="button" :aria-pressed="!folder" @click="changeFolder('')">
              <span class="android-folder-name">{{ t("全部目录", "All folders") }}</span>
              <small>{{ formatBytes(scannedBytes) }}</small>
            </button>
            <button
              v-for="[name, data] in folderRows"
              :key="name"
              type="button"
              class="android-folder-item"
              :style="{ '--folder-share': folderShare(data.bytes) }"
              :aria-pressed="folder === name"
              @click="changeFolder(name)"
            >
              <Icon name="folder" :size="15" />
              <span class="android-folder-name" :title="name === '.' ? t('存储根目录', 'Storage root') : name">{{ name === '.' ? t('存储根目录', 'Storage root') : name }}</span>
              <small>{{ formatBytes(data.bytes) }}</small>
            </button>
          </div>
        </nav>

        <div ref="filePanel" class="android-files">
          <!-- Responsive wrapping category bar with explicit "All" reset -->
          <div v-if="report.buckets?.length" class="android-buckets" :aria-label="t('快捷分类', 'Categories')">
            <button
              type="button"
              class="android-bucket-chip"
              :aria-pressed="!bucket"
              :title="t('全部分类', 'All categories')"
              @click="selectBucket('')"
            >
              <span>{{ t("全部", "All") }}</span>
            </button>
            <button
              v-for="sb in report.buckets"
              :key="sb.id"
              type="button"
              class="android-bucket-chip"
              :aria-pressed="bucket === sb.id"
              :title="bucketTooltip(sb)"
              @click="selectBucket(sb.id)"
            >
              <span>{{ bucketLabel(sb.id) }}</span>
              <small>{{ formatBytes(sb.bytes) }}</small>
            </button>
          </div>

          <!-- Source sub-chips when viewing App Media -->
          <div v-if="bucket === 'social_media' && report.social_sources?.length > 1" class="android-subchips">
            <button type="button" class="android-subchip" :aria-pressed="!socialSource" @click="socialSource = ''">{{ t("全部应用", "All apps") }}</button>
            <button
              v-for="src in report.social_sources"
              :key="src.id"
              type="button"
              class="android-subchip"
              :aria-pressed="socialSource === src.id"
              @click="socialSource = socialSource === src.id ? '' : src.id"
            >
              {{ socialLabel(src.id) }} ({{ src.files }})
            </button>
          </div>

          <!-- Compact 1-row Filter Bar -->
          <div class="android-toolbar android-filters">
            <input v-model="queryInput" type="search" :aria-label="t('搜索文件', 'Search files')" :placeholder="t('搜索文件名或路径', 'Search name or path')" />
            <select v-model="kind" :aria-label="t('文件类型', 'File type')" @change="onKindChange">
              <option value="">{{ t("全部类型", "All types") }}</option>
              <option v-for="item in Object.keys(kindLabels) as Kind[]" :key="item" :value="item">{{ kindLabel(item) }}</option>
            </select>
            <select v-model="order" :aria-label="t('排序方式', 'Sort order')">
              <option value="newest">{{ t("最新优先", "Newest") }}</option>
              <option value="oldest">{{ t("最早优先", "Oldest") }}</option>
              <option value="size">{{ t("体积降序", "Largest") }}</option>
            </select>
            <DatePicker v-model="month" :locale="locale" :placeholder="t('全部年月', 'All months')"
              :aria-label="t('按年月筛选', 'Filter by month')" :available-months="report.months" />
          </div>

          <!-- Cohesive Status + Filter Reset + Selection Control Bar -->
          <div class="android-list-bar" role="status">
            <div class="android-list-bar-left">
              <span v-if="fileLoading">{{ t("加载中…", "Loading…") }}</span>
              <span v-else-if="files.rows.length < files.total">
                {{ t(`已显示 ${files.rows.length} / ${files.total} 项`, `Showing ${files.rows.length} / ${files.total}`) }}
              </span>
              <span v-else>{{ t(`共 ${files.total} 项`, `${files.total} items`) }}</span>

              <span v-if="parent !== null" class="android-path-tag" :title="parent || t('存储根目录', 'Storage root')">
                <Icon name="folder" :size="12" />
                <span>{{ parent || t("存储根目录", "Storage root") }}</span>
                <button type="button" :aria-label="t('清除目录', 'Clear folder')" @click="parent = null">
                  <Icon name="x" :size="11" />
                </button>
              </span>

              <button
                v-if="hasActiveFileFilter"
                type="button"
                class="android-inline-link"
                :title="t('清除筛选', 'Reset filters')"
                @click="resetFileFilters"
              >
                {{ t("重置筛选", "Reset") }}
              </button>
            </div>

            <div class="android-list-bar-right">
              <template v-if="selected.size">
                <span class="android-selected-pill">{{ t(`已选 ${selected.size} 项`, `${selected.size} selected`) }} · {{ formatBytes(selectedBytes) }}</span>
                <button type="button" class="cd-button cd-button-quiet cd-button-xs" :disabled="!!busy" @click="clearSelection">
                  {{ t("清空已选", "Clear") }}
                </button>
              </template>
              <button
                v-if="files.total > 0"
                type="button"
                class="cd-button cd-button-outline cd-button-xs"
                :disabled="selectingFiltered || !!busy"
                :title="t('全选当前可清理项', 'Select filtered eligible')"
                @click="selectCurrentFilteredFiles"
              >
                {{ selectingFiltered ? t("选中中…", "Selecting…") : t("全选当前", "Select filtered") }}
              </button>
            </div>
          </div>

          <p v-if="fileError" class="android-error" role="alert">{{ fileError }}</p>
          <ul v-else class="android-list" :aria-busy="fileLoading">
            <template v-for="(file, index) in files.rows" :key="file.key">
              <li v-if="order !== 'size' && (index === 0 || showMonth(files.rows[index - 1]) !== showMonth(file))" class="android-month">{{ showMonth(file) }}</li>
              <li class="android-row" :class="{ 'is-selected': selected.has(file.key), 'is-selectable': selected.has(file.key) || canSelect(file) }" @click="onRowClick(file, $event)">
                <input type="checkbox" :checked="selected.has(file.key)" :aria-label="file.path" :title="!file.deletable ? t('只读受保护', 'Read-only') : undefined" :disabled="!!busy || fileLoading || !canSelect(file)" @click.stop="onCheckboxClick(file, $event)" />
                <span class="android-file-name">
                  <button
                    v-if="canPreview(file)"
                    v-thumbnail="file.key"
                    type="button"
                    class="android-row-thumb"
                    :class="{ 'is-thumb-loading': loadingVideoThumbKey === file.key }"
                    :disabled="!mediaAvailable || fileLoading"
                    :title="t('预览', 'Preview')"
                    :aria-label="t(`预览 ${fileName(file)}`, `Preview ${fileName(file)}`)"
                    @click="showMedia(file)"
                  >
                    <img v-if="thumbnails.get(file.key)" :src="thumbnails.get(file.key) ?? ''" alt="" />
                    <span v-if="file.kind === 'video' && thumbnails.get(file.key)" class="android-video-badge" aria-hidden="true">
                      <Icon name="play" :size="9" />
                    </span>
                    <span v-else-if="loadingVideoThumbKey === file.key" class="android-thumb-spinner" aria-hidden="true" />
                    <Icon v-else-if="!thumbnails.get(file.key)" :name="file.kind === 'video' ? 'play' : 'image'" :size="16" />
                  </button>
                  <button
                    v-else-if="file.kind === 'audio'"
                    type="button"
                    class="android-row-thumb is-audio"
                    :disabled="!mediaAvailable || fileLoading"
                    :title="t('播放', 'Play')"
                    :aria-label="t(`播放 ${fileName(file)}`, `Play ${fileName(file)}`)"
                    @click="showMedia(file)"
                  >
                    <Icon name="play" :size="15" />
                  </button>
                  <span
                    v-else-if="!file.deletable"
                    class="android-row-thumb is-readonly"
                    :title="t('只读受保护', 'Read-only')"
                  >
                    {{ t("只读", "RO") }}
                  </span>
                  <span v-else class="android-row-thumb is-ext" aria-hidden="true">
                    {{ fileExtBadge(file) }}
                  </span>

                  <span>
                    <span class="android-name-with-badge">
                      <button
                        type="button"
                        class="android-file-link"
                        :disabled="openingLocation"
                        :title="t(`定位：${parentPath(file)}`, `Reveal: ${parentPath(file)}`)"
                        @click="openPhoneLocation(file)"
                      >
                        {{ fileName(file) }}
                      </button>
                      <span v-if="!file.deletable && (canPreview(file) || file.kind === 'audio')" class="android-pill android-pill-ro" :title="t('只读受保护', 'Read-only')">{{ t("只读", "RO") }}</span>
                    </span>
                    <small>
                      <button type="button" class="android-subpath-btn" :title="t('筛选目录', 'Filter folder')" @click="goToFolder(file)">{{ parentPath(file) }}</button>
                      · {{ kindLabel(file.kind) }} · {{ showTime(file) }}
                    </small>
                  </span>
                </span>
                <span class="android-file-size">{{ formatBytes(file.bytes) }}</span>
              </li>
            </template>
          </ul>
          <p v-if="!fileLoading && !files.rows.length && !fileError" class="android-empty">{{ t("无匹配项。", "No matching items.") }}</p>
          <div v-if="remainingFilesCount > 0" class="android-load-more">
            <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="loadingMore || fileLoading" @click="loadMoreFiles">
              {{ loadingMore ? t("加载中…", "Loading…") : t(`加载更多（剩余 ${remainingFilesCount} 项）`, `Load more (${remainingFilesCount} remaining)`) }}
            </button>
          </div>
        </div>
      </div>

      <!-- Tab 2: Duplicates -->
      <div v-else-if="tab === 'duplicates'" class="android-surface android-section-card">
        <div class="android-toolbar android-scoped-bar">
          <select v-model="dupFolder" :disabled="!!busy" :aria-label="t('目录范围', 'Folder scope')">
            <option value="">{{ t("全部目录", "All folders") }}</option>
            <option v-for="[name] in folderRows" :key="name" :value="name">{{ name === '.' ? t('存储根目录', 'Storage root') : name }}</option>
          </select>
          <select v-model.number="dupMinBytes" :disabled="!!busy" :aria-label="t('体积阈值', 'Minimum size')">
            <option :value="1048576">{{ t(`≥ 1 MB${!dupFolder ? ` (${report.duplicate_candidates_1m} · 推荐)` : '（推荐）'}`, `≥ 1 MB${!dupFolder ? ` (${report.duplicate_candidates_1m} · Fast)` : ' (Fast)'}`) }}</option>
            <option :value="102400">{{ t(`≥ 100 KB${!dupFolder ? ` (${report.duplicate_candidates_100k})` : ''}`, `≥ 100 KB${!dupFolder ? ` (${report.duplicate_candidates_100k})` : ''}`) }}</option>
            <option :value="10485760">{{ t(`≥ 10 MB${!dupFolder ? ` (${report.duplicate_candidates_10m})` : ''}`, `≥ 10 MB${!dupFolder ? ` (${report.duplicate_candidates_10m})` : ''}`) }}</option>
            <option :value="0">{{ t(`全部体积${!dupFolder ? ` (${report.duplicate_candidates})` : ''}`, `All sizes${!dupFolder ? ` (${report.duplicate_candidates})` : ''}`) }}</option>
          </select>
          <button type="button" class="cd-button cd-button-primary cd-button-sm" :disabled="!!busy" @click="scanDuplicates">
            <Icon name="search" :size="13" />{{ t(report.duplicate_scan ? '重新查重' : '扫描重复', report.duplicate_scan ? 'Rescan' : 'Scan duplicates') }}
          </button>

          <div v-if="report.duplicate_scan && report.duplicates.length" ref="dupSelectMenuRef" class="android-dropdown-wrap">
            <button
              type="button"
              class="cd-button cd-button-outline cd-button-sm"
              :disabled="!!busy"
              :aria-expanded="dupSelectMenuOpen"
              aria-haspopup="menu"
              :title="t('按规则选中副本（每组保留 1 份）', 'Auto-select copies (keep 1/group)')"
              @click.stop="dupSelectMenuOpen = !dupSelectMenuOpen"
            >
              <Icon name="sparkles" :size="13" />{{ t("智能勾选", "Auto-select") }}<Icon name="chevron-down" :size="12" />
            </button>
            <div v-if="dupSelectMenuOpen" class="android-menu-popover android-menu-left" role="menu">
              <button type="button" role="menuitem" @click="smartSelectDuplicates('dcim')">
                <span>
                  <strong>{{ t("保留相册副本", "Keep DCIM") }}</strong>
                  <small>{{ t("优先保留 DCIM 原件", "Prefer DCIM copy") }}</small>
                </span>
              </button>
              <button type="button" role="menuitem" @click="smartSelectDuplicates('oldest')">
                <span>
                  <strong>{{ t("保留最早版本", "Keep earliest") }}</strong>
                  <small>{{ t("保留最早时间戳", "Keep earliest timestamp") }}</small>
                </span>
              </button>
              <button type="button" role="menuitem" @click="smartSelectDuplicates('newest')">
                <span>
                  <strong>{{ t("保留最新版本", "Keep latest") }}</strong>
                  <small>{{ t("保留最新时间戳", "Keep latest timestamp") }}</small>
                </span>
              </button>
            </div>
          </div>

          <div v-if="selected.size" class="android-inline-selection">
            <span class="android-selected-pill">{{ t(`已选 ${selected.size} 项`, `${selected.size} selected`) }} · {{ formatBytes(selectedBytes) }}</span>
            <button type="button" class="cd-button cd-button-quiet cd-button-xs" :disabled="!!busy" @click="clearSelection">{{ t("清空已选", "Clear") }}</button>
          </div>
        </div>

        <p v-if="!report.duplicate_scan" class="android-meta-line">
          {{ t(`同体积候选 ${report.duplicate_candidates} 项（≥ 1 MB 共 ${report.duplicate_candidates_1m} 项）。按需执行哈希比对，不影响索引速度。`, `${report.duplicate_candidates} same-size candidates (${report.duplicate_candidates_1m} ≥ 1 MB). Hash comparison runs on demand.`) }}
        </p>
        <template v-else>
          <p class="android-meta-line">
            {{ t(
              `范围：${report.duplicate_scope || '全部目录'} · ${minSizeLabel(report.duplicate_min_bytes)} · 比对 ${report.compared} 项 · 重复 ${report.duplicates.length} 组 · 可释放 ${formatBytes(duplicateReclaimableBytes)}`,
              `Scope: ${report.duplicate_scope || 'All'} · ${minSizeLabel(report.duplicate_min_bytes)} · Compared ${report.compared} · ${report.duplicates.length} groups · ${formatBytes(duplicateReclaimableBytes)} reclaimable`
            ) }}
          </p>
          <p v-if="!report.duplicates.length" class="android-empty">{{ t("当前范围内无重复文件。", "No exact duplicates in this scope.") }}</p>
        </template>

        <article v-for="group in report.duplicates.slice(0, groupLimit)" :key="group.hash" class="android-group">
          <div class="android-group-head">
            <h3>{{ t(`${group.files.length} 份相同`, `${group.files.length} identical`) }} · {{ formatBytes(group.files[0]?.bytes ?? 0) }}</h3>
            <button v-if="group.files[0]?.kind === 'image'" type="button" class="cd-button cd-button-quiet cd-button-xs"
              :title="t('并排对比', 'Compare side by side')"
              @click="openCompareGroup(t(`重复照片对比 (${group.files.length})`, `Duplicate compare (${group.files.length})`), group.files)">
              <Icon name="eye" :size="13" />{{ t("对比", "Compare") }}
            </button>
          </div>
          <ul class="android-list">
            <li v-for="file in group.files" :key="file.key" class="android-row" :class="{ 'is-selected': selected.has(file.key), 'is-selectable': selected.has(file.key) || canSelect(file) }" @click="onRowClick(file, $event)">
              <input type="checkbox" :checked="selected.has(file.key)" :aria-label="file.path" :title="!file.deletable ? t('只读受保护', 'Read-only') : undefined" :disabled="!!busy || !canSelect(file)" @click.stop="onCheckboxClick(file, $event)" />
              <span class="android-file-name">
                <button
                  v-if="canPreview(file)"
                  v-thumbnail="file.key"
                  type="button"
                  class="android-row-thumb"
                  :class="{ 'is-thumb-loading': loadingVideoThumbKey === file.key }"
                  :disabled="!mediaAvailable"
                  :title="t('预览', 'Preview')"
                  :aria-label="t(`预览 ${fileName(file)}`, `Preview ${fileName(file)}`)"
                  @click="showMedia(file)"
                >
                  <img v-if="thumbnails.get(file.key)" :src="thumbnails.get(file.key) ?? ''" alt="" />
                  <span v-if="file.kind === 'video' && thumbnails.get(file.key)" class="android-video-badge" aria-hidden="true">
                    <Icon name="play" :size="9" />
                  </span>
                  <span v-else-if="loadingVideoThumbKey === file.key" class="android-thumb-spinner" aria-hidden="true" />
                  <Icon v-else-if="!thumbnails.get(file.key)" :name="file.kind === 'video' ? 'play' : 'image'" :size="16" />
                </button>
                <button
                  v-else-if="file.kind === 'audio'"
                  type="button"
                  class="android-row-thumb is-audio"
                  :disabled="!mediaAvailable"
                  :title="t('播放', 'Play')"
                  :aria-label="t(`播放 ${fileName(file)}`, `Play ${fileName(file)}`)"
                  @click="showMedia(file)"
                >
                  <Icon name="play" :size="15" />
                </button>
                <span
                  v-else-if="!file.deletable"
                  class="android-row-thumb is-readonly"
                  :title="t('只读受保护', 'Read-only')"
                >
                  {{ t("只读", "RO") }}
                </span>
                <span v-else class="android-row-thumb is-ext" aria-hidden="true">
                  {{ fileExtBadge(file) }}
                </span>

                <span>
                  <span class="android-name-with-badge">
                    <button type="button" class="android-file-link" :disabled="openingLocation"
                      :title="t(`定位：${parentPath(file)}`, `Reveal: ${parentPath(file)}`)"
                      @click="openPhoneLocation(file)">{{ fileName(file) }}</button>
                    <span v-if="!file.deletable && (canPreview(file) || file.kind === 'audio')" class="android-pill android-pill-ro" :title="t('只读受保护', 'Read-only')">{{ t("只读", "RO") }}</span>
                  </span>
                  <small>
                    <button type="button" class="android-subpath-btn" :title="t('筛选目录', 'Filter folder')" @click="goToFolder(file)">{{ parentPath(file) }}</button>
                    · {{ kindLabel(file.kind) }} · {{ showTime(file) }}
                  </small>
                </span>
              </span>
              <span class="android-file-size">{{ formatBytes(file.bytes) }}</span>
            </li>
          </ul>
        </article>
        <div v-if="groupLimit < report.duplicates.length" class="android-load-more">
          <button type="button" class="cd-button cd-button-outline cd-button-sm" @click="groupLimit += 20">
            {{ t(`加载更多（剩余 ${report.duplicates.length - groupLimit} 组）`, `Load more (${report.duplicates.length - groupLimit} remaining)`) }}
          </button>
        </div>
      </div>

      <!-- Tab 3: Unified Photo Review (Similar + Low Quality) -->
      <div v-else class="android-surface android-section-card">
        <div class="android-toolbar android-scoped-bar">
          <div class="android-seg" role="tablist" :aria-label="t('照片筛选模式', 'Photo review mode')">
            <button type="button" role="tab" :aria-selected="photoMode === 'similar'" @click="photoMode = 'similar'">
              {{ t("相似照片", "Similar") }}<template v-if="similar"> ({{ similar.groups.length }})</template>
            </button>
            <button type="button" role="tab" :aria-selected="photoMode === 'quality'" @click="photoMode = 'quality'">
              {{ t("低质照片", "Low quality") }}<template v-if="quality"> ({{ quality.items.length }})</template>
            </button>
          </div>

          <select v-model="photoFolder" :disabled="!!busy" :aria-label="t('目录范围', 'Folder scope')">
            <option value="">{{ t("全部目录", "All folders") }}</option>
            <option v-for="[name] in folderRows" :key="name" :value="name">{{ name === '.' ? t('存储根目录', 'Storage root') : name }}</option>
          </select>

          <select v-if="photoMode === 'quality'" v-model="qualitySensitivity" :disabled="!!busy" :aria-label="t('判定阈值', 'Threshold')">
            <option value="strict">{{ t("阈值：严格", "Threshold: Strict") }}</option>
            <option value="balanced">{{ t("阈值：标准", "Threshold: Standard") }}</option>
            <option value="loose">{{ t("阈值：宽松", "Threshold: Loose") }}</option>
          </select>

          <button
            v-if="photoMode === 'similar'"
            type="button"
            class="cd-button cd-button-primary cd-button-sm"
            :disabled="!!busy"
            @click="scanSimilar"
          >
            <Icon name="search" :size="13" />{{ t(similar ? '重新检测' : '检测相似', similar ? 'Rescan' : 'Scan similar') }}
          </button>
          <button
            v-else
            type="button"
            class="cd-button cd-button-primary cd-button-sm"
            :disabled="!!busy"
            @click="scanQuality"
          >
            <Icon name="search" :size="13" />{{ t(quality ? '重新检测' : '检测低质', quality ? 'Rescan' : 'Scan quality') }}
          </button>

          <button
            v-if="photoMode === 'similar' && similar?.groups.length"
            type="button"
            class="cd-button cd-button-outline cd-button-sm"
            :disabled="!!busy"
            :title="t('选中每组非推荐项', 'Select non-best per group')"
            @click="smartSelectSimilarNonBest"
          >
            <Icon name="sparkles" :size="13" />{{ t("选中非推荐项", "Select non-best") }}
          </button>
          <button
            v-else-if="photoMode === 'quality' && filteredQualityItems.length"
            type="button"
            class="cd-button cd-button-outline cd-button-sm"
            :disabled="!!busy"
            @click="selectAllFilteredQuality"
          >
            {{ t("全选当前项", "Select all") }}
          </button>

          <div v-if="selected.size" class="android-inline-selection">
            <span class="android-selected-pill">{{ t(`已选 ${selected.size} 项`, `${selected.size} selected`) }} · {{ formatBytes(selectedBytes) }}</span>
            <button type="button" class="cd-button cd-button-quiet cd-button-xs" :disabled="!!busy" @click="clearSelection">{{ t("清空已选", "Clear") }}</button>
          </div>
        </div>

        <!-- Mode A: Similar Photos -->
        <template v-if="photoMode === 'similar'">
          <p class="android-meta-line">
            <template v-if="similar">
              {{ t(
                `范围：${similar.scope || '全部目录'} · 分析 ${similar.examined} 张（缓存命中 ${similar.cached_hits}）· 检出 ${similar.groups.length} 组`,
                `Scope: ${similar.scope || 'All'} · Analyzed ${similar.examined} (${similar.cached_hits} cached) · ${similar.groups.length} groups`
              ) }}{{ similar.limited ? t(" · 限最新 3,000 张", " · capped at newest 3,000") : "" }}
            </template>
            <template v-else>
              {{ t("离线计算视觉指纹与清晰度评分，自动标注推荐保留项，支持并排原图对比。", "Offline perceptual grouping with sharpness ranking and side-by-side comparison.") }}
            </template>
          </p>
          <p v-if="similar && !similar.groups.length" class="android-empty">{{ t("当前范围内无相似照片。", "No similar photos in this scope.") }}</p>

          <article v-for="group in (similar?.groups ?? []).slice(0, groupLimit)" :key="group.files[0].key" class="android-group">
            <div class="android-group-head">
              <h3>{{ t(`${group.files.length} 张相似`, `${group.files.length} similar`) }}</h3>
              <button type="button" class="cd-button cd-button-outline cd-button-xs"
                :title="t('并排对比', 'Compare side by side')"
                @click="openCompareGroup(t(`相似照片对比 (${group.files.length})`, `Similar compare (${group.files.length})`), group.files, group.recommended_key, group.sharpness)">
                <Icon name="eye" :size="13" />{{ t("对比", "Compare") }}
              </button>
            </div>
            <ul class="android-list">
              <li v-for="file in group.files" :key="file.key" class="android-row" :class="{ 'is-selected': selected.has(file.key), 'is-selectable': selected.has(file.key) || canSelect(file) }" @click="onRowClick(file, $event)">
                <input type="checkbox" :checked="selected.has(file.key)" :aria-label="file.path" :title="!file.deletable ? t('只读受保护', 'Read-only') : undefined" :disabled="!!busy || !canSelect(file)" @click.stop="onCheckboxClick(file, $event)" />
                <span class="android-file-name">
                  <button v-thumbnail="file.key" type="button" class="android-row-thumb"
                    :disabled="!mediaAvailable" :title="t('预览', 'Preview')" :aria-label="t(`预览 ${fileName(file)}`, `Preview ${fileName(file)}`)" @click="showMedia(file)">
                    <img v-if="thumbnails.get(file.key)" :src="thumbnails.get(file.key) ?? ''" alt="" />
                    <Icon v-else name="image" :size="16" />
                  </button>
                  <span>
                    <span class="android-name-with-badge">
                      <button type="button" class="android-file-link" :disabled="openingLocation"
                        :title="t(`定位：${parentPath(file)}`, `Reveal: ${parentPath(file)}`)"
                        @click="openPhoneLocation(file)">{{ fileName(file) }}</button>
                      <span v-if="!file.deletable" class="android-pill android-pill-ro" :title="t('只读受保护', 'Read-only')">{{ t("只读", "RO") }}</span>
                      <span v-if="group.recommended_key === file.key" class="android-pill android-pill-best" :title="t('按锐度与体积推荐', 'Best by sharpness & size')">{{ t("推荐", "Best") }}</span>
                      <span v-if="group.sharpness[file.key] != null" class="android-pill">{{ t(`锐度 ${Math.round(group.sharpness[file.key])}`, `Sharp ${Math.round(group.sharpness[file.key])}`) }}</span>
                    </span>
                    <small>
                      <button type="button" class="android-subpath-btn" :title="t('筛选目录', 'Filter folder')" @click="goToFolder(file)">{{ parentPath(file) }}</button>
                      · {{ showTime(file) }}
                    </small>
                  </span>
                </span>
                <span class="android-file-size">{{ formatBytes(file.bytes) }}</span>
              </li>
            </ul>
          </article>
          <div v-if="similar && groupLimit < similar.groups.length" class="android-load-more">
            <button type="button" class="cd-button cd-button-outline cd-button-sm" @click="groupLimit += 20">
              {{ t(`加载更多（剩余 ${similar.groups.length - groupLimit} 组）`, `Load more (${similar.groups.length - groupLimit} remaining)`) }}
            </button>
          </div>
        </template>

        <!-- Mode B: Low Quality Photos -->
        <template v-else>
          <p class="android-meta-line">
            <template v-if="quality">
              {{ t(
                `范围：${quality.scope || '全部目录'} · 分析 ${quality.examined} 张（缓存命中 ${quality.cached_hits}）· 检出 ${quality.items.length} 项`,
                `Scope: ${quality.scope || 'All'} · Analyzed ${quality.examined} (${quality.cached_hits} cached) · ${quality.items.length} flagged`
              ) }}
            </template>
            <template v-else>
              {{ t("离线评估锐度与曝光指标（自动排除截屏，与相似照片共享缓存），筛查失焦、欠曝与过曝照片。", "Offline sharpness and exposure screening (excludes screenshots, shares signature cache).") }}
            </template>
          </p>

          <template v-if="quality">
            <div v-if="quality.items.length" class="android-subchips">
              <button type="button" class="android-subchip" :aria-pressed="!qualityReasonFilter" @click="qualityReasonFilter = ''">{{ t(`全部 (${quality.items.length})`, `All (${quality.items.length})`) }}</button>
              <button v-if="qualityReasonCounts.dark" type="button" class="android-subchip" :aria-pressed="qualityReasonFilter === 'dark'" @click="qualityReasonFilter = qualityReasonFilter === 'dark' ? '' : 'dark'">{{ t(`曝光不足 (${qualityReasonCounts.dark})`, `Underexposed (${qualityReasonCounts.dark})`) }}</button>
              <button v-if="qualityReasonCounts.overexposed" type="button" class="android-subchip" :aria-pressed="qualityReasonFilter === 'overexposed'" @click="qualityReasonFilter = qualityReasonFilter === 'overexposed' ? '' : 'overexposed'">{{ t(`曝光过度 (${qualityReasonCounts.overexposed})`, `Overexposed (${qualityReasonCounts.overexposed})`) }}</button>
              <button v-if="qualityReasonCounts.blurry" type="button" class="android-subchip" :aria-pressed="qualityReasonFilter === 'blurry'" @click="qualityReasonFilter = qualityReasonFilter === 'blurry' ? '' : 'blurry'">{{ t(`画面模糊 (${qualityReasonCounts.blurry})`, `Blurry (${qualityReasonCounts.blurry})`) }}</button>
            </div>
            <ul v-if="filteredQualityItems.length" class="android-list">
              <li v-for="item in filteredQualityItems.slice(0, qualityLimit)" :key="item.file.key" class="android-row" :class="{ 'is-selected': selected.has(item.file.key), 'is-selectable': selected.has(item.file.key) || canSelect(item.file) }" @click="onRowClick(item.file, $event)">
                <input type="checkbox" :checked="selected.has(item.file.key)" :aria-label="item.file.path" :title="!item.file.deletable ? t('只读受保护', 'Read-only') : undefined" :disabled="!!busy || !canSelect(item.file)" @click.stop="onCheckboxClick(item.file, $event)" />
                <span class="android-file-name">
                  <button v-thumbnail="item.file.key" type="button" class="android-row-thumb"
                    :disabled="!mediaAvailable" :title="t('预览', 'Preview')" :aria-label="t(`预览 ${fileName(item.file)}`, `Preview ${fileName(item.file)}`)" @click="showMedia(item.file)">
                    <img v-if="thumbnails.get(item.file.key)" :src="thumbnails.get(item.file.key) ?? ''" alt="" />
                    <Icon v-else name="image" :size="16" />
                  </button>
                  <span>
                    <span class="android-name-with-badge">
                      <button type="button" class="android-file-link" :disabled="openingLocation"
                        :title="t(`定位：${parentPath(item.file)}`, `Reveal: ${parentPath(item.file)}`)"
                        @click="openPhoneLocation(item.file)">{{ fileName(item.file) }}</button>
                      <span v-if="!item.file.deletable" class="android-pill android-pill-ro" :title="t('只读受保护', 'Read-only')">{{ t("只读", "RO") }}</span>
                      <span class="android-pill android-pill-warn">{{ qualityReasonLabel(item.reason) }}</span>
                      <span class="android-pill">{{ t(`锐度 ${Math.round(item.sharpness)} · 亮度 ${Math.round(item.luma_mean)}`, `Sharp ${Math.round(item.sharpness)} · Luma ${Math.round(item.luma_mean)}`) }}</span>
                    </span>
                    <small>
                      <button type="button" class="android-subpath-btn" :title="t('筛选目录', 'Filter folder')" @click="goToFolder(item.file)">{{ parentPath(item.file) }}</button>
                      · {{ showTime(item.file) }}
                    </small>
                  </span>
                </span>
                <span class="android-file-size">{{ formatBytes(item.file.bytes) }}</span>
              </li>
            </ul>
            <p v-else class="android-empty">{{ t("当前范围内无低质照片。", "No low-quality photos in this scope.") }}</p>
            <div v-if="qualityLimit < filteredQualityItems.length" class="android-load-more">
              <button type="button" class="cd-button cd-button-outline cd-button-sm" @click="qualityLimit += 20">
                {{ t(`加载更多（剩余 ${filteredQualityItems.length - qualityLimit} 项）`, `Load more (${filteredQualityItems.length - qualityLimit} remaining)`) }}
              </button>
            </div>
          </template>
        </template>
      </div>
    </template>
  </section>
</template>

<style scoped>
.android-panel { display: grid; gap: 8px; min-width: 0; }
.android-surface { padding: 10px 12px; border: 1px solid var(--cd-border); border-radius: 10px; background: var(--cd-surface); }
.android-header-card { padding: 9px 12px; }
.android-header-row { display: flex; flex-wrap: wrap; align-items: center; gap: 12px; }
.android-device { display: inline-flex; align-items: center; gap: 8px; min-width: 0; flex: 0 1 auto; }
.android-device strong { display: block; font-size: 0.92rem; line-height: 1.2; }
.android-device small { display: block; font-size: 0.75rem; color: var(--cd-ink-3); line-height: 1.2; }
.android-storage-inline { flex: 1 1 240px; min-width: 0; display: grid; gap: 4px; padding-inline: 10px; border-left: 1px solid var(--cd-border); }
.android-storage-metrics { display: flex; flex-wrap: wrap; align-items: center; gap: 5px; font-size: 0.8rem; color: var(--cd-ink-3); font-variant-numeric: tabular-nums; }
.android-storage-metrics b { color: var(--cd-ink); font-weight: 650; }
.android-dot { opacity: 0.45; }
.android-delta-pill { padding: 1px 6px; border-radius: 999px; font-size: 0.72rem; background: var(--cd-surface-2); color: var(--cd-ink-2); cursor: help; }
.android-delta-pill.is-grow { background: rgba(180, 83, 9, 0.12); color: var(--cd-warn-ink, #b45309); font-weight: 600; }
.android-capacity-track { height: 4px; border-radius: 999px; background: var(--cd-surface-2); overflow: hidden; max-width: 340px; }
.android-capacity-fill { height: 100%; border-radius: inherit; background: var(--cd-accent); transition: width 240ms ease; }
.android-capacity-fill.is-high { background: var(--cd-warn-ink, #b45309); }
.android-header-actions { display: inline-flex; align-items: center; gap: 6px; margin-left: auto; flex: none; }
.android-header-hint { margin: 6px 0 0; font-size: 0.82rem; color: var(--cd-ink-2); }
.android-device-choices { margin-top: 6px; }
.android-error-banner { margin: 0; padding: 8px 10px; border: 1px solid color-mix(in srgb, var(--cd-danger-ink) 35%, transparent); border-radius: 8px; background: color-mix(in srgb, var(--cd-danger-ink) 8%, transparent); font-size: 0.82rem; }

.android-toolbar, .android-results-header { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.android-results-header { justify-content: space-between; padding-inline: 2px; }
.android-action-group { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 6px; }
.android-btn-danger:not(:disabled):hover { border-color: color-mix(in srgb, var(--cd-danger-ink) 55%, transparent); color: var(--cd-danger-ink); background: color-mix(in srgb, var(--cd-danger-ink) 6%, transparent); }

.android-dropdown-wrap { position: relative; display: inline-flex; align-items: stretch; }
.android-menu-popover {
  position: absolute;
  top: calc(100% + 4px);
  right: 0;
  z-index: 40;
  min-width: 224px;
  padding: 5px;
  border: 1px solid var(--cd-border);
  border-radius: 10px;
  background: var(--cd-surface);
  box-shadow: 0 12px 28px rgba(0, 0, 0, 0.16);
  display: grid;
  gap: 2px;
}
.android-menu-popover.android-menu-left { right: auto; left: 0; }
.android-menu-popover button {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  width: 100%;
  padding: 7px 9px;
  border: 0;
  border-radius: 7px;
  background: transparent;
  text-align: left;
  cursor: pointer;
  color: var(--cd-ink);
}
.android-menu-popover button:hover { background: var(--cd-surface-2); }
.android-menu-popover button strong { display: block; font-size: 0.85rem; font-weight: 600; }
.android-menu-popover button small { display: block; font-size: 0.76rem; color: var(--cd-ink-3); margin-top: 1px; }

.android-panel select,
.android-panel input[type="search"] {
  min-width: 0;
  height: 30px;
  box-sizing: border-box;
  background: var(--cd-surface);
  color: var(--cd-ink);
  border: 1px solid var(--cd-border);
  border-radius: 6px;
  padding: 0 8px;
  font-size: 12px;
  line-height: 1.2;
}
.android-section-card { display: grid; gap: 8px; }
.android-scoped-bar { margin: 0; }
.android-meta-line { margin: 0; font-size: 0.85rem; color: var(--cd-ink-3); }
.android-empty { margin: 10px 0 4px; font-size: 0.9rem; color: var(--cd-ink-3); }

.android-seg { display: inline-flex; padding: 2px; border: 1px solid var(--cd-border); border-radius: 7px; background: var(--cd-surface-subtle); }
.android-seg button { padding: 4px 10px; border: 0; border-radius: 5px; background: transparent; color: var(--cd-ink-2); font-size: 12px; cursor: pointer; }
.android-seg button[aria-selected="true"] { background: var(--cd-surface); color: var(--cd-ink); font-weight: 600; box-shadow: 0 1px 2px rgba(0, 0, 0, 0.08); }

.android-browser {
  display: grid;
  grid-template-columns: 188px minmax(0, 1fr);
  align-items: stretch;
  padding: 0;
}
.android-folders {
  min-width: 0;
  padding: 8px;
  background: var(--cd-surface-subtle);
  border-right: 1px solid var(--cd-border);
  border-radius: 9px 0 0 9px;
}
.android-folders-sticky {
  position: sticky;
  top: 8px;
  display: grid;
  gap: 2px;
}
.android-folders button { position: relative; overflow: hidden; display: flex; align-items: center; gap: 6px; min-width: 0; max-width: 100%; text-align: start; padding: 6px 7px; border-radius: 6px; font-size: 12.5px; }
.android-folders button.android-folder-item::after {
  content: "";
  position: absolute;
  left: 7px;
  bottom: 1px;
  height: 2px;
  width: calc((100% - 14px) * var(--folder-share, 0) / 100);
  border-radius: 999px;
  background: color-mix(in srgb, var(--cd-accent) 26%, transparent);
  pointer-events: none;
  transition: background 140ms ease;
}
.android-folders button.android-folder-item[aria-pressed="true"]::after {
  background: color-mix(in srgb, var(--cd-accent) 55%, transparent);
}
.android-folders button svg { flex: none; }
.android-folder-name { min-width: 0; flex: 1; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.android-folders button small { flex: none; white-space: nowrap; text-align: right; font-size: 11.5px; color: var(--cd-ink-3); font-variant-numeric: tabular-nums; }
.android-folders button[aria-pressed="true"] { background: var(--cd-accent-soft); color: var(--cd-accent); font-weight: 650; }
.android-folders button[aria-pressed="true"] small { color: inherit; opacity: 0.85; }
.android-folders button:hover { background: var(--cd-surface-2); }

.android-files { display: grid; align-content: start; gap: 7px; min-width: 0; padding: 10px 14px; background: var(--cd-surface); border-radius: 0 9px 9px 0; }
.android-buckets { display: flex; flex-wrap: wrap; align-items: center; gap: 5px; }
.android-bucket-chip {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 9px;
  border: 1px solid var(--cd-border);
  border-radius: 999px;
  background: var(--cd-surface-subtle);
  font-size: 12px;
  line-height: 1.4;
  cursor: pointer;
  white-space: nowrap;
  transition: border-color 120ms ease, background 120ms ease;
}
.android-bucket-chip small { color: var(--cd-ink-3); font-size: 11px; font-variant-numeric: tabular-nums; }
.android-bucket-chip:hover { border-color: var(--cd-accent); }
.android-bucket-chip[aria-pressed="true"] { background: var(--cd-accent-soft); border-color: var(--cd-accent); color: var(--cd-accent); font-weight: 600; }
.android-bucket-chip[aria-pressed="true"] small { color: inherit; opacity: 0.85; }

.android-subchips { display: flex; flex-wrap: wrap; gap: 5px; }
.android-subchip { flex: none; padding: 2px 8px; border: 1px solid var(--cd-border); border-radius: 999px; background: var(--cd-surface); font-size: 11.5px; color: var(--cd-ink-2); cursor: pointer; white-space: nowrap; }
.android-subchip[aria-pressed="true"] { background: var(--cd-accent); border-color: var(--cd-accent); color: #fff; font-weight: 600; }

.android-filters input { flex: 1 1 170px; }
.android-filters :deep(.cd-datepicker-trigger) {
  height: 30px;
  min-width: 108px;
  padding: 0 8px;
  gap: 5px;
  border: 1px solid var(--cd-border);
  border-radius: 6px;
  background: var(--cd-surface);
  color: var(--cd-ink);
  font-size: 12px;
  line-height: 1.2;
}
.android-filters :deep(.cd-datepicker-value) {
  font-size: 12px;
  color: var(--cd-ink);
}
.android-filters :deep(.cd-datepicker-popover) {
  left: auto;
  right: 0;
  width: 220px;
  padding: 8px;
}
.android-filters :deep(.cd-dp-header) { margin-bottom: 5px; }
.android-filters :deep(.cd-dp-nav-btn) { width: 22px; height: 22px; }
.android-filters :deep(.cd-dp-title-btn) { font-size: 12px; padding: 2px 6px; }
.android-filters :deep(.cd-dp-months) { gap: 4px; padding: 2px 0 5px; }
.android-filters :deep(.cd-dp-month-btn) { height: 28px; font-size: 12px; border-radius: 6px; }
.android-filters :deep(.cd-dp-footer) { padding-top: 6px; }

.android-list-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 4px 0 6px;
  border-bottom: 1px solid var(--cd-border);
  font-size: 0.8rem;
  color: var(--cd-ink-3);
}
.android-list-bar-left, .android-list-bar-right { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 7px; min-width: 0; }
.android-inline-selection { display: inline-flex; align-items: center; gap: 6px; margin-left: auto; }
.android-selected-pill {
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--cd-accent-soft);
  color: var(--cd-accent);
  font-size: 0.76rem;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}
.android-path-tag {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 240px;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--cd-surface-2);
  color: var(--cd-ink-2);
  font-size: 0.75rem;
}
.android-path-tag > span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.android-path-tag > button { display: inline-grid; place-items: center; padding: 0; border: 0; background: none; color: inherit; cursor: pointer; opacity: 0.75; }
.android-path-tag > button:hover { opacity: 1; color: var(--cd-danger-ink); }
.android-inline-link { padding: 0; border: 0; background: none; color: var(--cd-accent); font-size: 0.78rem; font-weight: 500; cursor: pointer; }
.android-inline-link:hover { text-decoration: underline; }

.android-list { display: grid; margin: 0; padding: 0; list-style: none; }
.android-row {
  display: grid;
  grid-template-columns: 16px minmax(0, 1fr) auto;
  align-items: center;
  gap: 10px;
  min-height: 46px;
  padding: 5px 6px;
  margin-inline: -6px;
  border-radius: 6px;
  border-bottom: 1px solid var(--cd-border);
  transition: background 110ms ease;
}
.android-row:hover { background: var(--cd-surface-subtle); }
.android-row.is-selectable { cursor: pointer; }
.android-row.is-selected { background: color-mix(in srgb, var(--cd-accent-soft) 55%, transparent); }
.android-row.is-selected:hover { background: color-mix(in srgb, var(--cd-accent-soft) 72%, transparent); }
.android-row:last-child { border-bottom-color: transparent; }
.android-row > input { margin: 0; justify-self: center; }
.android-month { margin: 4px 0 0; padding: 3px 6px; background: var(--cd-surface-subtle); font-size: 0.78rem; font-weight: 650; color: var(--cd-ink-2); border-radius: 4px; }
.android-row-thumb { position: relative; display: grid; place-items: center; width: 38px; height: 38px; overflow: hidden; border-radius: 6px; flex: none; color: var(--cd-ink-3); background: var(--cd-surface-2); }
.android-row-thumb img { width: 100%; height: 100%; object-fit: cover; }
.android-row-thumb:is(button):not(:disabled):hover { outline: 1px solid var(--cd-accent); }
.android-row-thumb.is-audio { background: var(--cd-accent-soft); color: var(--cd-accent); border: 1px solid color-mix(in srgb, var(--cd-accent) 22%, transparent); }
.android-row-thumb.is-audio:not(:disabled):hover { background: var(--cd-accent); color: #fff; outline: none; }
.android-row-thumb.is-readonly { background: var(--cd-surface-subtle); border: 1px dashed var(--cd-border-strong); color: var(--cd-ink-3); font-size: 11px; font-weight: 600; cursor: default; }
.android-row-thumb.is-ext { background: var(--cd-surface-subtle); border: 1px solid var(--cd-border); color: var(--cd-ink-2); font-size: 10px; font-weight: 700; letter-spacing: 0.02em; font-family: "Cascadia Code", Consolas, monospace; cursor: default; }
.android-video-badge {
  position: absolute;
  right: 2px;
  bottom: 2px;
  width: 15px;
  height: 15px;
  border-radius: 999px;
  background: rgba(12, 18, 16, 0.72);
  color: #fff;
  display: grid;
  place-items: center;
}
.android-thumb-spinner {
  width: 14px;
  height: 14px;
  border: 2px solid color-mix(in srgb, var(--cd-accent) 25%, transparent);
  border-top-color: var(--cd-accent);
  border-radius: 999px;
  animation: android-spin 0.75s linear infinite;
}
@keyframes android-spin { to { transform: rotate(360deg); } }

.android-file-name { display: flex; align-items: center; gap: 7px; min-width: 0; }
.android-file-name > span { display: grid; min-width: 0; }
.android-name-with-badge { display: flex; align-items: center; gap: 5px; min-width: 0; }
.android-file-name strong, .android-file-link, .android-file-name small { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.android-file-link { min-width: 0; text-align: start; font-weight: 600; font-size: 0.86rem; }
.android-file-link:hover { color: var(--cd-accent); text-decoration: underline; }
.android-pill { flex: none; padding: 1px 6px; border-radius: 999px; font-size: 0.7rem; background: var(--cd-surface-2); color: var(--cd-ink-2); font-variant-numeric: tabular-nums; }
.android-pill-best { background: var(--cd-accent-soft); color: var(--cd-accent); font-weight: 650; }
.android-pill-warn { background: rgba(180, 83, 9, 0.14); color: var(--cd-warn-ink, #b45309); font-weight: 600; }
.android-pill-ro { background: var(--cd-surface-subtle); border: 1px solid var(--cd-border); color: var(--cd-ink-3); font-weight: 500; }
.android-subpath-btn { display: inline; padding: 0; border: 0; background: none; color: inherit; font: inherit; cursor: pointer; }
.android-subpath-btn:hover { color: var(--cd-accent); text-decoration: underline; }
.android-file-name small, .android-preview small { display: block; font-size: 0.76rem; color: var(--cd-ink-3); }
.android-file-size { white-space: nowrap; text-align: right; font-size: 0.83rem; font-variant-numeric: tabular-nums; }

.android-load-more { display: flex; justify-content: center; padding-top: 8px; }
.android-live-folders > div, .android-live-file { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; gap: 10px; padding-block: 5px; border-bottom: 1px solid var(--cd-border); }
.android-live-folders span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.android-browser h3 { margin: 0 0 5px; font-size: 0.84rem; font-weight: 650; }
.android-group { margin: 4px 0; }
.android-group-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-bottom: 2px; }
.android-group h3 { font-size: 0.88rem; font-weight: 650; margin: 0; }

.android-preview-meta { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; }
.android-preview-controls { display: inline-flex; align-items: center; gap: 6px; }
.android-preview-nav { display: inline-flex; align-items: center; gap: 2px; padding: 1px 3px; border: 1px solid var(--cd-border); border-radius: 6px; background: var(--cd-surface-subtle); font-size: 11.5px; color: var(--cd-ink-2); font-variant-numeric: tabular-nums; }
.android-preview-nav-btn { display: inline-grid; place-items: center; width: 22px; height: 22px; padding: 0; border: 0; border-radius: 4px; background: transparent; color: var(--cd-ink-2); }
.android-preview-nav-btn:hover:not(:disabled) { background: var(--cd-surface-2); color: var(--cd-ink); }
.android-preview-badge { color: var(--cd-accent) !important; font-weight: 500; }
.android-preview-stage { margin-top: 10px; display: flex; justify-content: center; max-height: 64vh; overflow: auto; border-radius: 8px; background: var(--cd-surface-subtle); }
.android-preview-stage img { display: block; object-fit: contain; max-width: 100%; max-height: 64vh; cursor: zoom-in; image-rendering: auto; }
.android-preview-stage.is-zoomed { justify-content: flex-start; align-items: flex-start; }
.android-preview-stage.is-zoomed img { max-width: none; max-height: none; cursor: zoom-out; }
.android-preview audio { width: 100%; margin-top: 14px; }

.android-archive-form { display: grid; gap: 14px; }
.android-archive-field { display: grid; gap: 6px; }
.android-archive-field label { font-size: 0.84rem; font-weight: 600; }
.android-archive-field small { color: var(--cd-ink-3); font-size: 0.77rem; line-height: 1.45; }
.android-archive-modes { display: grid; gap: 8px; }
.android-radio-card { display: flex; align-items: flex-start; gap: 10px; padding: 10px 12px; border: 1.5px solid var(--cd-border); border-radius: 10px; cursor: pointer; background: var(--cd-surface-subtle); }
.android-radio-card.is-active { border-color: var(--cd-accent); background: var(--cd-accent-soft); }
.android-radio-card input { margin-top: 3px; }
.android-radio-card strong { display: block; font-size: 0.85rem; }
.android-radio-card small { display: block; color: var(--cd-ink-2); font-size: 0.77rem; margin-top: 2px; }
.android-error { color: var(--cd-danger-ink); overflow-wrap: anywhere; }

@media (max-width: 870px) {
  .android-storage-inline { border-left: 0; padding-inline: 0; flex-basis: 100%; }
  .android-browser { grid-template-columns: minmax(0, 1fr); }
  .android-folders { border-right: 0; border-bottom: 1px solid var(--cd-border); border-radius: 9px 9px 0 0; }
  .android-files { border-radius: 0 0 9px 9px; }
  .android-folders-sticky { position: static; display: flex; flex-wrap: wrap; }
}
</style>
