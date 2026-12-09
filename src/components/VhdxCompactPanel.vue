<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { openPathMenu } from "../uiFeedback";
import Icon from "./Icon.vue";
import type { VhdxCompactReport, VhdxDiskInfo } from "../types";

const props = defineProps<{
  locale: "zh" | "en";
  compact?: boolean;
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const disks = ref<VhdxDiskInfo[]>([]);
const loading = ref(false);
const error = ref("");
const allowShutdown = ref(false);
const activePath = ref("");
const busyMode = ref<"" | "dry" | "real">("");
const report = ref<VhdxCompactReport | null>(null);

const runningDisks = computed(() => disks.value.filter((d) => d.is_running));
const totalOndiskBytes = computed(() => disks.value.reduce((s, d) => s + d.ondisk_bytes, 0));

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

async function runCompact(disk: VhdxDiskInfo, dryRun: boolean) {
  if (busyMode.value) return;
  if (!dryRun) {
    const runningHint = runningDisks.value.length
      ? t(
          `\n运行中实例：${runningDisks.value.length} 个。若已勾选自动关闭，将执行 wsl --shutdown 释放句柄（不强杀进程）。`,
          `\n${runningDisks.value.length} running instance(s). wsl --shutdown will release handles if enabled (never force-killed).`
        )
      : "";
    const ok = window.confirm(
      t(
        `确认压缩虚拟磁盘？\n${disk.vhdx_path}\n方式：系统工具只读压缩，不改动内部文件。${runningHint}`,
        `Compact this virtual disk?\n${disk.vhdx_path}\nMethod: read-only compaction using system tools; internal files are preserved.${runningHint}`
      )
    );
    if (!ok) return;
  }
  activePath.value = disk.vhdx_path;
  busyMode.value = dryRun ? "dry" : "real";
  error.value = "";
  report.value = null;
  try {
    const res = await invoke<VhdxCompactReport>("compact_wsl_vhdx_disk", {
      vhdxPath: disk.vhdx_path,
      allowWslShutdown: allowShutdown.value,
      dryRun,
    });
    report.value = res;
    if (!dryRun) {
      await refresh();
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    busyMode.value = "";
    activePath.value = "";
  }
}

onMounted(() => {
  void refresh();
});
</script>

<template>
  <div class="cd-content-stack">
    <div class="cd-control-row justify-between flex-wrap gap-2">
      <div>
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
      <button
        type="button"
        class="cd-button cd-button-outline cd-button-sm"
        :disabled="loading || !!busyMode"
        @click="refresh"
      >
        <Icon name="refresh" :size="13" :class="{ 'cd-spin': loading }" />
        {{ loading ? t("刷新中…", "Refreshing…") : t("刷新", "Refresh") }}
      </button>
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

    <label class="flex items-center gap-2 text-xs cursor-pointer select-none" style="color: var(--cd-ink-2)">
      <input v-model="allowShutdown" type="checkbox" :disabled="!!busyMode" />
      <span>
        {{
          t(
            "占用时优雅关闭虚拟子系统以释放句柄（不强杀进程）",
            "Gracefully shut down active subsystem if locked (never force-kills)"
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
              ? t("试运行检测完成", "Dry run complete")
              : t(
                  `压缩完成 · 释放 ${formatBytes(report.freed_bytes)}`,
                  `Compacted · freed ${formatBytes(report.freed_bytes)}`
                )
          }}
        </strong>
        <span class="block cd-code mt-0.5">
          {{ formatBytes(report.before_ondisk_bytes) }} → {{ formatBytes(report.after_ondisk_bytes) }}
          · {{ report.method }} · {{ (report.elapsed_ms / 1000).toFixed(1) }}s
        </span>
        <span class="block mt-0.5" style="color: var(--cd-ink-2)">{{ report.detail }}</span>
      </span>
    </div>

    <p v-if="loading && !disks.length" class="cd-muted text-xs py-2" role="status">
      {{ t("正在扫描虚拟磁盘…", "Scanning virtual disks…") }}
    </p>
    <div v-else-if="!disks.length" class="cd-empty text-xs">
      {{ t("未发现可压缩的虚拟磁盘 (.vhdx)。", "No compactable virtual disks (.vhdx) found.") }}
    </div>
    <table v-else class="cd-data-table cd-data-table-compact">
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
          @contextmenu="openPathMenu($event, disk.vhdx_path, { inDialog: compact })"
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
                :disabled="!!busyMode"
                @click="runCompact(disk, true)"
              >
                {{ activePath === disk.vhdx_path && busyMode === "dry" ? t("检测中…", "Checking…") : t("检测", "Dry run") }}
              </button>
              <button
                type="button"
                class="cd-button cd-button-outline cd-button-xs"
                :disabled="!!busyMode"
                @click="runCompact(disk, false)"
              >
                {{ activePath === disk.vhdx_path && busyMode === "real" ? t("压缩中…", "Compacting…") : t("压缩", "Compact") }}
              </button>
            </div>
          </td>
        </tr>
      </tbody>
    </table>
    <p v-if="disks.length && !compact" class="cd-muted text-xs cd-code">
      {{ t(`共 ${disks.length} 个虚拟磁盘，合计实占 ${formatBytes(totalOndiskBytes)}`, `${disks.length} virtual disks · ${formatBytes(totalOndiskBytes)} on disk`) }}
    </p>
  </div>
</template>
