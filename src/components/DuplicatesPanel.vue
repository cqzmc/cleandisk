<script setup lang="ts">
import { showPreview } from "../localPreview";
import { checkedCleanup } from "../checkedCleanup";
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { containsPath, normalizePath } from "../scanInsights";
import { formatBytes } from "../format";
import { openPathMenu, pushToast, requestConfirm } from "../uiFeedback";
import {
  fileExtensionLabel,
  setDuplicatesAiState,
  toMiB,
  type AiContextItem,
  type AiLocalItemMeta,
} from "../aiContext";
import FolderTreePicker, { THIS_PC_VALUE } from "./FolderTreePicker.vue";
import AppSelect from "./AppSelect.vue";
import Icon from "./Icon.vue";
import type {
  DuplicateFileCategory,
  DuplicateGroup,
  DuplicateScanProgress,
  DuplicateScanReport,
  HardlinkBatchReport,
  QuickFolderItem,
  ScanSpeed,
  VaultMode,
  VolumeInfo,
} from "../types";

const props = defineProps<{
  locale: "zh" | "en";
  scanSpeed: ScanSpeed;
  drive: string;
  volumes?: VolumeInfo[];
  initialPath: string;
  defaultTrack: VaultMode;
  defaultCoolingHours: number;
  crossDriveFallback: string;
}>();
const emit = defineEmits<{
  "scanning-change": [active: boolean];
  "refresh-overview": [];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const quickFolders = ref<QuickFolderItem[]>([]);
const referencePath = ref("");
const scanReference = ref("");
const imRoots = ref<string[]>([]);
const downloads = computed(() => quickFolders.value.find(folder => folder.id === "downloads")?.path);
function reference(path: string) {
  return !!scanReference.value && containsPath(scanReference.value, path);
}
function sourceLabel(path: string) {
  if (reference(path)) return t("仅比对", "Reference only");
  if (downloads.value && containsPath(downloads.value, path)) return t("下载", "Downloads");
  if (imRoots.value.some(dir => containsPath(dir, path))) return t("聊天附件 · 建议保留", "Chat · keep here");
  return t("本地文件", "Local");
}
function previewGroup(group: DuplicateGroup, path: string) {
  showPreview(group.files.map(file => ({ ...file, source: sourceLabel(file.path) })), path);
}
const selectedPath = ref(props.initialPath ? props.initialPath : THIS_PC_VALUE);

watch(() => props.initialPath, (next) => {
  if (next && !scanning.value && !busyAction.value) {
    selectedPath.value = next;
  }
});
const minSizeBytes = ref(1024 * 1024); // 1 MB default
const category = ref<DuplicateFileCategory>("all");

const scanning = ref(false);
watch(scanning, (active) => emit("scanning-change", active));
const progress = ref<DuplicateScanProgress | null>(null);
const elapsedMs = ref(0);
let tickTimer: number | null = null;
const report = ref<DuplicateScanReport | null>(null);
const selectedPaths = ref<Set<string>>(new Set());
const busyAction = ref("");
let disposed = false;
const resultQuery = ref("");
const groupLimit = ref(20);
const requiresRescan = ref(false);
const activePreset = ref<"custom" | "im" | "installers">("custom");
const activeScanLabel = ref("");
const visibleGroups = computed(() => {
  const term = resultQuery.value.trim().toLowerCase();
  return (report.value?.groups ?? []).filter((group) => !term
    || group.files.some((file) => file.path.toLowerCase().includes(term)));
});
watch(resultQuery, () => { groupLimit.value = 20; });
watch(referencePath, (path) => {
  if (!report.value || path === scanReference.value) return;
  selectedPaths.value = new Set();
  report.value = null;
  requiresRescan.value = true;
  notice.value = { kind: "info", text: t("比对目录已更改，请重新扫描。", "Reference folder changed. Scan again.") };
});
const notice = ref<{ kind: "info" | "ok" | "error"; text: string } | null>(null);

let unlistenProgress: UnlistenFn | null = null;

const sizeOptions = [
  { bytes: 1024, label: "1 KB" },
  { bytes: 100 * 1024, label: "100 KB" },
  { bytes: 1024 * 1024, label: "1 MB" },
  { bytes: 10 * 1024 * 1024, label: "10 MB" },
  { bytes: 50 * 1024 * 1024, label: "50 MB" },
];

const categoryOptions: Array<{ id: DuplicateFileCategory; zh: string; en: string }> = [
  { id: "all", zh: "全部类型", en: "All" },
  { id: "video", zh: "视频", en: "Video" },
  { id: "image", zh: "图片", en: "Images" },
  { id: "archive", zh: "压缩包", en: "Archives" },
  { id: "installer", zh: "安装包", en: "Installers" },
  { id: "document", zh: "文档", en: "Docs" },
  { id: "audio", zh: "音频", en: "Audio" },
];

const categorySelectOptions = computed(() =>
  categoryOptions.map((type) => ({
    value: type.id,
    label: t(type.zh, type.en),
  }))
);

const sizeSelectOptions = computed(() =>
  sizeOptions.map((size) => ({
    value: size.bytes,
    label: `≥ ${size.label}`,
  }))
);

const stageText = computed(() => {
  const st = progress.value?.stage;
  if (st === "enumerate") return t("按体积分组…", "Indexing sizes…");
  if (st === "prehash") return t("快速抽样比对…", "Quick sampling…");
  if (st === "fullhash") return t("BLAKE3 内容校验…", "BLAKE3 verifying…");
  return t("准备扫描…", "Starting…");
});

const dupStageIndex = computed(() => {
  const st = progress.value?.stage;
  if (st === "prehash") return 1;
  if (st === "fullhash") return 2;
  if (st === "done") return 3;
  return 0;
});

const dupSteps = [
  { id: "enumerate", zh: "体积检索", en: "Size index" },
  { id: "prehash", zh: "首尾抽样", en: "Quick sample" },
  { id: "fullhash", zh: "精确校验", en: "BLAKE3 verify" },
];

const dupPercent = computed(() => {
  const p = progress.value;
  if (!p) return 8;
  if (p.stage === "done") return 100;
  if (p.stage === "fullhash" && p.candidate_files > 0) {
    return Math.min(98, Math.round(58 + (p.hashed_files / p.candidate_files) * 40));
  }
  if (p.stage === "prehash" && p.candidate_files > 0) {
    return Math.min(56, Math.round(28 + (p.hashed_files / p.candidate_files) * 28));
  }
  return null;
});

function startClock() {
  stopClock();
  const started = performance.now();
  elapsedMs.value = 0;
  tickTimer = window.setInterval(() => {
    elapsedMs.value = performance.now() - started;
  }, 100);
}

function stopClock() {
  if (tickTimer !== null) {
    window.clearInterval(tickTimer);
    tickTimer = null;
  }
}

const selectedStats = computed(() => {
  if (!report.value) return { count: 0, bytes: 0, allSameVolume: false };
  let count = 0;
  let bytes = 0;
  let allSameVolume = true;
  for (const g of report.value.groups) {
    let groupChecked = 0;
    for (const f of g.files) {
      if (selectedPaths.value.has(f.path)) {
        count++;
        bytes += f.size_bytes;
        groupChecked++;
      }
    }
    if (groupChecked > 0 && !g.same_volume) {
      allSameVolume = false;
    }
  }
  return { count, bytes, allSameVolume: count > 0 && allSameVolume };
});

function formatShortDate(iso: string | null): string {
  if (!iso) return "";
  return iso.slice(0, 10);
}

function isLastSurvivor(group: DuplicateGroup, filePath: string): boolean {
  if (reference(filePath)) return true;
  if (selectedPaths.value.has(filePath)) return false;
  const remainingUnchecked = group.files.filter((f) => !selectedPaths.value.has(f.path)).length;
  return remainingUnchecked <= 1;
}

function toggleFile(group: DuplicateGroup, filePath: string) {
  if (reference(filePath)) return;
  const next = new Set(selectedPaths.value);
  if (next.has(filePath)) {
    next.delete(filePath);
  } else {
    // Always protect at least 1 original copy in every duplicate group!
    const remainingUnchecked = group.files.filter((f) => !next.has(f.path)).length;
    if (remainingUnchecked <= 1) {
      pushToast(
        t("每组至少保留 1 份文件", "At least 1 copy must remain kept in each group"),
        "info",
        2600
      );
      return;
    }
    next.add(filePath);
  }
  selectedPaths.value = next;
}

function selectSuggestedCopies() {
  if (!report.value || activePreset.value === "im") return;
  const next = new Set<string>();
  for (const g of visibleGroups.value) {
    if (g.files.length < 2) continue;
    const keepPath = g.files.find(f => reference(f.path))?.path ?? g.files.find(f => f.keep_recommended)?.path ?? g.files[0].path;
    for (const f of g.files) {
      if (f.path !== keepPath && !reference(f.path)) {
        next.add(f.path);
      }
    }
  }
  selectedPaths.value = next;
}

async function runDuplicateScan(
  roots: string[],
  preset: "custom" | "im" | "installers",
  label: string,
  overrideMinSize?: number,
  overrideCategory?: DuplicateFileCategory
) {
  if (!roots.length || scanning.value || busyAction.value) return;
  scanReference.value = referencePath.value;
  if (preset !== "im") imRoots.value = [];
  activePreset.value = preset;
  activeScanLabel.value = label;
  if (overrideMinSize !== undefined) minSizeBytes.value = overrideMinSize;
  if (overrideCategory !== undefined) category.value = overrideCategory;
  scanning.value = true;
  progress.value = null;
  notice.value = null;
  resultQuery.value = "";
  groupLimit.value = 20;
  requiresRescan.value = false;
  selectedPaths.value = new Set();
  report.value = null;
  startClock();
  try {
    const res = await invoke<DuplicateScanReport>("start_duplicate_scan", {
      request: {
        root_paths: scanReference.value ? [...new Set([...roots, scanReference.value])] : roots,
        max_depth: null,
        min_file_size: minSizeBytes.value,
        category: category.value,
        low_priority: props.scanSpeed === "balanced",
        max_groups: 400,
      },
    });
    report.value = res;
    if (preset === "im" && res.groups.length > 0) {
      notice.value = {
        kind: "info",
        text: t(
          "内容相同的附件可能分别用于不同工作。请核对路径，手动勾选不再需要的文件。",
          "Identical attachments may serve different purposes. Check their locations and select only unneeded files."
        ),
      };
    } else if (res.groups.length > 0) {
      pushToast(
        t(
          `发现 ${res.group_count} 组重复文件 · 可省 ${formatBytes(res.total_wasted_bytes)}`,
          `Found ${res.group_count} duplicate groups · ${formatBytes(res.total_wasted_bytes)} reclaimable`
        ),
        "ok"
      );
    }
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    scanning.value = false;
    stopClock();
  }
}

const isThisPc = computed(() => selectedPath.value === THIS_PC_VALUE);

const allScanRoots = computed<string[]>(() => {
  const vols = props.volumes ?? [];
  const fixed = vols.filter((v) => v.drive_type === "Fixed").map((v) => v.root);
  if (fixed.length) return fixed;
  if (vols.length) return vols.map((v) => v.root);
  return props.drive ? [props.drive] : [];
});

const hasValidTarget = computed(() => {
  if (isThisPc.value) return allScanRoots.value.length > 0;
  const target = selectedPath.value.trim();
  if (!target) return false;
  if (props.volumes?.length) {
    return props.volumes.some((v) => containsPath(v.root, target));
  }
  return containsPath(props.drive, target);
});

async function startScan() {
  if (!hasValidTarget.value) return;
  if (isThisPc.value) {
    await runDuplicateScan(allScanRoots.value, "custom", t("此电脑", "This PC"));
    return;
  }
  const target = selectedPath.value.trim();
  await runDuplicateScan([target], "custom", target);
}

async function runImAttachmentsPreset() {
  if (scanning.value || busyAction.value) return;
  notice.value = null;
  try {
    const dirs = await invoke<string[]>("discover_im_attachment_dirs");
    if (!dirs.length) {
      pushToast(
        t("未检测到通讯附件目录，请手动选择。", "No IM attachment folders found."),
        "info"
      );
      return;
    }
    imRoots.value = dirs;
    await runDuplicateScan(
      downloads.value ? [...new Set([...dirs, downloads.value])] : dirs,
      "im",
      t("通讯附件与下载目录", "Chat attachments and Downloads"),
      1024,
      "all"
    );
  } catch (e) {
    pushToast(String(e), "error");
  }
}

async function cancelScan() {
  await invoke("cancel_duplicate_scan");
}

const selectedSourceDrives = computed(() => {
  const drives = new Set<string>();
  for (const path of selectedPaths.value) {
    const norm = normalizePath(path);
    if (norm.length >= 2 && norm[1] === ":") drives.add(norm.slice(0, 2));
  }
  return drives;
});

const effectiveCrossVaultDrive = computed(() => {
  const vols = props.volumes ?? [];
  const candidate = vols.find(
    (v) =>
      v.drive_type === "Fixed" &&
      !selectedSourceDrives.value.has(normalizePath(v.root).slice(0, 2))
  );
  if (candidate) return candidate.root;
  if (
    props.crossDriveFallback &&
    !selectedSourceDrives.value.has(normalizePath(props.crossDriveFallback).slice(0, 2))
  ) {
    return props.crossDriveFallback;
  }
  return "";
});

async function moveSelectedToVault() {
  if (!selectedStats.value.count || busyAction.value || requiresRescan.value) return;
  const count = selectedStats.value.count;
  const effectiveTrack = props.defaultTrack;
  if (effectiveTrack === "cross_volume" && !effectiveCrossVaultDrive.value) {
    pushToast(t("隔离盘不可用，请重新选择清理方式。", "Vault drive unavailable. Choose a different destination."), "error");
    return;
  }
  busyAction.value = "checking";
  notice.value = null;
  try {
    const res = await checkedCleanup({
      pairs: selectedPairs(),
      track_mode: effectiveTrack,
      cross_vault_drive: effectiveTrack === "cross_volume" ? effectiveCrossVaultDrive.value : null,
      cooling_hours: props.defaultCoolingHours,
    }, props.locale, () => !disposed && busyAction.value === "checking",
    () => { busyAction.value = "quarantine"; });
    if (!res) return;
    const recycled = effectiveTrack === "recycle_bin";
    const deleted = effectiveTrack === "permanent_delete";
    let msg = deleted
      ? t(`已永久删除 ${res.total_moved_items} 份`, `Permanently deleted ${res.total_moved_items} copies`)
      : recycled
        ? t(`已送入回收站 ${res.total_moved_items} 份`, `Sent ${res.total_moved_items} copies to Recycle Bin`)
        : t(`已隔离 ${res.total_moved_items} 份`, `Isolated ${res.total_moved_items} copies`);
    const skipped = res.total_skipped_items - (res.total_failed_items ?? 0);
    if (skipped) msg += t(` · 跳过 ${skipped} 份`, ` · skipped ${skipped}`);
    if (res.total_failed_items) msg += t(" · 失败 ", " · failed ") + res.total_failed_items;
    if (res.total_unverified_items) msg += t(" · 待核实 ", " · unverified ") + res.total_unverified_items;
    if (res.total_moved_items !== count) {
      requiresRescan.value = true;
      selectedPaths.value = new Set();
      notice.value = {
        kind: "info",
        text: msg + t("，请重新扫描以核对剩余副本。", ". Rescan to verify remaining copies."),
      };
    } else {
      pruneCleanedPaths(new Set([...selectedPaths.value].map(normalizePath)));
      pushToast(msg, res.total_skipped_items ? "info" : "ok");
    }
    if (res.total_moved_items > 0) emit("refresh-overview");
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    busyAction.value = "";
  }
}

async function mergeSelectedAsHardlinks() {
  if (scanReference.value || !report.value || !selectedStats.value.count || busyAction.value || requiresRescan.value) return;
  if (activePreset.value !== "custom") return;
  const pairs = selectedPairs();
  const confirmed = await requestConfirm({
    title: t("硬链接合并副本", "Merge as Hardlinks"),
    message: t(
      `将所选 ${selectedStats.value.count} 份副本（${formatBytes(selectedStats.value.bytes)}）合并为 NTFS 硬链接以释放重复占用？`,
      `Merge ${selectedStats.value.count} selected copies (${formatBytes(selectedStats.value.bytes)}) via NTFS hardlinks to reclaim duplicate space?`
    ),
    warning: t(
      "合并后，各原路径将指向同一份物理文件；从任一路径修改内容，其余路径也会同步变化。",
      "After merging, all paths point to the same underlying file. Edits through any path apply to all linked paths."
    ),
    confirmText: t("继续合并", "Merge now"),
    cancelText: t("取消", "Cancel"),
    tone: "warn",
    icon: "link",
  });
  if (!confirmed || disposed) return;
  busyAction.value = "hardlink";
  notice.value = null;
  try {
    const res = await invoke<HardlinkBatchReport>("dedupe_duplicate_hardlink", { pairs });
    const msg = t(
      `硬链接合并 ${res.linked_count} 份 · 合并前副本大小 ${formatBytes(res.freed_bytes)}${res.failed_count ? ` · 跳过 ${res.failed_count} 份` : ""}`,
      `Linked ${res.linked_count} copies · copy size ${formatBytes(res.freed_bytes)}${res.failed_count ? ` · skipped ${res.failed_count}` : ""}`
    );
    if (res.linked_count > 0 && res.failed_count === 0) {
      pruneCleanedPaths(new Set([...selectedPaths.value].map(normalizePath)));
      pushToast(msg, "ok");
    } else if (res.linked_count > 0) {
      requiresRescan.value = true;
      selectedPaths.value = new Set();
      const errDetail = res.errors?.length ? ` (${res.errors.slice(0, 3).join("; ")})` : "";
      notice.value = {
        kind: "info",
        text: msg + t("，请重新扫描刷新结果。", ". Rescan to update results.") + errDetail,
      };
    } else {
      const errDetail = res.errors?.length ? ` · ${res.errors.slice(0, 3).join("; ")}` : "";
      notice.value = { kind: "error", text: msg + errDetail };
      pushToast(msg, "info");
    }
    if (res.linked_count > 0) emit("refresh-overview");
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    busyAction.value = "";
  }
}

function selectedPairs() {
  return (report.value?.groups ?? []).flatMap((group) => {
    const survivor = group.files.find(file => reference(file.path)) ?? group.files.find(file => !selectedPaths.value.has(file.path));
    return survivor ? group.files.filter((file) => selectedPaths.value.has(file.path))
      .map((file) => ({ keep_path: survivor.path, dup_path: file.path, expected_hash: group.hash, ...(scanReference.value ? { reference_root: scanReference.value } : {}) })) : [];
  });
}

function pruneCleanedPaths(removed: Set<string>) {
  if (!report.value) return;
  const remainingGroups: DuplicateGroup[] = [];
  for (const g of report.value.groups) {
    const kept = g.files.filter((f) => !removed.has(normalizePath(f.path)));
    if (kept.length >= 2) {
      remainingGroups.push({
        ...g,
        files: kept,
        wasted_bytes: g.size_bytes * (kept.length - 1),
      });
    }
  }
  report.value = {
    ...report.value,
    groups: remainingGroups,
    group_count: remainingGroups.length,
    duplicate_file_count: remainingGroups.reduce((s, g) => s + (g.files.length - 1), 0),
    total_wasted_bytes: remainingGroups.reduce((s, g) => s + g.wasted_bytes, 0),
  };
  selectedPaths.value = new Set();
}

onMounted(async () => {
  try {
    unlistenProgress = await listen<DuplicateScanProgress>("duplicate-progress", (ev) => {
      if (scanning.value) progress.value = ev.payload;
    });
  } catch {}
  try {
    quickFolders.value = await invoke<QuickFolderItem[]>("get_user_quick_folders") ?? [];
  } catch {}
});

onUnmounted(() => {
  disposed = true;
  stopClock();
  unlistenProgress?.();
});

watch(
  [report, activePreset, () => props.locale, () => props.drive],
  () => {
    const key = normalizePath(props.drive).slice(0, 2);
    const rep = report.value;
    if (!rep) {
      setDuplicatesAiState(key, null);
      return;
    }
    const items: AiContextItem[] = [];
    const localMeta: Record<number, AiLocalItemMeta> = {};
    const top = [...rep.groups]
      .sort((a, b) => b.wasted_bytes - a.wasted_bytes)
      .slice(0, 14);
    top.forEach((g, idx) => {
      const id = idx + 1;
      const ext = fileExtensionLabel(g.files[0]?.name ?? "", props.locale);
      items.push({
        id,
        label: props.locale === "zh" ? `重复组 #${id} (${ext})` : `Group #${id} (${ext})`,
        category: ext,
        size_mib: toMiB(g.wasted_bytes),
        count: g.files.length,
        risk_tag: g.same_volume ? "same_volume_ntfs" : "cross_volume",
        detail: `each ${formatBytes(g.size_bytes)} · ${g.files.length} copies`,
      });
      localMeta[id] = {
        title: g.files[0]?.name || `#${id}`,
        subtitle: `${g.files.length} ${t("份", "copies")} · ${g.files[0]?.dir_path ?? ""}`,
        localPath: g.files[0]?.path,
        metricText: formatBytes(g.wasted_bytes),
      };
    });
    const presetLabel =
      activePreset.value === "im"
        ? t("聊天附件", "IM attachments")
        : activePreset.value === "installers"
          ? t("安装包", "Installers")
          : t("自定义目录", "Custom");
    setDuplicatesAiState(key, {
      fingerprint: `${rep.group_count}:${rep.duplicate_file_count}:${rep.total_wasted_bytes}:${activePreset.value}:${props.locale}`,
      summaryMetrics: [
        { key: t("重复组", "Groups"), value: String(rep.group_count) },
        { key: t("多余副本", "Extra copies"), value: String(rep.duplicate_file_count) },
        { key: t("可省空间", "Reclaimable"), value: formatBytes(rep.total_wasted_bytes) },
        { key: t("已扫描文件", "Files seen"), value: rep.total_files_seen.toLocaleString() },
        ...(rep.hardlink_collapsed > 0
          ? [{ key: t("已折叠硬链接", "Hardlinks collapsed"), value: String(rep.hardlink_collapsed) }]
          : []),
        { key: t("场景", "Preset"), value: presetLabel },
      ],
      items,
      localMeta,
    });
  },
  { immediate: true }
);
</script>

<template>
  <div class="cd-content-stack">
    <section class="duplicate-scope">
      <form class="dup-scope-grid" @submit="$event.preventDefault(); startScan()">
        <span class="dup-scope-label">{{ t("扫描目录", "Scan folder") }}</span>
        <FolderTreePicker
          v-model="selectedPath"
          class="dup-scope-picker"
          :drive="drive"
          :volumes="volumes"
          :quick-folders="quickFolders"
          :locale="locale"
          :disabled="scanning || !!busyAction"
          :placeholder="t('此电脑', 'This PC')"
          allow-this-pc
        />
        <AppSelect
          v-model="category"
          class="dup-ctrl-type"
          :options="categorySelectOptions"
          :disabled="scanning || !!busyAction"
          :aria-label="t('文件类型', 'File type')"
          :title="t('文件类型', 'File type')"
        />
        <AppSelect
          v-model="minSizeBytes"
          class="dup-ctrl-size"
          :options="sizeSelectOptions"
          :disabled="scanning || !!busyAction"
          :aria-label="t('最小体积', 'Minimum size')"
          :title="t('最小体积', 'Min size')"
        />
        <button
          v-if="!scanning"
          type="button"
          class="cd-button cd-button-outline"
          :disabled="!!busyAction"
          :title="t('比对通讯附件与下载目录，默认全部保留', 'Compare chat attachments and Downloads. Keep all by default.')"
          @click="runImAttachmentsPreset"
        >
          <Icon name="link" :size="14" />{{ t("通讯附件", "IM attachments") }}
        </button>
        <button
          v-if="scanning"
          type="button"
          class="cd-button cd-button-outline dup-scope-submit"
          @click="cancelScan"
        >
          {{ t("取消扫描", "Cancel") }}
        </button>
        <button
          v-else
          class="cd-button cd-button-primary dup-scope-submit"
          :disabled="!hasValidTarget || !!busyAction"
        >
          <Icon name="search" :size="15" />{{ t("开始扫描", "Scan") }}
        </button>
      </form>
      <details class="mt-2 text-xs cd-muted">
        <summary class="cursor-pointer">{{ t("仅比对目录（可选）", "Reference folder (optional)") }} {{ referencePath }}</summary>
        <div class="cd-control-row mt-2">
          <FolderTreePicker v-model="referencePath" :drive="drive" :volumes="volumes" :quick-folders="quickFolders"
            :locale="locale" :disabled="scanning || !!busyAction" :placeholder="t('选择归档目录', 'Choose archive folder')" />
          <button v-if="referencePath" class="cd-button cd-button-quiet" :disabled="scanning || !!busyAction" @click="referencePath = ''">{{ t("清除", "Clear") }}</button>
          <small>{{ t("下次扫描读取此目录做比对，其中的文件不可勾选。始终保留的文件不会读取。", "Used for comparison only on the next scan. Retained files are excluded.") }}</small>
        </div>
      </details>
    </section>
    <div v-if="scanning" class="cd-work-panel cd-work-panel-active" role="status">
      <div class="cd-work-head">
        <div class="cd-radar" aria-hidden="true">
          <span class="cd-radar-ring" />
          <span class="cd-radar-ring cd-radar-ring-delay" />
          <span class="cd-radar-core"><Icon name="copy" :size="15" /></span>
        </div>
        <div class="min-w-0 flex-1">
          <div class="cd-work-title">{{ stageText }}</div>
          <div class="cd-work-sub truncate" :class="{ 'cd-code': !isThisPc }" :title="activeScanLabel || (isThisPc ? t('此电脑', 'This PC') : selectedPath)">{{ activeScanLabel || (isThisPc ? t("此电脑", "This PC") : selectedPath) }}</div>
        </div>
        <span class="cd-work-timer cd-code">{{ ((progress?.elapsed_ms ?? elapsedMs) / 1000).toFixed(1) }}s</span>
      </div>
      <div class="cd-progress-track">
        <div
          class="cd-progress-fill"
          :class="{ 'cd-progress-indeterminate': dupPercent === null }"
          :style="dupPercent !== null ? { width: `${dupPercent}%` } : undefined"
        />
      </div>
      <ol class="cd-stepper">
        <li
          v-for="(step, idx) in dupSteps"
          :key="step.id"
          :data-state="idx < dupStageIndex ? 'done' : idx === dupStageIndex ? 'active' : 'todo'"
        >
          <span class="cd-step-dot">
            <Icon v-if="idx < dupStageIndex" name="check" :size="10" />
            <span v-else>{{ idx + 1 }}</span>
          </span>
          <span>{{ t(step.zh, step.en) }}</span>
        </li>
      </ol>
      <div v-if="progress" class="cd-work-stats cd-code">
        <span>{{ t("已扫描", "Scanned") }} <strong>{{ progress.scanned_files.toLocaleString() }}</strong> {{ t("文件", "files") }}</span>
        <span v-if="progress.candidate_files > 0">{{ t("候选", "Candidates") }} <strong>{{ progress.candidate_files.toLocaleString() }}</strong></span>
        <span v-if="progress.hashed_files > 0">{{ t("已校验", "Hashed") }} <strong>{{ progress.hashed_files.toLocaleString() }}</strong></span>
      </div>
    </div>
    <div v-if="busyAction" class="cd-work-strip" role="status">
      <div class="flex items-center gap-2 text-xs">
        <span class="cd-spinner" aria-hidden="true" />
        <span class="font-medium" style="color: var(--cd-ink)">
          {{
            busyAction === "checking"
              ? t("正在核对文件…", "Checking files…")
              : busyAction === "hardlink"
              ? t("正在合并硬链接并保留原路径…", "Merging duplicate copies as NTFS hardlinks…")
              : defaultTrack === "permanent_delete"
                ? t("正在永久删除所选副本…", "Permanently deleting selected copies…")
                : defaultTrack === "recycle_bin"
                  ? t("正在将所选副本移入回收站…", "Moving selected copies to Recycle Bin…")
                  : t("正在将所选副本移入安全隔离区…", "Isolating selected copies into vault…")
          }}
        </span>
      </div>
      <div class="cd-progress-track cd-progress-track-thin">
        <div class="cd-progress-fill cd-progress-indeterminate" />
      </div>
    </div>
    <div v-if="notice" class="cd-inline-note" :class="{ 'cd-error': notice.kind === 'error' }" :role="notice.kind === 'error' ? 'alert' : 'status'">
      <span>{{ notice.text }}</span>
      <button class="cd-button cd-button-quiet cd-button-icon" :aria-label="t('关闭消息', 'Dismiss message')" @click="notice = null"><Icon name="x" :size="14" /></button>
    </div>
    <div v-if="report && !report.groups.length" class="cd-empty">{{ t("此范围内没有找到重复文件。", "No duplicates found in this scope.") }}</div>

    <template v-else-if="report">
      <div class="cd-control-row duplicate-result-toolbar">
        <div class="duplicate-result-summary">
          <div><strong>{{ formatBytes(report.total_wasted_bytes) }}</strong><span>{{ t("重复内容大小", "Duplicate content") }}</span></div>
          <span class="cd-path truncate" :title="report.scanned_roots?.join(' · ')">{{ report.group_count }} {{ t("组", "groups") }} · {{ report.scanned_roots?.join(" · ") }}</span>
        </div>
        <div class="cd-control-row duplicate-result-controls">
        <label class="cd-search"><Icon name="search" :size="15" /><input v-model="resultQuery" type="search"
          :aria-label="t('筛选重复组', 'Filter duplicate groups')" :placeholder="t('文件名或路径', 'File name or path')" /></label>
        <button v-if="activePreset !== 'im'" class="cd-button cd-button-quiet" :disabled="!!busyAction || requiresRescan || !visibleGroups.length"
          @click="selectSuggestedCopies">{{ t("智能勾选", "Auto-select") }}</button>
        <button v-if="selectedStats.count" class="cd-button cd-button-quiet" :disabled="!!busyAction" @click="selectedPaths = new Set()">{{ t("清空选择", "Clear") }}</button>
        </div>
      </div>
      <div v-if="!visibleGroups.length" class="cd-empty">{{ t("没有匹配的重复组。", "No matching duplicate groups.") }}</div>
      <div v-else class="duplicate-groups">
        <section v-for="group in visibleGroups.slice(0, groupLimit)" :key="group.hash" class="duplicate-group">
          <div class="duplicate-group-heading">
            <h2 class="truncate">{{ group.files[0]?.name }}</h2>
            <span class="cd-number">{{ formatBytes(group.size_bytes) }} × {{ group.files.length }}</span>
          </div>
          <div
            v-for="file in group.files"
            :key="file.path"
            class="duplicate-copy" tabindex="0" @keydown="$event.key === ' ' && $event.target === $event.currentTarget && ($event.preventDefault(), previewGroup(group, file.path))"
            @contextmenu="openPathMenu($event, file.path)"
          >
            <input type="checkbox" :aria-label="file.path" :checked="selectedPaths.has(file.path)" :disabled="!!busyAction || requiresRescan || isLastSurvivor(group, file.path)"
              @change="toggleFile(group, file.path)" />
            <span class="min-w-0"><strong>{{ file.name }}</strong> · {{ sourceLabel(file.path) }}
              <button type="button" class="cd-button cd-button-quiet cd-button-xs" @click="previewGroup(group, file.path)">{{ t("预览", "Preview") }}</button>
              <small class="cd-path" style="overflow-wrap: anywhere" :title="file.path">{{ file.dir_path }} · {{ formatShortDate(file.modified_at) }}</small>
            </span>
            <span class="cd-number cd-muted" :title="formatShortDate(file.modified_at)">{{ selectedPaths.has(file.path) ? t("已选", "Selected") : t("保留", "Keep") }}</span>
          </div>
        </section>
      </div>
      <button v-if="visibleGroups.length > groupLimit" class="cd-button cd-button-outline justify-self-start" @click="groupLimit += 20">
        {{ t("加载更多", "Show more") }} · {{ groupLimit }}/{{ visibleGroups.length }}
      </button>
      <div v-if="report.groups.length" class="cd-action-bar duplicate-actions">
        <span v-if="selectedStats.count">
          {{ selectedStats.count }} {{ t("份已选", "selected") }} ·
          <strong>{{ formatBytes(selectedStats.bytes) }}</strong>
        </span>
        <span v-else class="cd-muted">
          {{ t("勾选要移走的文件，每组至少保留一份。", "Select files to remove. Keep at least one per group.") }}
        </span>
        <div class="cd-control-row">
          <button
            v-if="activePreset === 'custom' && !scanReference && selectedStats.allSameVolume"
            type="button"
            class="cd-button cd-button-outline"
            :disabled="!!busyAction || requiresRescan"
            :title="t('保留原路径，仅占一份空间', 'Keep paths, store one copy')"
            @click="mergeSelectedAsHardlinks"
          >
            <Icon name="link" :size="14" />
            {{ t("硬链接合并", "Hardlink merge") }}
          </button>
          <button
            class="cd-button"
            :class="defaultTrack === 'permanent_delete' ? 'cd-button-danger' : 'cd-button-primary'"
            :disabled="!selectedStats.count || !!busyAction || requiresRescan"
            @click="moveSelectedToVault"
          >
            {{
              defaultTrack === "permanent_delete"
                ? t("永久性删除", "Delete permanently")
                : defaultTrack === "recycle_bin"
                  ? t("移入回收站", "Recycle Bin")
                  : t("移入隔离区", "Quarantine")
            }}
          </button>
        </div>
      </div>
    </template>
  </div>
</template>
