<script lang="ts">
import { ref } from "vue";

export const vhdxBusy = ref(false);
</script>

<script setup lang="ts">
import { computed, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes, formatSignedBytes } from "../format";
import { containsPath, normalizePath } from "../scanInsights";
import { openPathMenu, pushToast, requestConfirm } from "../uiFeedback";
import AppSelect from "./AppSelect.vue";
import Icon from "./Icon.vue";
import type { VhdxCompactReport, VhdxDiskInfo, VhdxInternalDir, WslCleanupReport } from "../types";

const props = defineProps<{
  locale: "zh" | "en";
  compact?: boolean;
  inline?: boolean;
  hideHeader?: boolean;
  open?: boolean;
  drive?: string;
  targetPath?: string;
  targetBytes?: number;
  refreshAfterRun?: () => void;
}>();

const emit = defineEmits<{
  close: [];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const disks = ref<VhdxDiskInfo[]>([]);
const loading = ref(false);
const error = ref("");
const activePath = ref("");
const selectedPath = ref("");
const busyMode = ref<"" | "dry" | "real" | "wsl_clean">("");
const report = ref<VhdxCompactReport | null>(null);
const wslCleanNote = ref("");

const runningDisks = computed(() => disks.value.filter((d) => d.is_running));
const totalOndiskBytes = computed(() => disks.value.reduce((s, d) => s + d.ondisk_bytes, 0));
const selectableDisks = computed(() => {
  if (props.targetPath) {
    const targetNorm = normalizePath(props.targetPath);
    const matched = disks.value.find((d) => normalizePath(d.vhdx_path) === targetNorm);
    if (matched) return [matched];
    const name = props.targetPath.split(/[\\/]/).filter(Boolean).pop() || props.targetPath;
    return [
      {
        id: name,
        label: name,
        kind: "custom",
        vhdx_path: props.targetPath,
        apparent_bytes: props.targetBytes ?? 0,
        ondisk_bytes: props.targetBytes ?? 0,
        is_sparse: false,
        is_running: false,
        state_code: null,
      } satisfies VhdxDiskInfo,
    ];
  }
  const drive = props.drive;
  return drive ? disks.value.filter((disk) => containsPath(drive, disk.vhdx_path)) : disks.value;
});
const selectedDisk = computed(() => selectableDisks.value.find((disk) => disk.vhdx_path === selectedPath.value));
const selectableDiskOptions = computed(() =>
  selectableDisks.value.map((disk) => ({
    value: disk.vhdx_path,
    label: `${disk.label} · ${formatBytes(disk.ondisk_bytes)}`,
  }))
);
const rowStatus = defineModel<string>("status");

watch(
  selectableDisks,
  (options) => {
    if (!options.some((disk) => disk.vhdx_path === selectedPath.value)) {
      selectedPath.value = options[0]?.vhdx_path ?? "";
    }
  },
  { immediate: true }
);

watch(selectedPath, () => {
  if (report.value?.dry_run) report.value = null;
});

watch(computed(() => {
  if (busyMode.value) return t("执行中…", "Running…");
  if (error.value) return t("出错", "Error");
  if (report.value) return report.value.dry_run ? t("已预检", "Check ready") : t("已完成", "Completed");
  return "";
}), (value) => { rowStatus.value = value; }, { immediate: true });

async function refresh() {
  loading.value = true;
  error.value = "";
  try {
    disks.value = await invoke<VhdxDiskInfo[]>("list_wsl_vhdx_disks");
  } catch (e) {
    error.value = String(e);
  } finally {
    loading.value = false;
  }
}

async function inspectDisks() {
  if (loading.value || vhdxBusy.value) return;
  await refresh();
  const target =
    selectedDisk.value ??
    [...selectableDisks.value].sort((a, b) => b.ondisk_bytes - a.ondisk_bytes)[0];
  if (target) {
    await runCompact(target, true);
  }
}

async function runCompact(disk: VhdxDiskInfo | undefined, dryRun: boolean) {
  if (!disk || vhdxBusy.value || loading.value) return;
  if (!dryRun) {
    const running = runningDisks.value.map((instance) => instance.id).join(", ");
    const runningWarn = runningDisks.value.length || disk.is_running
      ? t(
          `文件被占用时，wsl --shutdown 会自动关闭运行中的 WSL 实例以释放句柄。当前检测：${running || disk.id}。`,
          `If locked, wsl --shutdown stops running WSL instances to release handles. Detected: ${running || disk.id}.`
        )
      : undefined;
    const ok = await requestConfirm({
      title: t("压缩虚拟磁盘", "Compact Virtual Disk"),
      message: t(
        "调用系统工具只读回收虚拟磁盘空闲块，不改动内部文件。",
        "Reclaims unused virtual disk blocks read-only via system tools without modifying internal files."
      ),
      detail: disk.vhdx_path,
      warning: runningWarn,
      confirmText: t("开始压缩", "Compact"),
      cancelText: t("取消", "Cancel"),
      tone: runningWarn ? "warn" : "primary",
      icon: "zap",
    });
    if (!ok || vhdxBusy.value) return;
  }
  vhdxBusy.value = true;
  activePath.value = disk.vhdx_path;
  busyMode.value = dryRun ? "dry" : "real";
  error.value = "";
  wslCleanNote.value = "";
  report.value = null;
  try {
    const res = await invoke<VhdxCompactReport>("compact_wsl_vhdx_disk", {
      vhdxPath: disk.vhdx_path,
      allowWslShutdown: true,
      dryRun,
    });
    report.value = res;
    if (!dryRun) {
      props.refreshAfterRun?.();
      await refresh();
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    busyMode.value = "";
    activePath.value = "";
    vhdxBusy.value = false;
  }
}

function reportForDisk(disk: VhdxDiskInfo): VhdxCompactReport | null {
  if (!report.value) return null;
  return normalizePath(report.value.vhdx_path) === normalizePath(disk.vhdx_path) ? report.value : null;
}

function diskReclaimable(disk: VhdxDiskInfo): number | null {
  const rep = reportForDisk(disk);
  if (!rep?.dry_run || rep.estimated_reclaimable_bytes == null) return null;
  return rep.estimated_reclaimable_bytes;
}

function findDiskForReport(): VhdxDiskInfo | undefined {
  const vhdxPath = report.value?.vhdx_path;
  if (!vhdxPath) return selectedDisk.value;
  const targetNorm = normalizePath(vhdxPath);
  return disks.value.find((d) => normalizePath(d.vhdx_path) === targetNorm) ?? selectedDisk.value;
}

async function openWslDir(linuxPath: string) {
  const vhdxPath = report.value?.vhdx_path;
  if (!vhdxPath) return;
  try {
    await invoke("open_wsl_internal_dir", { vhdxPath, linuxPath });
  } catch (e) {
    pushToast(String(e), "error");
  }
}

async function cleanWslTarget(actionKind: "system_caches" | "cache" | "container_prune" | "delete_dir", item?: VhdxInternalDir) {
  const vhdxPath = report.value?.vhdx_path;
  if (!vhdxPath || vhdxBusy.value || loading.value) return;

  const confirmConfig =
    actionKind === "system_caches"
      ? {
          title: t("清理 WSL 系统缓存", "Clean WSL System Caches"),
          message: t(
            "安全清理 apt 缓存、systemd 日志与常见开发缓存（pip / uv / npm / yarn 等），不删除用户代码与模型。",
            "Safely cleans apt cache, systemd journal logs, and common dev caches without deleting user code or models."
          ),
          confirmText: t("开始清理", "Clean caches"),
          cancelText: t("取消", "Cancel"),
          tone: "primary" as const,
          icon: "sparkles" as const,
        }
      : actionKind === "cache" && item
        ? {
            title: t("清理 WSL 缓存目录", "Clean WSL Cache Directory"),
            message: t(
              `安全清理 ${item.path}（${formatBytes(item.bytes)}）内的可重建缓存或日志？清理后将自动刷新预检。`,
              `Safely clean rebuildable cache/logs inside ${item.path} (${formatBytes(item.bytes)})?`
            ),
            detail: item.path,
            confirmText: t("清理缓存", "Clean cache"),
            cancelText: t("取消", "Cancel"),
            tone: "primary" as const,
            icon: "trash" as const,
          }
        : actionKind === "container_prune" && item
          ? {
              title: t("清理未使用容器镜像", "Prune Unused Container Images"),
              message: t(
                `调用容器引擎官方清理命令（docker / crictl / nerdctl / podman prune）回收 ${item.path} 内未使用的镜像与构建缓存，保留运行中容器与数据卷。`,
                `Runs official container prune (docker / crictl / nerdctl / podman) to reclaim unused images & build cache in ${item.path}, keeping running containers and volumes.`
              ),
              detail: item.path,
              confirmText: t("清理镜像", "Prune images"),
              cancelText: t("取消", "Cancel"),
              tone: "warn" as const,
              icon: "zap" as const,
            }
          : item
            ? {
                title: t("永久删除 WSL 目录", "Permanently Delete WSL Directory"),
                message: t(
                  `确定彻底删除 WSL 内的 ${item.path}（${formatBytes(item.bytes)}）？删除后将自动执行 fstrim，随后点击「压缩」即可缩小 .vhdx 体积。`,
                  `Permanently delete ${item.path} (${formatBytes(item.bytes)}) inside WSL? Runs fstrim afterwards so compacting shrinks the .vhdx.`
                ),
                detail: item.path,
                warning: t(
                  "此操作直接在 Linux 文件系统内永久删除，不经过 Windows 回收站且无法还原，建议先点「打开」确认内容。",
                  "Irreversible permanent deletion inside Linux (no Windows Recycle Bin). Click Open first to inspect contents."
                ),
                confirmText: t("确认删除", "Delete permanently"),
                cancelText: t("取消", "Cancel"),
                tone: "danger" as const,
                icon: "trash" as const,
              }
            : null;
  if (!confirmConfig) return;
  const ok = await requestConfirm(confirmConfig);
  if (!ok || vhdxBusy.value) return;

  vhdxBusy.value = true;
  activePath.value = vhdxPath;
  busyMode.value = "wsl_clean";
  error.value = "";
  wslCleanNote.value = "";
  try {
    const cleanRes = await invoke<WslCleanupReport>("clean_wsl_internal_dir", {
      vhdxPath,
      actionKind,
      linuxPath: item?.path ?? null,
    });
    wslCleanNote.value = cleanRes.detail;
    pushToast(
      cleanRes.freed_internal_bytes >= 16 * 1024 * 1024
        ? t(`WSL 内释放约 ${formatBytes(cleanRes.freed_internal_bytes)}，请点击「压缩」缩小虚拟磁盘`, `Freed ~${formatBytes(cleanRes.freed_internal_bytes)} in WSL — click Compact to shrink .vhdx`)
        : cleanRes.detail,
      cleanRes.freed_internal_bytes >= 16 * 1024 * 1024 ? "ok" : "info"
    );
    // Re-run dry-run preflight so internal used bytes, reclaimable slack, and top dirs refresh immediately.
    const refreshed = await invoke<VhdxCompactReport>("compact_wsl_vhdx_disk", {
      vhdxPath,
      allowWslShutdown: true,
      dryRun: true,
    });
    report.value = refreshed;
  } catch (e) {
    error.value = String(e);
  } finally {
    busyMode.value = "";
    activePath.value = "";
    vhdxBusy.value = false;
  }
}

let loaded = false;
watch(() => !props.inline || props.open, (open) => {
  if (open && !loaded) {
    loaded = true;
    void refresh();
  }
}, { immediate: true });
</script>

<template>
  <div class="cd-content-stack">
    <div v-if="!hideHeader" class="cd-control-row justify-between flex-wrap gap-2">
      <template v-if="inline && targetPath && selectedDisk">
        <span class="cd-muted text-xs truncate min-w-0 flex-1">
          {{ t("只读回收空闲块，不改动内部数据。", "Reclaims unused blocks read-only without modifying data.") }}
        </span>
      </template>
      <div v-else-if="inline && selectedDisk" class="cd-inline-field flex-1 flex-wrap min-w-0">
        <span>{{ t("目标磁盘", "Target disk") }}</span>
        <AppSelect
          v-model="selectedPath"
          class="flex-1 min-w-0"
          full-width
          :options="selectableDiskOptions"
          :disabled="loading || vhdxBusy"
          :aria-label="t('目标磁盘', 'Target disk')"
        />
      </div>
      <div v-else-if="!inline" class="min-w-0">
        <h2 class="sp-card-title">
          <Icon name="disk" :size="15" />
          {{ t("虚拟磁盘压缩 (.vhdx)", "Virtual disk compaction (.vhdx)") }}
        </h2>
        <p class="sp-card-sub">
          {{
            t(
              "先执行 fstrim 标记已删空闲块，再只读收缩 .vhdx 体积（不删除系统内文件）。",
              "Runs fstrim to mark freed blocks, then compacts .vhdx read-only without deleting internal files."
            )
          }}
        </p>
      </div>
      <div class="cd-control-row shrink-0">
        <button
          v-if="!inline"
          type="button"
          class="cd-button cd-button-primary cd-button-sm"
          :disabled="loading || vhdxBusy"
          @click="inspectDisks"
        >
          <Icon name="search" :size="13" />
          {{
            loading || busyMode === "dry"
              ? t("检测中…", "Checking…")
              : t("空间检测", "Inspect")
          }}
        </button>
      </div>
    </div>

    <div v-if="inline && selectedDisk && !targetPath" class="cd-path cd-code break-all" @contextmenu="openPathMenu($event, selectedDisk.vhdx_path)">
      {{ selectedDisk.vhdx_path }}
    </div>

    <div
      v-if="runningDisks.length"
      class="cd-inline-note text-xs flex items-center justify-between gap-2 flex-wrap"
      role="status"
    >
      <span>
        <Icon name="alert" :size="13" class="inline mr-1" />
        {{
          t(
            `运行中实例：${runningDisks.map((d) => d.id).join("、")}，压缩时如被占用将自动关闭以释放句柄。`,
            `Running: ${runningDisks.map((d) => d.id).join(", ")}. Will auto-stop if locked during compaction.`
          )
        }}
      </span>
    </div>

    <div v-if="busyMode" class="cd-work-strip" role="status">
      <div class="flex items-center gap-2 text-xs">
        <span class="cd-spinner" aria-hidden="true" />
        <span class="font-medium truncate" style="color: var(--cd-ink)">
          {{
            busyMode === "dry"
              ? t("检测虚拟磁盘占用状态…", "Inspecting lock state…")
              : busyMode === "wsl_clean"
                ? t("正在安全清理 WSL 内部空间并执行 fstrim…", "Cleaning inside WSL & running fstrim…")
                : t("只读压缩中（可能弹出 UAC 授权）…", "Compacting read-only (UAC may prompt)…")
          }}
        </span>
      </div>
      <div class="cd-progress-track cd-progress-track-thin">
        <div class="cd-progress-fill cd-progress-indeterminate" />
      </div>
    </div>

    <p v-if="error" class="cd-inline-note cd-error text-xs break-all" role="alert">{{ error }}</p>

    <div
      v-if="report"
      class="cd-result-banner"
      role="status"
      :data-kind="
        (report.dry_run && report.estimated_reclaimable_bytes != null && report.estimated_reclaimable_bytes < 512 * 1024 * 1024)
        || (!report.dry_run && report.freed_bytes < 64 * 1024 * 1024)
          ? 'warn'
          : 'ok'
      "
    >
      <span class="cd-result-icon">
        <Icon
          :name="
            (report.dry_run && report.estimated_reclaimable_bytes != null && report.estimated_reclaimable_bytes < 512 * 1024 * 1024)
            || (!report.dry_run && report.freed_bytes < 64 * 1024 * 1024)
              ? 'alert'
              : 'check'
          "
          :size="15"
        />
      </span>
      <span class="min-w-0 flex-1 text-xs">
        <strong>
          {{
            report.dry_run
              ? (report.estimated_reclaimable_bytes != null
                  ? t(
                      `检测完成 · 预计可回收约 ${formatBytes(report.estimated_reclaimable_bytes)}`,
                      `Inspection complete · est. reclaimable ~${formatBytes(report.estimated_reclaimable_bytes)}`
                    )
                  : t("检测完成", "Inspection complete"))
              : t(`压缩完成 · 镜像实占减少 ${formatBytes(report.freed_bytes)}`, `Image allocation reduced by ${formatBytes(report.freed_bytes)}`)
          }}
        </strong>
        <span v-if="!report.dry_run" class="block">
          {{ t("宿主盘可用空间（观测值）", "Host free space (observed)") }}
          {{ report.host_free_before != null && report.host_free_after != null
             ? formatSignedBytes(report.host_free_after - report.host_free_before) : t("待核实", "Unknown") }}
        </span>
        <span v-if="inline" class="block cd-code break-all">{{ report.vhdx_path }}</span>
        <span class="block cd-code mt-0.5">
          <template v-if="report.dry_run && report.internal_used_bytes != null">
            {{ t("实占", "On-disk") }} {{ formatBytes(report.before_ondisk_bytes) }}
            · {{ t("内部已用", "Inside used") }} {{ formatBytes(report.internal_used_bytes) }}
          </template>
          <template v-else>
            {{ formatBytes(report.before_ondisk_bytes) }} → {{ formatBytes(report.after_ondisk_bytes) }}
          </template>
          <template v-if="!report.dry_run">
            · {{ report.fstrim_ran ? `fstrim + ${report.method}` : report.method }}
          </template>
          · {{ (report.elapsed_ms / 1000).toFixed(1) }}s
        </span>
        <span class="block mt-0.5" style="color: var(--cd-ink-2)">{{ wslCleanNote || report.detail }}</span>
        <details
          v-if="report.dry_run && (report.top_internal_dirs?.length || findDiskForReport()?.kind === 'wsl2')"
          class="mt-2 pt-2 border-t border-[var(--cd-border)]"
        >
          <summary class="text-[11px] font-medium cursor-pointer select-none" style="color: var(--cd-ink-2)">
            {{
              report.top_internal_dirs?.length
                ? t(`内部空间与缓存清理 (${report.top_internal_dirs.length})`, `Internal space & caches (${report.top_internal_dirs.length})`)
                : t("WSL 缓存清理", "WSL cache cleanup")
            }}
          </summary>
          <div class="mt-2 cd-content-stack gap-1">
            <div class="flex items-center justify-between gap-2 pb-1">
              <span class="text-[11px] cd-muted">
                {{ t("点击路径可打开查看，清理后再点「压缩」回收体积", "Click a path to inspect, then click Compact") }}
              </span>
              <button
                type="button"
                class="cd-button cd-button-outline cd-button-xs shrink-0"
                :disabled="loading || vhdxBusy"
                @click="cleanWslTarget('system_caches')"
              >
                {{ t("清理缓存", "Clean caches") }}
              </button>
            </div>
            <div
              v-for="item in report.top_internal_dirs ?? []"
              :key="item.path"
              class="flex items-center justify-between gap-2 text-[11px] py-1 border-t border-[var(--cd-border)]"
            >
              <button
                type="button"
                class="cd-code truncate min-w-0 flex-1 text-left hover:underline"
                :title="t('在资源管理器中查看', 'Inspect in Explorer') + ': ' + item.path"
                :disabled="loading || vhdxBusy"
                @click="openWslDir(item.path)"
              >
                {{ item.path }}
              </button>
              <strong class="cd-number shrink-0">{{ formatBytes(item.bytes) }}</strong>
              <button
                v-if="item.clean_kind === 'cache'"
                type="button"
                class="cd-button cd-button-outline cd-button-xs shrink-0"
                :disabled="loading || vhdxBusy"
                @click="cleanWslTarget('cache', item)"
              >
                {{ t("清理", "Clean") }}
              </button>
              <button
                v-else-if="item.clean_kind === 'container'"
                type="button"
                class="cd-button cd-button-outline cd-button-xs shrink-0"
                :disabled="loading || vhdxBusy"
                @click="cleanWslTarget('container_prune', item)"
              >
                {{ t("清理镜像", "Prune") }}
              </button>
              <button
                v-else-if="item.clean_kind === 'user_dir'"
                type="button"
                class="cd-button cd-button-quiet cd-button-xs shrink-0"
                style="color: var(--cd-danger-ink)"
                :disabled="loading || vhdxBusy"
                @click="cleanWslTarget('delete_dir', item)"
              >
                {{ t("删除", "Delete") }}
              </button>
            </div>
          </div>
        </details>
      </span>
    </div>

    <p v-if="loading && !selectableDisks.length" class="cd-muted text-xs py-1" role="status">
      {{ t("扫描虚拟磁盘…", "Scanning virtual disks…") }}
    </p>
    <p v-else-if="!selectableDisks.length && !error && hideHeader" class="cd-muted text-xs">
      {{ t("未检测到 .vhdx 虚拟磁盘", "No .vhdx virtual disks detected") }}
    </p>
    <div v-else-if="!selectableDisks.length && !error" class="cd-empty text-xs">
      {{ t("未检测到可压缩的虚拟磁盘 (.vhdx)", "No compactable virtual disks (.vhdx) found") }}
    </div>
    <div v-else-if="inline && selectedDisk" class="cd-control-row flex-wrap">
      <button type="button" class="cd-button cd-button-outline" :class="{ 'cd-button-xs': !!targetPath }" :disabled="loading || vhdxBusy" @click="runCompact(selectedDisk, true)">
        {{ t("检测", "Inspect") }}
      </button>
      <button type="button" class="cd-button cd-button-primary" :class="{ 'cd-button-xs': !!targetPath }" :disabled="loading || vhdxBusy" @click="runCompact(selectedDisk, false)">
        {{ t("压缩", "Compact") }}
      </button>
      <button
        v-if="targetPath"
        type="button"
        class="cd-button cd-button-quiet cd-button-xs ml-auto"
        :disabled="vhdxBusy"
        @click="emit('close')"
      >
        {{ t("收起", "Close") }}
      </button>
    </div>
    <div v-else-if="compact && disks.length" class="vhdx-drawer-list">
      <div
        v-for="disk in disks"
        :key="disk.vhdx_path"
        class="vhdx-drawer-item"
        @contextmenu="openPathMenu($event, disk.vhdx_path)"
      >
        <div class="vhdx-drawer-item-top">
          <div class="min-w-0 flex items-center gap-1.5">
            <strong class="truncate text-xs">{{ disk.label }}</strong>
            <span v-if="disk.is_sparse" class="cd-muted text-[10.5px] cd-code shrink-0">sparse</span>
            <span
              class="text-[11px] shrink-0"
              :style="{
                color: disk.is_running ? 'var(--cd-warn-ink, #b45309)' : 'var(--cd-ink-3)',
              }"
            >
              · {{ disk.is_running ? t("运行中", "Running") : t("已停止", "Stopped") }}
            </span>
          </div>
          <strong class="cd-number text-xs shrink-0">{{ formatBytes(disk.ondisk_bytes) }}</strong>
        </div>
        <div class="cd-path cd-code truncate text-[11px]" :title="disk.vhdx_path">
          {{ disk.vhdx_path }}
        </div>
        <div class="vhdx-drawer-item-foot">
          <span v-if="disk.apparent_bytes !== disk.ondisk_bytes" class="cd-muted text-[11px]">
            {{ t("逻辑", "Logical") }} {{ formatBytes(disk.apparent_bytes) }}
          </span>
          <div class="inline-flex items-center gap-1.5 ml-auto">
            <button
              type="button"
              class="cd-button cd-button-xs"
              :class="(diskReclaimable(disk) ?? 0) >= 512 * 1024 * 1024 ? 'cd-button-primary' : 'cd-button-outline'"
              :disabled="loading || vhdxBusy"
              @click="runCompact(disk, false)"
            >
              {{
                activePath === disk.vhdx_path && busyMode === "real"
                  ? t("压缩中…", "Compacting…")
                  : (diskReclaimable(disk) ?? 0) >= 512 * 1024 * 1024
                    ? t(`压缩 ~${formatBytes(diskReclaimable(disk)!)}`, `Compact ~${formatBytes(diskReclaimable(disk)!)}`)
                    : t("压缩", "Compact")
              }}
            </button>
          </div>
        </div>
      </div>
    </div>
    <table v-else-if="!inline && disks.length" class="cd-data-table cd-data-table-compact">
      <thead>
        <tr>
          <th>{{ t("实例 / 路径", "Instance / Path") }}</th>
          <th>{{ t("状态", "State") }}</th>
          <th class="cd-number">{{ t("实占", "On-disk") }}</th>
          <th class="cd-number">{{ t("操作", "Action") }}</th>
        </tr>
      </thead>
      <tbody>
        <tr
          v-for="disk in disks"
          :key="disk.vhdx_path"
          @click="selectedPath = disk.vhdx_path"
          @contextmenu="openPathMenu($event, disk.vhdx_path)"
        >
          <td class="min-w-0">
            <div class="font-medium flex items-center gap-1.5">
              <span>{{ disk.label }}</span>
              <span v-if="disk.is_sparse" class="cd-muted text-[11px] cd-code">sparse</span>
            </div>
            <div class="cd-path cd-code truncate text-[11px]" :title="disk.vhdx_path">
              {{ disk.vhdx_path }}
            </div>
          </td>
          <td class="whitespace-nowrap text-xs">
            <span
              :style="{
                color: disk.is_running ? 'var(--cd-warn-ink, #b45309)' : 'var(--cd-ink-3)',
              }"
            >
              {{ disk.is_running ? t("运行中", "Running") : t("已停止", "Stopped") }}
            </span>
          </td>
          <td class="cd-number whitespace-nowrap">
            <div class="font-medium">{{ formatBytes(disk.ondisk_bytes) }}</div>
            <div v-if="disk.apparent_bytes !== disk.ondisk_bytes" class="cd-muted text-[11px]">
              {{ t("逻辑", "Logical") }} {{ formatBytes(disk.apparent_bytes) }}
            </div>
          </td>
          <td class="cd-number whitespace-nowrap">
            <button
              type="button"
              class="cd-button cd-button-xs"
              :class="(diskReclaimable(disk) ?? 0) >= 512 * 1024 * 1024 ? 'cd-button-primary' : 'cd-button-outline'"
              :disabled="loading || vhdxBusy"
              @click="runCompact(disk, false)"
            >
              {{
                activePath === disk.vhdx_path && busyMode === "real"
                  ? t("压缩中…", "Compacting…")
                  : (diskReclaimable(disk) ?? 0) >= 512 * 1024 * 1024
                    ? t(`压缩 ~${formatBytes(diskReclaimable(disk)!)}`, `Compact ~${formatBytes(diskReclaimable(disk)!)}`)
                    : t("压缩", "Compact")
              }}
            </button>
          </td>
        </tr>
      </tbody>
    </table>
    <p v-if="disks.length && !compact && !inline" class="cd-muted text-xs cd-code">
      {{ t(`共 ${disks.length} 个虚拟磁盘，合计实占 ${formatBytes(totalOndiskBytes)}`, `${disks.length} virtual disks · ${formatBytes(totalOndiskBytes)} on disk`) }}
    </p>
  </div>
</template>
