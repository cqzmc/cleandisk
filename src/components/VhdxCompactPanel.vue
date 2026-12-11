<script lang="ts">
import { ref } from "vue";

export const vhdxBusy = ref(false);
</script>

<script setup lang="ts">
import { computed, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { containsPath, normalizePath } from "../scanInsights";
import { openPathMenu, requestConfirm } from "../uiFeedback";
import AppSelect from "./AppSelect.vue";
import Icon from "./Icon.vue";
import type { VhdxCompactReport, VhdxDiskInfo } from "../types";

const props = defineProps<{
  locale: "zh" | "en";
  compact?: boolean;
  inline?: boolean;
  open?: boolean;
  drive?: string;
  targetPath?: string;
  targetBytes?: number;
  refreshAfterRun?: () => void;
}>();

const emit = defineEmits<{
  close: [];
  "open-drawer": [];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const disks = ref<VhdxDiskInfo[]>([]);
const loading = ref(false);
const error = ref("");
const allowShutdown = ref(false);
const activePath = ref("");
const selectedPath = ref("");
const busyMode = ref<"" | "dry" | "real">("");
const report = ref<VhdxCompactReport | null>(null);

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

watch([selectedPath, allowShutdown], () => {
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

async function runCompact(disk: VhdxDiskInfo | undefined, dryRun: boolean) {
  if (!disk || vhdxBusy.value || loading.value) return;
  const shutdown = allowShutdown.value;
  if (!dryRun) {
    const running = runningDisks.value.map((instance) => instance.id).join(", ");
    const runningWarn = shutdown
      ? t(
          `文件被占用时，wsl --shutdown 会关闭所有运行中的 WSL 实例。当前检测：${running || "无"}。`,
          `If the file is in use, wsl --shutdown stops all running WSL instances. Detected: ${running || "none"}.`
        )
      : disk.is_running
        ? t("目标实例正在运行。请先关闭该实例以释放磁盘句柄。", "The target instance is running. Stop it to release the disk handle.")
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
  report.value = null;
  try {
    const res = await invoke<VhdxCompactReport>("compact_wsl_vhdx_disk", {
      vhdxPath: disk.vhdx_path,
      allowWslShutdown: shutdown,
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
    <div class="cd-control-row justify-between flex-wrap gap-2">
      <template v-if="inline && targetPath && selectedDisk">
        <span class="cd-muted text-xs truncate min-w-0 flex-1">
          {{ t("只读回收该虚拟磁盘空闲块，不改动内部文件。", "Reclaims unused blocks read-only without modifying files.") }}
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
      <div v-else-if="!inline">
        <h3 class="text-sm font-semibold" style="color: var(--cd-ink)">
          {{ t("虚拟磁盘映像 (.vhdx)", "Virtual disk images (.vhdx)") }}
        </h3>
        <p class="cd-muted text-xs mt-0.5">
          {{
            t(
              "调用系统工具以只读方式回收虚拟磁盘空闲空间。",
              "Uses built-in system tools to reclaim unused virtual disk space read-only."
            )
          }}
        </p>
      </div>
      <div class="cd-control-row shrink-0">
        <button
          v-if="inline && targetPath"
          type="button"
          class="cd-button cd-button-quiet cd-button-xs"
          :disabled="vhdxBusy"
          @click="emit('open-drawer')"
        >
          {{ t("全部虚拟磁盘", "All virtual disks") }}
        </button>
        <button
          v-if="!targetPath"
          type="button"
          class="cd-button cd-button-outline cd-button-sm"
          :disabled="loading || vhdxBusy"
          @click="refresh"
        >
          <Icon name="refresh" :size="13" :class="{ 'cd-spin': loading }" />
          {{ loading ? t("刷新中…", "Refreshing…") : t("刷新", "Refresh") }}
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
            `运行中实例：${runningDisks.map((d) => d.id).join("、")}，压缩前需释放 .vhdx 句柄。`,
            `Running: ${runningDisks.map((d) => d.id).join(", ")}. Handles must be released before compaction.`
          )
        }}
      </span>
    </div>

    <label v-if="!inline || selectedDisk" class="flex items-center gap-2 text-xs cursor-pointer select-none" style="color: var(--cd-ink-2)">
      <input v-model="allowShutdown" type="checkbox" :disabled="vhdxBusy" />
      <span>
        {{
          t(
            "占用时自动关闭虚拟子系统以释放句柄",
            "Shut down active subsystem gracefully if locked"
          )
        }}
      </span>
    </label>

    <div v-if="busyMode" class="cd-work-strip" role="status">
      <div class="flex items-center gap-2 text-xs">
        <span class="cd-spinner" aria-hidden="true" />
        <span class="font-medium truncate" style="color: var(--cd-ink)">
          {{
            busyMode === "dry"
              ? t("检测虚拟磁盘占用状态…", "Inspecting lock state…")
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
      data-kind="ok"
    >
      <span class="cd-result-icon">
        <Icon name="check" :size="15" />
      </span>
      <span class="min-w-0 flex-1 text-xs">
        <strong>
          {{
            report.dry_run
              ? t("预检完成", "Check complete")
              : t(
                  `压缩完成 · 释放 ${formatBytes(report.freed_bytes)}`,
                  `Compacted · freed ${formatBytes(report.freed_bytes)}`
                )
          }}
        </strong>
        <span v-if="inline" class="block cd-code break-all">{{ report.vhdx_path }}</span>
        <span class="block cd-code mt-0.5">
          {{ formatBytes(report.before_ondisk_bytes) }} → {{ formatBytes(report.after_ondisk_bytes) }}
          · {{ report.method }} · {{ (report.elapsed_ms / 1000).toFixed(1) }}s
        </span>
        <span class="block mt-0.5" style="color: var(--cd-ink-2)">{{ report.detail }}</span>
      </span>
    </div>

    <p v-if="loading && !selectableDisks.length" class="cd-muted text-xs py-2" role="status">
      {{ t("正在扫描虚拟磁盘…", "Scanning virtual disks…") }}
    </p>
    <div v-else-if="!selectableDisks.length && !error" class="cd-empty text-xs">
      {{ t("未发现可压缩的虚拟磁盘 (.vhdx)。", "No compactable virtual disks (.vhdx) found.") }}
    </div>
    <div v-else-if="inline && selectedDisk" class="cd-control-row flex-wrap">
      <button type="button" class="cd-button cd-button-outline" :class="{ 'cd-button-xs': !!targetPath }" :disabled="loading || vhdxBusy" @click="runCompact(selectedDisk, true)">
        {{ t("预检", "Check") }}
      </button>
      <button type="button" class="cd-button cd-button-primary" :class="{ 'cd-button-xs': !!targetPath }" :disabled="loading || vhdxBusy" @click="runCompact(selectedDisk, false)">
        {{ t("开始压缩", "Compact") }}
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
              class="cd-button cd-button-quiet cd-button-xs"
              :disabled="loading || vhdxBusy"
              @click="runCompact(disk, true)"
            >
              {{ activePath === disk.vhdx_path && busyMode === "dry" ? t("预检中…", "Checking…") : t("预检", "Check") }}
            </button>
            <button
              type="button"
              class="cd-button cd-button-outline cd-button-xs"
              :disabled="loading || vhdxBusy"
              @click="runCompact(disk, false)"
            >
              {{ activePath === disk.vhdx_path && busyMode === "real" ? t("压缩中…", "Compacting…") : t("压缩", "Compact") }}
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
            <div class="inline-flex items-center gap-1.5">
              <button
                type="button"
                class="cd-button cd-button-quiet cd-button-xs"
                :disabled="loading || vhdxBusy"
                @click="runCompact(disk, true)"
              >
                {{ activePath === disk.vhdx_path && busyMode === "dry" ? t("预检中…", "Checking…") : t("预检", "Check") }}
              </button>
              <button
                type="button"
                class="cd-button cd-button-outline cd-button-xs"
                :disabled="loading || vhdxBusy"
                @click="runCompact(disk, false)"
              >
                {{ activePath === disk.vhdx_path && busyMode === "real" ? t("压缩中…", "Compacting…") : t("压缩", "Compact") }}
              </button>
            </div>
          </td>
        </tr>
      </tbody>
    </table>
    <p v-if="disks.length && !compact && !inline" class="cd-muted text-xs cd-code">
      {{ t(`共 ${disks.length} 个虚拟磁盘，合计实占 ${formatBytes(totalOndiskBytes)}`, `${disks.length} virtual disks · ${formatBytes(totalOndiskBytes)} on disk`) }}
    </p>
  </div>
</template>
