<script setup lang="ts">
import { showPreview } from "../localPreview";
import { computed, nextTick, ref, watch } from "vue";
import Icon from './Icon.vue';
import ScanPulseCard from './ScanPulseCard.vue';
import TreeMapCanvas from "./TreeMapCanvas.vue";
import InlineCleanPanel from "./InlineCleanPanel.vue";
import VhdxCompactPanel from "./VhdxCompactPanel.vue";
import { driveSpaceLevel, formatBytes, formatSignedBytes } from "../format";
import { containsPath, normalizePath, relocationCandidates, summarizeStorageCategories } from "../scanInsights";
import { openPathMenu } from "../uiFeedback";
import type {
  CandidateMatch,
  DirNode,
  LargeFileEntry,
  PlanExecutionResult,
  ResolvedTheme,
  ScanProgress,
  ScanSnapshot,
  SnapshotDiff,
  VaultMode,
  VolumeInfo,
} from "../types";

type View = "dirs" | "large" | "change";
const INITIAL_DIRECTORY_ROWS = 10;
const DIRECTORY_EXPAND_STEP = 12;
const RESULT_BATCH_SIZE = 40;
const DIRECTORY_COLORS = [
  "#338bd4", "#149a88", "#c7a023", "#6f9c4b", "#529d9f",
  "#608ab5", "#9460c3", "#c36e39", "#6075c1", "#a05e92",
];
const props = defineProps<{
  locale: "zh" | "en";
  theme: ResolvedTheme;
  drive: string;
  volume: VolumeInfo | null;
  volumes: VolumeInfo[];
  defaultTrack: VaultMode;
  defaultCoolingHours: number;
  driveSnapshot: ScanSnapshot | null;
  snapshot: ScanSnapshot | null;
  diff: SnapshotDiff | null;
  initializing?: boolean;
  loading: boolean;
  scanning: boolean;
  scanningThisDrive?: boolean;
  elevatingThisDrive?: boolean;
  elevatingTarget?: string;
  cancellingScan?: boolean;
  scanProgress?: ScanProgress | null;
  scanElapsedMs?: number;
  folderScoped: boolean;
}>();
const path = defineModel<string>("path", { required: true });
const emit = defineEmits<{
  "clear-history": [];
  scan: [path: string];
  elevate: [path: string];
  "cancel-scan": [];
  "reset-scope": [];
  duplicates: [path: string];
  relocate: [node: DirNode];
  "clean-large-files": [files: Array<{ path: string; ondisk_bytes: number }>];
  "large-file-executed": [result: PlanExecutionResult];
  "open-recovery": [result: PlanExecutionResult];
  "refresh-overview": [];
}>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const view = defineModel<View>("view", { default: "dirs" });
const preset = ref("");
function matchesPreset(file: LargeFileEntry) {
  const path = file.path.replaceAll("\\", "/").toLowerCase();
  if (preset.value === "downloads") return path.includes("/downloads/") && /\.(exe|msi|msix|appx)$/.test(path);
  if (preset.value === "videos") return /\.(mp4|mkv|mov|avi|webm)$/.test(path) && !!file.modified_at &&
    Date.parse(file.modified_at) >= Date.now() - 30 * 86400000;
  if (preset.value === "chat") return /(wechat|xwechat|tencent files|dingtalk|feishu|nt_qq)/.test(path)
    && /\.(jpe?g|png|webp|gif)$/.test(path);
  return true;
}
watch(preset, () => { selectedLargePaths.value = new Set(); resetLimit(); });
const query = ref("");
const limit = ref(INITIAL_DIRECTORY_ROWS);
const userExpanded = ref(false);
const directoryScroll = ref<HTMLDivElement | null>(null);
const directoryPageSize = ref(INITIAL_DIRECTORY_ROWS);
const selectedLargePaths = ref<Set<string>>(new Set());
const expandedLargeAction = ref<{ path: string; mode: "clean" | "vhdx" } | null>(null);
const pendingPruneResult = ref<PlanExecutionResult | null>(null);

function flushPendingPrune() {
  if (pendingPruneResult.value) {
    const res = pendingPruneResult.value;
    pendingPruneResult.value = null;
    emit("large-file-executed", res);
  }
}

function closeLargeRowAction() {
  expandedLargeAction.value = null;
  flushPendingPrune();
}

function toggleLargeRowAction(file: LargeFileEntry, mode: "clean" | "vhdx") {
  if (expandedLargeAction.value?.path === file.path && expandedLargeAction.value.mode === mode) {
    closeLargeRowAction();
    return;
  }
  flushPendingPrune();
  expandedLargeAction.value = { path: file.path, mode };
}

function singleLargeFileCandidates(file: LargeFileEntry): CandidateMatch[] {
  return [
    {
      rule_id: "user.large_files",
      exclude_patterns: [],
      pack_id: "disk-analysis",
      name_en: "Selected Large File",
      name_zh: "已选大文件",
      tier: "L5",
      category: "unknown_large",
      action: "quarantine",
      rebuild_cost: "irreversible",
      matched_paths: [file.path],
      matched_path_sizes: [file.ondisk_bytes],
      eligible_bytes: file.ondisk_bytes,
      eligible_files: 1,
      min_age_minutes: null,
      min_age_days: null,
      need_admin: false,
      guard_eligible: false,
      opt_in_only: true,
      required_closed_processes: [],
      description_en: "User-selected large file moved via Recycle Bin or Quarantine Vault.",
      description_zh: "用户选择的大文件，经由安全隔离区或回收站处理。",
    },
  ];
}

function onInlineLargeExecuted(res: PlanExecutionResult) {
  emit("refresh-overview");
  if (!res.dry_run && res.total_moved_items > 0) {
    pendingPruneResult.value = res;
    const moved = new Set(res.details.filter((d) => d.moved_items > 0).map((d) => normalizePath(d.path)));
    const next = new Set(selectedLargePaths.value);
    for (const p of next) {
      if (moved.has(normalizePath(p))) next.delete(p);
    }
    selectedLargePaths.value = next;
  }
}

function onInlineLargeRestored() {
  pendingPruneResult.value = null;
  emit("refresh-overview");
}

watch([() => props.drive, view], () => {
  closeLargeRowAction();
});

function isVhdxFile(file: LargeFileEntry): boolean {
  return file.name.toLowerCase().endsWith(".vhdx");
}

function isProtectedLargeFile(file: LargeFileEntry): boolean {
  if (file.is_cloud_only || file.ondisk_bytes <= 0) return true;
  const norm = normalizePath(file.path);
  const name = file.name.toLowerCase();
  if (
    /^[a-z]:\\(?:windows(?:\.old)?|program files(?: \(x86\))?|windowsapps|system volume information|recovery|\$recycle\.bin|\.cleandiskvault)(?:\\|$)/.test(
      norm
    )
  ) {
    return true;
  }
  if (
    /\\(?:resources\\app|app\.asar|onedrive(?: - .*)?|wechat files\\[^\\]+\\msg|xwechat_files\\[^\\]+\\db_storage|wxwork\\[^\\]+\\data|tencent files\\[^\\]+\\nt_qq\\nt_db)(?:\\|$)/.test(
      norm
    )
  ) {
    return true;
  }
  return (
    name === "pagefile.sys" ||
    name === "hiberfil.sys" ||
    name === "swapfile.sys" ||
    name === "ntuser.dat" ||
    name === "usrclass.dat" ||
    name === "state.vscdb" ||
    name.endsWith(".pst") ||
    name.endsWith(".ost") ||
    name.endsWith(".vhd") ||
    name.endsWith(".vhdx")
  );
}

function toggleLargeFile(file: LargeFileEntry) {
  if (isProtectedLargeFile(file)) return;
  const next = new Set(selectedLargePaths.value);
  if (next.has(file.path)) next.delete(file.path);
  else next.add(file.path);
  selectedLargePaths.value = next;
}

function measureFitRows() {
  const scroller = directoryScroll.value;
  if (!scroller || view.value !== "dirs") return;
  const header = scroller.querySelector("thead");
  const scope = scroller.querySelector(".disk-directory-scope-row");
  const row = scroller.querySelector(".disk-directory-entry");
  if (!header || !row) return;
  const headerH = header.getBoundingClientRect().height + (scope?.getBoundingClientRect().height ?? 0);
  const rowH = row.getBoundingClientRect().height;
  if (rowH <= 0 || scroller.clientHeight <= headerH) return;
  const fit = Math.max(1, Math.floor((scroller.clientHeight - headerH - 2) / rowH));
  directoryPageSize.value = fit;
  if (!userExpanded.value && limit.value !== fit) {
    limit.value = fit;
  }
}

watch(
  directoryScroll,
  (scroller, _, onCleanup) => {
    if (!scroller) return;
    let rafId = 0;
    const schedule = () => {
      if (rafId) cancelAnimationFrame(rafId);
      rafId = requestAnimationFrame(() => {
        rafId = 0;
        measureFitRows();
      });
    };
    const resize = new ResizeObserver(schedule);
    resize.observe(scroller);
    schedule();
    onCleanup(() => {
      resize.disconnect();
      if (rafId) cancelAnimationFrame(rafId);
    });
  },
  { flush: "post" }
);
const sections: Array<{ id: View; zh: string; en: string }> = [
  { id: "dirs", zh: "目录", en: "Folders" },
  { id: "large", zh: "大文件", en: "Large files" },
  { id: "change", zh: "占用变化", en: "Changes" },
];
const chosenPath = computed(() =>
  (props.snapshot?.dirs ?? []).find((node) => normalizePath(node.path) === normalizePath(path.value))
);
const childrenByParent = computed(() => {
  const result = new Map<string, DirNode[]>();
  for (const node of props.snapshot?.dirs ?? []) {
    if (!node.parent_path) continue;
    const parent = normalizePath(node.parent_path);
    const entries = result.get(parent);
    if (entries) entries.push(node);
    else result.set(parent, [node]);
  }
  return result;
});
const currentNodes = computed(() =>
  [...(childrenByParent.value.get(normalizePath(path.value)) ?? [])].sort(
    (a, b) => sizeOf(b) - sizeOf(a)
  )
);
const totalCurrentBytes = computed(() =>
  currentNodes.value.reduce((sum, node) => sum + (node.access_denied ? 0 : sizeOf(node)), 0)
);
const directoryColors = computed(
  () =>
    new Map(
      currentNodes.value.map((node, index) => [
        node.path,
        DIRECTORY_COLORS[index % DIRECTORY_COLORS.length],
      ])
    )
);
const term = computed(() => query.value.trim().toLowerCase());
const visibleNodes = computed(() =>
  currentNodes.value.filter((node) => matches(node.name, node.path))
);
const files = computed(() =>
  (props.snapshot?.top_large_files ?? []).filter((file) => matches(file.path) && matchesPreset(file))
);
const selectedLargeFiles = computed(() =>
  (props.snapshot?.top_large_files ?? []).filter(
    (file) => selectedLargePaths.value.has(file.path) && !isProtectedLargeFile(file)
  )
);
const selectedLargeBytes = computed(() =>
  selectedLargeFiles.value.reduce((sum, file) => sum + file.ondisk_bytes, 0)
);
const changes = computed(() =>
  [...(props.diff?.top_growers ?? []), ...(props.diff?.top_shrinkers ?? [])].filter((change) =>
    matches(change.path)
  )
);
const growthHotspots = computed(() =>
  (props.diff?.top_growers ?? [])
    .filter((item) => item.delta_bytes >= 100 * 1024 * 1024)
    .slice(0, 3)
    .map((item) => {
      const clean = item.path.replace(/[\\/]+$/, "");
      const parts = clean.split("\\").filter(Boolean);
      const label = parts.length >= 2 ? parts.slice(-2).join("\\") : clean;
      return { ...item, label };
    })
);
const visibleCount = computed(() => {
  switch (view.value) {
    case "dirs":
      return visibleNodes.value.length;
    case "large":
      return files.value.length;
    case "change":
      return changes.value.length;
  }
});
const relocatable = computed(
  () => new Set(relocationCandidates(props.driveSnapshot).map((node) => node.path))
);
const scanPercent = computed<number | null>(() => {
  const used = props.volume?.used_bytes ?? 0;
  const scanned = props.scanProgress?.ondisk_bytes ?? 0;
  if (used <= 0 || scanned <= 0) return null;
  return Math.min(96, Math.max(4, Math.round((scanned / used) * 100)));
});
const scanStageIndex = computed(() => {
  const p = props.scanProgress;
  if (!p || p.scanned_dirs === 0) return 0;
  const pct = scanPercent.value ?? 20;
  if (pct < 75) return 1;
  if (pct < 92) return 2;
  return 3;
});
const scanSteps = [
  { id: "init", zh: "初始化", en: "Init" },
  { id: "walk", zh: "遍历目录", en: "Walk" },
  { id: "stat", zh: "统计占用", en: "Aggregate" },
  { id: "save", zh: "写入快照", en: "Save" },
];
const elevatedSteps = [
  { id: "uac", zh: "等待授权", en: "UAC" },
  { id: "walk", zh: "深度遍历", en: "Deep walk" },
  { id: "stat", zh: "统计占用", en: "Aggregate" },
  { id: "save", zh: "更新视图", en: "Update" },
];
const elevatedStageIndex = computed(() => {
  return props.scanProgress ? scanStageIndex.value : 0;
});
const activeElevateLabel = computed(() => {
  const target = (props.elevatingTarget || props.drive).trim();
  const clean = target.replace(/[\\/]+$/, "");
  if (clean.length === 2 && clean[1] === ":") return clean;
  const idx = Math.max(clean.lastIndexOf("\\"), clean.lastIndexOf("/"));
  return idx >= 0 ? clean.slice(idx + 1) : clean;
});
const scanRateText = computed(() => {
  const p = props.scanProgress;
  const sec = (p?.elapsed_ms ?? props.scanElapsedMs ?? 0) / 1000;
  if (!p || sec < 0.3 || p.scanned_files === 0) return "";
  const rate = Math.round(p.scanned_files / sec);
  return rate >= 1000 ? `${(rate / 1000).toFixed(1)}k/s` : `${rate}/s`;
});
const usage = computed(() => {
  if (!props.volume?.total_bytes) return 0;
  return Math.max(0, Math.min(100, (props.volume.used_bytes / props.volume.total_bytes) * 100));
});
const crumbs = computed(() => {
  const root = props.snapshot?.root_path ?? props.drive;
  const parts = path.value.replace(/[\\/]+$/, "").split("\\").filter(Boolean);
  let itemPath = "";
  return parts
    .map((label, i) => {
      itemPath = i === 0 ? label + "\\" : itemPath.replace(/\\$/, "") + "\\" + label;
      return { label, path: itemPath };
    })
    .filter((item) => containsPath(root, item.path));
});
const showBreadcrumbBar = computed(
  () => props.folderScoped || (view.value === "dirs" && crumbs.value.length > 1)
);
const topCategories = computed(() => {
  if (
    props.folderScoped ||
    normalizePath(path.value) !== normalizePath(props.drive) ||
    !props.driveSnapshot
  ) {
    return [];
  }
  return summarizeStorageCategories(props.driveSnapshot);
});

function sizeOf(node: DirNode) {
  return node.ondisk_bytes;
}
function sharePercent(node: DirNode) {
  if (node.access_denied || totalCurrentBytes.value <= 0) return 0;
  return Math.max(0, Math.min(100, (sizeOf(node) / totalCurrentBytes.value) * 100));
}
function matches(...values: string[]) {
  return !term.value || values.some((value) => value.toLowerCase().includes(term.value));
}
function enter(node: DirNode) {
  if (!node.access_denied && !node.is_reparse_point) path.value = node.path;
}
function locate(target: string) {
  if (!containsPath(props.snapshot?.root_path ?? props.drive, target)) return;
  let folder = target;
  while (folder && !childrenByParent.value.has(normalizePath(folder))) {
    const pos = folder.lastIndexOf("\\");
    if (pos < 0) return;
    folder = folder.slice(0, pos);
  }
  if (folder && containsPath(props.snapshot?.root_path ?? props.drive, folder)) {
    path.value = folder.length === 2 ? folder + "\\" : folder;
    view.value = "dirs";
  }
}
function formatShortDayTime(iso: string) {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso.slice(5, 16).replace("T", " ");
  return date.toLocaleString(props.locale === "zh" ? "zh-CN" : "en", {
    month: "numeric",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}
const replacementHint = computed(() =>
  t("文件名含异常字符", "Invalid char in name")
);
function resetLimit() {
  userExpanded.value = false;
  limit.value = view.value === "dirs" ? directoryPageSize.value : RESULT_BATCH_SIZE;
  if (directoryScroll.value) directoryScroll.value.scrollTop = 0;
  if (view.value === "dirs") void nextTick(measureFitRows);
}
function collapseRows() {
  userExpanded.value = false;
  limit.value = directoryPageSize.value;
  if (directoryScroll.value) directoryScroll.value.scrollTop = 0;
  void nextTick(measureFitRows);
}
async function showMore() {
  const previousLimit = limit.value;
  if (view.value === "dirs") userExpanded.value = true;
  limit.value += view.value === "dirs" ? DIRECTORY_EXPAND_STEP : RESULT_BATCH_SIZE;
  if (view.value !== "dirs") return;
  await nextTick();
  const scroller = directoryScroll.value;
  const firstNewRow = scroller?.querySelectorAll(".disk-directory-entry").item(previousLimit);
  if (!scroller || !firstNewRow) return;
  const overflow =
    firstNewRow.getBoundingClientRect().bottom - scroller.getBoundingClientRect().bottom;
  if (overflow > 0) scroller.scrollTop += overflow;
}
watch(
  [() => visibleNodes.value.length, showBreadcrumbBar, () => props.snapshot?.id],
  () => {
    if (view.value === "dirs" && !userExpanded.value) {
      void nextTick(measureFitRows);
    }
  },
  { flush: "post" }
);
watch([view, path], () => {
  query.value = "";
  selectedLargePaths.value = new Set();
  resetLimit();
});
watch(query, resetLimit);
watch(
  () => props.drive,
  () => {
    view.value = "dirs";
    preset.value = "";
    query.value = "";
    selectedLargePaths.value = new Set();
    resetLimit();
  }
);
watch(
  () => props.snapshot?.top_large_files,
  (list) => {
    const valid = new Set((list ?? []).map((f) => f.path));
    const pruned = new Set([...selectedLargePaths.value].filter((p) => valid.has(p)));
    if (pruned.size !== selectedLargePaths.value.size) {
      selectedLargePaths.value = pruned;
    }
  }
);
watch(
  () => props.snapshot?.id,
  () => {
    if (props.folderScoped) view.value = "dirs";
  }
);
</script>

<template>
  <div class="disk-fit-shell">
    <section v-if="volume" class="disk-capacity" :data-level="driveSpaceLevel(volume)" :data-low="volume.free_percent < 12"
      :aria-label="t('磁盘容量', 'Drive capacity')">
      <div class="disk-capacity-top">
        <div class="disk-cap-primary">
          <div class="disk-figure">
            <strong>{{ formatBytes(volume.free_bytes) }}</strong>
            <span>{{ t("可用", "free") }}</span>
          </div>
        </div>
        <div class="disk-cap-usage">
          <div class="disk-cap-meta">
            <span class="disk-usage-inline">
              {{ t("已用", "Used") }} <strong>{{ formatBytes(volume.used_bytes) }}</strong>{{ " " }}<span class="cd-muted">/ {{ formatBytes(volume.total_bytes) }}</span>
            </span>
            <span class="disk-cap-pct cd-number">{{ Math.round(usage) }}%</span>
          </div>
          <div
            class="disk-capacity-track"
            role="meter"
            :aria-label="t('磁盘使用率', 'Disk used')"
            :aria-valuenow="Math.round(usage)"
            aria-valuemin="0"
            aria-valuemax="100"
            :aria-valuetext="Math.round(usage) + '%'"
          >
            <span :style="{ width: usage + '%' }" />
          </div>
        </div>
        <dl v-if="driveSnapshot" class="disk-scan-facts disk-scan-last">
          <div>
            <dt>{{ t("上次扫描", "Last scan") }}</dt>
            <dd>{{ formatShortDayTime(driveSnapshot.scanned_at) }} · {{ (driveSnapshot.duration_ms / 1000).toFixed(1) }}s</dd>
          </div>
        </dl>
      </div>

      <div v-if="driveSnapshot" class="disk-scan-summary">
        <dl class="disk-scan-facts">
          <div v-if="volume.filesystem">
            <dt class="sr-only">{{ t("文件系统", "File system") }}</dt>
            <dd>{{ volume.filesystem }}</dd>
          </div>
          <div>
            <dt>{{ t("已扫描", "Scanned") }}</dt>
            <dd>{{ formatBytes(driveSnapshot.accounting.measured_ondisk_bytes) }}</dd>
          </div>
          <div>
            <dt>{{ t("文件数", "Files") }}</dt>
            <dd>{{ driveSnapshot.total_files.toLocaleString() }}</dd>
          </div>
          <div v-if="driveSnapshot.accounting.cloud_only_apparent_bytes > 0">
            <dt>{{ t("仅云端", "Cloud") }}</dt>
            <dd>{{ formatBytes(driveSnapshot.accounting.cloud_only_apparent_bytes) }}</dd>
          </div>
        </dl>
        <button
          v-if="driveSnapshot.accounting.elevatable_denied_dirs"
          type="button"
          class="disk-denied-pill"
          :disabled="scanning"
          :title="t('管理员深度扫描', 'Admin deep scan')"
          @click="emit('elevate', drive)"
        >
          <Icon name="lock" :size="11" />
          <span>
            {{
              t(
                `${driveSnapshot.accounting.elevatable_denied_dirs} 个受限`,
                `${driveSnapshot.accounting.elevatable_denied_dirs} restricted`
              )
            }}
          </span>
        </button>
      </div>
    </section>
    <section
      v-else-if="initializing"
      class="disk-capacity"
      aria-hidden="true"
    >
      <div class="disk-capacity-top">
        <div class="disk-cap-primary">
          <div class="cd-skeleton-wave h-7 w-28" />
        </div>
        <div class="disk-cap-usage space-y-2">
          <div class="cd-skeleton-wave h-3 w-44" />
          <div class="cd-skeleton-wave h-2 w-full rounded-full" />
        </div>
      </div>
    </section>

    <div v-if="scanningThisDrive" :class="snapshot ? 'disk-scan-results-wrap' : 'disk-scan-empty-wrap'">
      <ScanPulseCard
        class="disk-scan-hero"
        :title="cancellingScan
          ? t('正在取消扫描', 'Cancelling scan')
          : elevatingThisDrive
            ? t(`深度扫描 ${activeElevateLabel}`, `Deep scan ${activeElevateLabel}`)
            : t(`扫描 ${drive.replace('\\', '')}`, `Scanning ${drive.replace('\\', '')}`)"
        :detail="scanProgress?.current_path || (elevatingThisDrive ? t('等待管理员授权', 'Awaiting administrator approval') : t('正在准备目录', 'Preparing folders'))"
        :elapsed-ms="scanProgress?.elapsed_ms ?? scanElapsedMs"
        :percent="cancellingScan || (elevatingThisDrive && !scanProgress) ? null : scanPercent"
        :icon="elevatingThisDrive ? 'shield' : 'search'"
      >
        <ol class="cd-stepper">
          <li
            v-for="(step, idx) in (elevatingThisDrive ? elevatedSteps : scanSteps)"
            :key="step.id"
            :data-state="
              idx < (elevatingThisDrive ? elevatedStageIndex : scanStageIndex)
                ? 'done'
                : idx === (elevatingThisDrive ? elevatedStageIndex : scanStageIndex)
                  ? 'active'
                  : 'todo'
            "
          >
            <span class="cd-step-dot">
              <Icon v-if="idx < (elevatingThisDrive ? elevatedStageIndex : scanStageIndex)" name="check" :size="10" />
              <span v-else>{{ idx + 1 }}</span>
            </span>
            <span>{{ t(step.zh, step.en) }}</span>
          </li>
        </ol>

        <div v-if="!elevatingThisDrive || scanProgress" class="cd-work-stats cd-code">
          <span>
            {{ t("文件", "Files") }}
            <strong>{{ (scanProgress?.scanned_files ?? 0).toLocaleString() }}</strong>
          </span>
          <span>
            {{ t("目录", "Dirs") }}
            <strong>{{ (scanProgress?.scanned_dirs ?? 0).toLocaleString() }}</strong>
          </span>
          <span>
            {{ t("实占", "On-disk") }}
            <strong>{{ formatBytes(scanProgress?.ondisk_bytes ?? 0) }}</strong>
          </span>
          <span v-if="scanRateText">
            {{ t("速率", "Rate") }}
            <strong>{{ scanRateText }}</strong>
          </span>
        </div>
      </ScanPulseCard>
    </div>
    <section v-if="scanningThisDrive && (scanProgress?.preview?.folders.length || scanProgress?.preview?.files.length)"
      class="disk-live-panel" :aria-label="t('扫描结果预览', 'Live scan results')">
      <div v-for="group in [
        { title: t('已扫描目录', 'Scanned folders'), rows: scanProgress?.preview?.folders ?? [] },
        { title: t('已发现大文件', 'Large files found'), rows: scanProgress?.preview?.files ?? [] },
      ].filter((group) => group.rows.length)" :key="group.title">
        <h3>{{ group.title }}</h3>
        <div v-for="row in group.rows.slice(0, 8)" :key="row.path" class="disk-live-row">
          <span :title="row.path">{{ row.path }}</span><strong>{{ formatBytes(row.bytes) }}</strong>
        </div>
      </div>
    </section>
    <div v-if="!scanningThisDrive && (loading || (initializing && !volume)) && !snapshot" class="cd-empty disk-empty-fit" role="status">
      <div class="cd-work-dots" aria-hidden="true"><span /><span /><span /></div>
      <span>{{
        initializing && !volume
          ? t("正在读取本地磁盘信息…", "Detecting local drives…")
          : t("正在读取扫描记录…", "Loading scan history…")
      }}</span>
    </div>
    <div v-else-if="!scanningThisDrive && !snapshot" class="cd-empty disk-empty-fit">
      <Icon name="layers" :size="24" />
      <div>
        <h2>{{ t("暂无扫描记录", "No scan yet") }}</h2>
        <p>{{ t("只读查看此盘最大的目录和文件。", "Inspect the largest folders and files on this drive.") }}</p>
        <div class="cd-control-row mt-3">
          <button type="button" class="cd-button cd-button-primary" :disabled="scanning || !volume" @click="emit('scan', drive)">
            {{ t("开始扫描", "Scan") }}
          </button>
        </div>
      </div>
    </div>

    <section v-if="snapshot" class="disk-explorer">
      <div class="cd-control-row disk-result-bar">
        <nav class="cd-tabs" :aria-label="t('扫描结果', 'Scan results')">
          <button
            v-for="section in sections"
            :key="section.id"
            :aria-pressed="view === section.id"
            @click="view = section.id"
          >
            {{ t(section.zh, section.en) }}
          </button>
        </nav>
        <div class="cd-control-row disk-toolbar-end">
          <button
            v-if="view === 'dirs' && chosenPath && relocatable.has(chosenPath.path)"
            class="cd-button cd-button-outline cd-button-sm"
            @click="emit('relocate', chosenPath)"
          >
            <Icon name="move" :size="13" />{{ t("迁移", "Migrate") }}
          </button>
          <button
            v-if="view === 'dirs' && crumbs.length > 1"
            class="cd-button cd-button-outline cd-button-sm"
            @click="emit('duplicates', path)"
          >
            <Icon name="copy" :size="13" />{{ t("目录查重", "Find duplicates") }}
          </button>
          <button
            v-if="view === 'large' && selectedLargeFiles.length"
            type="button"
            class="cd-button cd-button-primary cd-button-sm"
            @click="emit('clean-large-files', selectedLargeFiles)"
          >
            <Icon name="broom" :size="13" />
            {{ t("清理所选", "Clean") }} ({{ selectedLargeFiles.length }} · {{ formatBytes(selectedLargeBytes) }})
          </button>
          <select v-if="view === 'large'" :value="preset" class="cd-button cd-button-outline cd-button-sm" :aria-label="t('大文件筛选', 'Large file filters')" @change="preset = ($event.target as HTMLSelectElement).value as typeof preset">
            <option value="">{{ t("全部大文件", "All large files") }}</option>
            <option value="downloads">{{ t("下载的安装包", "Downloaded installers") }}</option>
            <option value="videos">{{ t("近 30 天视频", "Videos · 30 days") }}</option>
            <option value="chat">{{ t("聊天图片", "Chat images") }}</option>
          </select>
          <button v-if="view === 'change'" class="cd-button cd-button-quiet cd-button-xs" :disabled="scanning" @click="emit('clear-history')">
            {{ t("清除分析历史", "Clear analysis history") }}
          </button>
          <label class="cd-search cd-search-sm">
            <Icon name="search" :size="14" />
            <input
              v-model="query"
              type="search"
              :aria-label="t('筛选扫描结果', 'Filter scan results')"
              :placeholder="t('筛选结果', 'Filter')"
            />
          </label>
        </div>
      </div>

      <!-- Breadcrumb / Folder-scope strip: only rendered when drilled down or folder-scoped -->
      <div v-if="showBreadcrumbBar" class="disk-location-bar">
        <nav class="disk-crumbs" :aria-label="t('目录路径', 'Folder path')">
          <template v-for="(item, index) in crumbs" :key="item.path">
            <Icon v-if="index" name="chevron-right" :size="11" />
            <button
              :aria-current="index === crumbs.length - 1 ? 'location' : undefined"
              :title="item.path"
              @click="path = item.path"
              @contextmenu="openPathMenu($event, item.path)"
            >
              {{ item.label }}
            </button>
          </template>
        </nav>
        <button
          v-if="folderScoped"
          class="cd-button cd-button-quiet cd-button-xs"
          @click="emit('reset-scope')"
        >
          {{ t("返回整盘", "Back to drive") }}
        </button>
      </div>

      <!-- Recent Snapshot Growth Hotspots Strip -->
      <div v-if="view === 'dirs' && growthHotspots.length" class="disk-growth-strip">
        <span class="cd-muted shrink-0">{{ t("近期增长", "Growing") }}</span>
        <button
          v-for="item in growthHotspots"
          :key="item.path"
          type="button"
          class="disk-growth-pill"
          :title="item.path"
          @click="locate(item.path)"
        >
          <span class="truncate">{{ item.label }}</span>
          <strong class="cd-code">{{ formatSignedBytes(item.delta_bytes) }}</strong>
        </button>
      </div>

      <template v-if="view === 'dirs'">
        <div v-if="visibleNodes.length" class="disk-result-grid">
          <div class="disk-table-card disk-directory-card">
            <div
              id="disk-directory-list"
              ref="directoryScroll"
              class="disk-result-table"
              :class="{ 'is-fitted': !userExpanded }"
              :tabindex="userExpanded ? 0 : undefined"
              :aria-label="t('目录列表', 'Folder list')"
            >
              <table class="cd-data-table cd-data-table-compact">
                <thead>
                  <tr>
                    <th>{{ t("目录", "Folder") }}</th>
                    <th class="cd-number">{{ t("大小", "Size") }}</th>
                    <th class="cd-number disk-share-col">{{ t("占比", "Share") }}</th>
                  </tr>
                </thead>
                <tbody>
                  <tr class="disk-directory-scope-row" @contextmenu="openPathMenu($event, path)">
                    <td>
                      <div class="disk-folder-cell" :title="path">
                        <Icon name="folder" :size="17" />
                        <span class="truncate">{{ path }}</span>
                      </div>
                    </td>
                    <td class="cd-number">{{ formatBytes(totalCurrentBytes) }}</td>
                    <td class="cd-number disk-share-col">{{ totalCurrentBytes > 0 ? "100.0%" : "—" }}</td>
                  </tr>
                  <tr
                    v-for="node in visibleNodes.slice(0, limit)"
                    :key="node.path"
                    class="disk-directory-entry"
                    @contextmenu="
                      openPathMenu(
                        $event,
                        node.path,
                        node.reparse_target
                          ? {
                              secondaryPath: node.reparse_target,
                              secondaryLabelZh: '目标位置',
                              secondaryLabelEn: 'Target location',
                            }
                          : undefined
                      )
                    "
                  >
                    <td>
                      <div class="disk-folder-cell">
                        <Icon
                          v-if="node.access_denied || node.is_reparse_point"
                          :name="node.access_denied ? 'lock' : 'link'"
                          :size="15"
                        />
                        <button
                          v-if="!node.access_denied && !node.is_reparse_point"
                          class="cd-table-link disk-folder-link"
                          :title="
                            node.name.includes('\uFFFD')
                              ? node.path + '\n' + replacementHint
                              : node.path
                          "
                          @click="enter(node)"
                        >
                          <Icon name="chevron-right" :size="13" />
                          <Icon name="folder" :size="17" :style="{ color: directoryColors.get(node.path) }" />
                          <span class="truncate">{{ node.name }}</span>
                        </button>
                        <span v-else class="truncate" :title="node.reparse_target ?? node.path">
                          {{ node.name }}
                        </span>
                        <span
                          v-if="node.name.includes('\uFFFD')"
                          class="disk-name-warning"
                          :title="replacementHint"
                        >
                          <Icon name="alert" :size="13" />
                          <span class="sr-only">{{ replacementHint }}</span>
                        </span>
                        <button
                          v-if="node.access_denied && node.can_elevate"
                          class="cd-button cd-button-quiet cd-button-xs"
                          :disabled="scanning"
                          :title="t('管理员深度扫描', 'Admin deep scan')"
                          @click="emit('elevate', node.path)"
                        >
                          {{ t("深度扫描", "Deep scan") }}
                        </button>
                      </div>
                    </td>
                    <td class="cd-number">
                      {{ node.access_denied ? "—" : formatBytes(sizeOf(node)) }}
                    </td>
                    <td class="cd-number disk-share-col cd-muted">
                      {{ node.access_denied ? "—" : sharePercent(node) < 0.1 ? "<0.1%" : sharePercent(node).toFixed(1) + "%" }}
                    </td>
                  </tr>
                </tbody>
              </table>
            </div>
            <div v-if="visibleCount > limit || userExpanded" class="disk-table-footer">
              <button
                v-if="visibleCount > limit"
                type="button"
                class="disk-more-link"
                aria-controls="disk-directory-list"
                @click="showMore"
              >
                {{ t("加载更多", "Show more") }} · {{ Math.min(limit, visibleCount) }}/{{ visibleCount }}
              </button>
              <button
                v-if="userExpanded"
                type="button"
                class="disk-more-link disk-collapse-link"
                aria-controls="disk-directory-list"
                @click="collapseRows"
              >
                {{ t("收起", "Collapse") }}
              </button>
            </div>
          </div>
          <div class="disk-map">
            <div class="disk-map-heading">
              <h2>{{ t("空间分布", "Space map") }}</h2>
            </div>
            <TreeMapCanvas
              class="disk-map-chart"
              :nodes="visibleNodes"
              :colors="directoryColors"
              :scope-bytes="totalCurrentBytes"
              :theme="theme"
              :locale="locale"
              @select="enter"
            />
            <ul v-if="topCategories.length" class="disk-categories">
              <li v-for="item in topCategories" :key="item.id">
                <span class="truncate">{{ locale === "zh" ? item.labelZh : item.labelEn }}</span>
                <strong>{{ formatBytes(item.ondisk_bytes) }}</strong>
              </li>
            </ul>
          </div>
        </div>
        <div v-else class="cd-empty disk-empty-fit">
          <span>
            {{
              term
                ? t("无匹配目录", "No matching folders")
                : t("无下级目录", "No subfolders")
            }}
          </span>
          <button
            v-if="
              !term &&
              chosenPath?.dir_count &&
              !chosenPath.access_denied &&
              normalizePath(path) !== normalizePath(snapshot.root_path)
            "
            class="cd-button cd-button-outline cd-button-sm"
            :disabled="scanning"
            @click="emit('scan', path)"
          >
            {{ t("扫描目录", "Scan folder") }}
          </button>
        </div>
      </template>

      <!-- Large Files / Changes -->
      <div
        v-else-if="
          (view === 'large' && files.length) ||
          (view === 'change' && diff)
        "
        class="disk-table-card flex-1 min-h-0"
      >
        <div v-if="view === 'change' && diff" class="disk-diff-banner">
          <span class="cd-muted">
            {{ t("对比快照", "Compared") }}
            <span class="cd-code">{{ formatShortDayTime(diff.base_scanned_at) }}</span>
            →
            <span class="cd-code">{{ formatShortDayTime(diff.current_scanned_at) }}</span>
          </span>
          <span class="disk-diff-summary cd-code">
            <small v-if="diff.inaccessible_dirs">{{ t("两次扫描未读目录合计", "Unread directories across scans") }} {{ diff.inaccessible_dirs }} · </small>
            <small v-if="diff.unattributed_bytes">{{ t("未列明", "Unlisted") }} {{ formatSignedBytes(diff.unattributed_bytes) }} · </small>
            {{ t("净变化", "Net") }}
            <strong :data-size-increase="diff.measured_ondisk_delta_bytes > 0">
              {{ formatSignedBytes(diff.measured_ondisk_delta_bytes) }}
            </strong>
          </span>
        </div>
        <p v-if="view === 'change' && !changes.length" class="cd-muted">
          {{ t("没有可列出的目录变化。", "No directory changes to list.") }}
        </p>
        <div v-else class="disk-result-table">
          <table v-if="view === 'large'" class="cd-data-table cd-data-table-compact disk-large-files">
            <colgroup>
              <col style="width: 30px" />
              <col />
              <col class="disk-file-size-col" />
              <col style="width: 84px" />
            </colgroup>
            <thead>
              <tr>
                <th><span class="sr-only">{{ t("选择", "Select") }}</span></th>
                <th>{{ t("文件", "File") }}</th>
                <th class="cd-number">{{ t("实际占用", "On-disk") }}</th>
                <th class="disk-action-col">{{ t("操作", "Action") }}</th>
              </tr>
            </thead>
            <tbody>
              <template
                v-for="file in files.slice(0, limit)"
                :key="file.path"
              >
                <tr
                  tabindex="0" @keydown="$event.key === ' ' && $event.target === $event.currentTarget && ($event.preventDefault(), !file.is_cloud_only && showPreview(files.filter(f => !f.is_cloud_only), file.path))"
                  :class="{ 'is-row-expanded': expandedLargeAction?.path === file.path }"
                  @contextmenu="
                    openPathMenu($event, file.path, {
                      extra: [
                        {
                          id: 'locate',
                          labelZh: '目录定位',
                          labelEn: 'Locate in folders',
                          icon: 'search',
                          run: () => locate(file.path),
                        },
                        ...(!isProtectedLargeFile(file)
                          ? [
                              {
                                id: 'clean-file',
                                labelZh: '安全清理',
                                labelEn: 'Safe clean',
                                icon: 'broom' as const,
                                run: () => toggleLargeRowAction(file, 'clean'),
                              },
                            ]
                          : []),
                      ],
                    })
                  "
                >
                  <td>
                    <input
                      v-if="!isProtectedLargeFile(file)"
                      type="checkbox"
                      :checked="selectedLargePaths.has(file.path)"
                      :aria-label="t(`选择 ${file.name}`, `Select ${file.name}`)"
                      @change="toggleLargeFile(file)"
                    />
                    <span
                      v-else
                      class="cd-muted inline-flex"
                      :title="file.is_cloud_only ? t('云端占位文件', 'Cloud placeholder') : t('系统受保护文件', 'System-protected file')"
                    >
                      <Icon :name="file.is_cloud_only ? 'cloud' : 'lock'" :size="13" />
                    </span>
                  </td>
                  <td>
                    <button
                      class="cd-table-link disk-file-name"
                      :title="file.path"
                      @click="locate(file.path)"
                    >
                      {{ file.name }}
                    </button>
                    <button v-if="!file.is_cloud_only" class="cd-button cd-button-quiet cd-button-xs"
                      @click="showPreview(files.filter(f => !f.is_cloud_only), file.path)">{{ t("预览", "Preview") }}</button>
                    <small class="cd-path truncate" :title="file.path">{{ file.path }}</small>
                  </td>
                  <td class="cd-number">{{ formatBytes(file.ondisk_bytes) }}</td>
                  <td class="disk-action-cell whitespace-nowrap">
                    <button
                      v-if="isVhdxFile(file)"
                      type="button"
                      class="cd-button cd-button-outline cd-button-xs"
                      :aria-expanded="expandedLargeAction?.path === file.path && expandedLargeAction.mode === 'vhdx'"
                      @click="toggleLargeRowAction(file, 'vhdx')"
                    >
                      {{ t("压缩", "Compact") }}
                    </button>
                    <button
                      v-else-if="!isProtectedLargeFile(file)"
                      type="button"
                      class="cd-button cd-button-quiet cd-button-xs"
                      :aria-expanded="expandedLargeAction?.path === file.path && expandedLargeAction.mode === 'clean'"
                      @click="toggleLargeRowAction(file, 'clean')"
                    >
                      {{ t("清理", "Clean") }}
                    </button>
                    <span v-else class="disk-locked-label">
                      {{ file.is_cloud_only ? t("云端", "Cloud") : t("锁定", "Locked") }}
                    </span>
                  </td>
                </tr>
                <tr
                  v-if="expandedLargeAction?.path === file.path"
                  class="disk-inline-expand-row"
                >
                  <td colspan="4">
                    <div v-if="expandedLargeAction.mode === 'vhdx'" class="cd-inline-expand-card">
                      <VhdxCompactPanel
                        :locale="locale"
                        inline
                        :open="true"
                        :target-path="file.path"
                        :target-bytes="file.ondisk_bytes"
                        :refresh-after-run="() => emit('refresh-overview')"
                        @close="closeLargeRowAction"
                      />
                    </div>
                    <InlineCleanPanel
                      v-else
                      :candidates="singleLargeFileCandidates(file)"
                      :volumes="volumes"
                      :locale="locale"
                      :default-track="defaultTrack"
                      :default-cooling-hours="defaultCoolingHours"
                      compact-paths
                      @close="closeLargeRowAction"
                      @executed="onInlineLargeExecuted"
                      @restored="onInlineLargeRestored"
                      @open-recovery="closeLargeRowAction(); emit('open-recovery', $event)"
                    />
                  </td>
                </tr>
              </template>
            </tbody>
          </table>

          <table v-else class="cd-data-table cd-data-table-compact">
            <thead>
              <tr>
                <th>{{ t("目录", "Folder") }}</th>
                <th class="cd-number">{{ t("占用变化", "Size change") }}</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="change in changes.slice(0, limit)"
                :key="change.path"
                @contextmenu="
                  openPathMenu($event, change.path, {
                    extra: [
                      {
                        id: 'locate',
                        labelZh: '目录定位',
                        labelEn: 'Locate in folders',
                        icon: 'search',
                        run: () => locate(change.path),
                      },
                    ],
                  })
                "
              >
                <td>
                  <button class="cd-table-link break-all" @click="locate(change.path)">
                    {{ change.path }}
                  </button>
                </td>
                <td class="cd-number" :data-size-increase="change.delta_bytes > 0">
                  {{ formatSignedBytes(change.delta_bytes) }}
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <div v-if="visibleCount > limit" class="disk-table-footer">
          <button type="button" class="disk-more-link" @click="showMore">
            {{ t("显示更多", "Show more") }} · {{ limit }}/{{ visibleCount }}
          </button>
        </div>
      </div>

      <div v-else class="cd-empty disk-empty-fit">
        {{
          view === "change" && !diff
            ? t("已建立基线。同盘、同范围和相同权限再次扫描后可对比。", "Baseline only. Rescan the same scope and drive with the same permissions.")
            : view === "change" && diff
              ? t(
                  `对比 ${formatShortDayTime(diff.base_scanned_at)} → ${formatShortDayTime(diff.current_scanned_at)}，无 ≥1 MB 目录变化`,
                  `No folder changes ≥1 MB (${formatShortDayTime(diff.base_scanned_at)} → ${formatShortDayTime(diff.current_scanned_at)})`
                )
              : t("无匹配结果", "No results")
        }}
      </div>
    </section>
  </div>
</template>
