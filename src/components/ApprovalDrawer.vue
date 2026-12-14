<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { formatBytes } from "../format";
import VolumeSpaceSummary from "./VolumeSpaceSummary.vue";
import { normalizePath } from "../scanInsights";
import { openPathMenu } from "../uiFeedback";
import Icon from "./Icon.vue";
import AppSelect from "./AppSelect.vue";
import RightDrawer from "./RightDrawer.vue";
import type {
  CleanPlan,
  CleanupExecProgress,
  PlanExecutionResult,
  VaultMode,
  VolumeInfo,
} from "../types";

const props = defineProps<{
  plan: CleanPlan | null;
  volumes: VolumeInfo[];
  locale: "zh" | "en";
  defaultTrack: VaultMode;
  defaultCoolingHours: number;
  hiddenPathCount?: number;
}>();
const emit = defineEmits<{ close: []; executed: [result: PlanExecutionResult]; "open-recovery": [result: PlanExecutionResult] }>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const isOpen = computed(() => props.plan !== null);
const activePlan = ref<CleanPlan | null>(props.plan);
const sourceDrives = computed(
  () => new Set((activePlan.value?.actions_preview ?? []).map((item) => normalizePath(item.path).slice(0, 2)))
);
const LOW_SPACE_BYTES = 10 * 1024 * 1024 * 1024; // 10 GiB
const crossVolumes = computed(() =>
  props.volumes.filter(
    (volume) =>
      volume.drive_type === "Fixed" && !sourceDrives.value.has(normalizePath(volume.root))
  )
);
const lowSpaceSourceVolume = computed(
  () =>
    props.volumes.find(
      (volume) =>
        sourceDrives.value.has(normalizePath(volume.root)) &&
        (volume.free_bytes < LOW_SPACE_BYTES || volume.free_percent < 8)
    ) ?? null
);
const recommendedCrossVolume = computed(() => {
  const minRequired = Math.max(activePlan.value?.total_bytes ?? 0, LOW_SPACE_BYTES);
  const ntfsCandidates = crossVolumes.value
    .filter(
      (volume) =>
        volume.filesystem.toUpperCase() === "NTFS" && volume.free_bytes >= minRequired
    )
    .sort((a, b) => b.free_bytes - a.free_bytes);
  return ntfsCandidates[0] ?? null;
});
const showLowSpaceGuide = computed(
  () =>
    trackMode.value !== "cross_volume" &&
    trackMode.value !== "permanent_delete" &&
    lowSpaceSourceVolume.value !== null &&
    recommendedCrossVolume.value !== null
);
function switchToRecommendedCrossVault() {
  if (!recommendedCrossVolume.value) return;
  trackMode.value = "cross_volume";
  crossVaultDrive.value = recommendedCrossVolume.value.root;
}
const trackMode = ref<VaultMode>(props.defaultTrack);
const crossVaultDrive = ref("");
const coolingHours = ref(props.defaultCoolingHours);
const coolingOptions = computed(() =>
  [...new Set([24, 72, 168, 336, props.defaultCoolingHours])].sort((a, b) => a - b)
);
const crossVolumeOptions = computed(() =>
  crossVolumes.value.length
    ? crossVolumes.value.map((volume) => ({
        value: volume.root,
        label: `${volume.root} · ${formatBytes(volume.free_bytes)} ${t("可用", "free")}`,
      }))
    : [{ value: "", label: t("无可用目标磁盘", "No other drive available"), disabled: true }]
);
const coolingSelectOptions = computed(() =>
  coolingOptions.value.map((hours) => ({
    value: hours,
    label: hours % 24 === 0 ? hours / 24 + t(" 天", " days") : hours + t(" 小时", " hours"),
  }))
);
const running = ref(false);
const runningDry = ref(false);
const rollingBack = ref(false);
const error = ref("");
const restored = ref("");
const result = ref<PlanExecutionResult | null>(null);
const showDetails = ref(false);
const restoreFailures = ref<string[]>([]);
const execProgress = ref<CleanupExecProgress | null>(null);
const elapsedMs = ref(0);
let tickTimer: number | null = null;
let unlistenExec: UnlistenFn | null = null;

watch(
  () => props.plan,
  (nextPlan) => {
    if (!nextPlan) return;
    activePlan.value = nextPlan;
    trackMode.value = props.defaultTrack;
    coolingHours.value = props.defaultCoolingHours;
    crossVaultDrive.value = "";
    running.value = false;
    runningDry.value = false;
    rollingBack.value = false;
    error.value = "";
    restored.value = "";
    result.value = null;
    showDetails.value = false;
    restoreFailures.value = [];
    execProgress.value = null;
  }
);

watch(crossVolumes, (vols) => {
  if (!vols.some((v) => v.root === crossVaultDrive.value)) {
    crossVaultDrive.value = "";
  }
});

const finished = computed(() => result.value !== null && !result.value.dry_run);
const plannedBytes = computed(() =>
  result.value?.dry_run ? result.value.total_bytes_processed : activePlan.value?.total_bytes ?? 0
);
const destinationLabel = computed(() =>
  trackMode.value === "cross_volume"
    ? normalizePath(crossVaultDrive.value).toUpperCase()
    : [...sourceDrives.value].join(" / ").toUpperCase()
);
watch([activePlan, trackMode, crossVaultDrive, coolingHours], () => {
  if (result.value?.dry_run) result.value = null;
  if (executable.value) void execute(true);
});
const executable = computed(
  () =>
    !running.value &&
    !rollingBack.value &&
    !finished.value &&
    (activePlan.value?.actions_preview.length ?? 0) > 0 &&
    (trackMode.value !== "cross_volume" || !!crossVaultDrive.value)
);
const readyToMove = computed(() =>
  Boolean(result.value?.dry_run && result.value.preflight_token && result.value.total_moved_items > 0)
);
const drawerTitle = computed(() =>
  running.value
    ? runningDry.value
      ? t("正在模拟预检", "Running dry run")
      : t("正在安全清理", "Cleaning safely")
    : finished.value
      ? t("处理结果", "Cleanup results")
      : t("确认清理方案", "Review cleanup")
);
const drawerSubtitle = computed(() =>
  activePlan.value
    ? `${activePlan.value.actions_preview.length} ${t("个路径", "paths")} · ${t("预计处理", "Planned")} ${formatBytes(activePlan.value.total_bytes)}`
    : ""
);
const options: Array<{ mode: VaultMode; zh: string; en: string }> = [
  { mode: "same_volume", zh: "同盘隔离区", en: "Same-drive vault" },
  { mode: "cross_volume", zh: "跨盘隔离区", en: "Cross-drive vault" },
  { mode: "recycle_bin", zh: "系统回收站", en: "Recycle Bin" },
  { mode: "permanent_delete", zh: "永久性删除", en: "Permanent delete" },
];

const steps = computed(() => {
  if (runningDry.value) {
    return [
      { id: "verify", zh: "校验方案签名", en: "Verify plan" },
      { id: "lock_check", zh: "检测文件占用", en: "Check locks" },
    ];
  }
  return [
    { id: "verify", zh: "校验签名", en: "Verify" },
    { id: "lock_check", zh: "占用检测", en: "Lock check" },
    {
      id: "moving",
      zh:
        trackMode.value === "permanent_delete"
          ? "永久性删除"
          : trackMode.value === "recycle_bin"
            ? "移入回收站"
            : "安全隔离",
      en:
        trackMode.value === "permanent_delete"
          ? "Delete"
          : trackMode.value === "recycle_bin"
            ? "Recycle"
            : "Vault move",
    },
    { id: "health_check", zh: "完整性校验", en: "Integrity check" },
  ];
});

const activeStepIdx = computed(() => {
  const phase = execProgress.value?.phase ?? "verify";
  if (phase === "done") return steps.value.length;
  const idx = steps.value.findIndex((s) => s.id === phase);
  return idx >= 0 ? idx : 0;
});

const execPercent = computed(() => {
  const p = execProgress.value;
  if (!p) return 10;
  if (p.phase === "done") return 100;
  if (p.phase === "verify") return 14;
  if (p.phase === "lock_check") {
    const ratio = p.total_actions > 0 ? p.completed_actions / p.total_actions : 0;
    return Math.round(18 + ratio * (runningDry.value ? 72 : 34));
  }
  if (p.phase === "moving") return 74;
  if (p.phase === "health_check") return 92;
  return 20;
});

const phaseHeadline = computed(() => {
  if (rollingBack.value) return t("正在还原文件…", "Restoring…");
  const phase = execProgress.value?.phase ?? "verify";
  if (phase === "verify") return t("校验方案与保护规则…", "Verifying plan…");
  if (phase === "lock_check")
    return runningDry.value
      ? t("模拟预检：检测文件占用…", "Dry run: checking file locks…")
      : t("检测文件占用…", "Checking file locks…");
  if (phase === "moving")
    return trackMode.value === "permanent_delete"
      ? t("永久性删除中…", "Permanently deleting…")
      : trackMode.value === "recycle_bin"
        ? t("移入回收站…", "Moving to Recycle Bin…")
        : t("移入隔离区…", "Moving to vault…");
  if (phase === "health_check") return t("应用完整性检查…", "Checking app integrity…");
  return t("即将完成…", "Finalizing…");
});

const elapsedText = computed(() => `${(elapsedMs.value / 1000).toFixed(1)}s`);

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

onMounted(async () => {
  try {
    unlistenExec = await listen<CleanupExecProgress>("cleanup-exec-progress", (ev) => {
      execProgress.value = ev.payload;
    });
  } catch {}
});

onUnmounted(() => {
  stopClock();
  unlistenExec?.();
});

function close() {
  if (!running.value && !rollingBack.value) emit("close");
}

async function execute(dryRun: boolean) {
  if (!executable.value || !activePlan.value || (!dryRun && !readyToMove.value)) return;
  const planToRun = activePlan.value;
  running.value = true;
  runningDry.value = dryRun;
  execProgress.value = {
    phase: "verify",
    completed_actions: 0,
    total_actions: planToRun.actions_preview.length,
    moved_items: 0,
    bytes_processed: 0,
    current_path: "",
    dry_run: dryRun,
  };
  error.value = "";
  startClock();
  try {
    const report = await invoke<PlanExecutionResult>("execute_cleanup_plan", {
      request: {
        plan: planToRun,
        approval_hash: planToRun.approval_hash,
        track_mode: trackMode.value,
        cross_vault_drive: trackMode.value === "cross_volume" ? crossVaultDrive.value : null,
        cooling_hours: coolingHours.value,
        dry_run: dryRun,
        expected_preflight: dryRun ? null : result.value?.preflight_token,
      },
    });
    result.value = report;
    if (!dryRun) emit("executed", report);
  } catch (e) {
    error.value = String(e);
    if (!dryRun) result.value = null;
  } finally {
    running.value = false;
    stopClock();
  }
}

async function restore() {
  if (!result.value || rollingBack.value || restored.value) return;
  rollingBack.value = true;
  error.value = "";
  restoreFailures.value = [];
  startClock();
  try {
    const report = await invoke<{ restored_items: number; failed_items: number; errors?: string[] }>(
      "rollback_vault_session",
      {
        sessionId: result.value.session_id,
        itemIds: null,
      }
    );
    const label = t(
      "已还原 " + report.restored_items + " 项",
      "Restored " + report.restored_items + " items"
    );
    if (report.failed_items)
      error.value =
        label + t(" · 失败 " + report.failed_items + " 项", " · Failed " + report.failed_items);
    else restored.value = label;
    restoreFailures.value = report.errors ?? [];
    emit("executed", result.value);
  } catch (e) {
    error.value = String(e);
  } finally {
    rollingBack.value = false;
    stopClock();
  }
}
</script>

<template>
  <RightDrawer
    :open="isOpen"
    :title="drawerTitle"
    :subtitle="drawerSubtitle"
    :locale="locale"
    :closable="!running && !rollingBack"
    @close="close"
  >
    <template v-if="activePlan">
      <!-- Live Interactive Execution / Rollback Stage -->
      <div v-if="running || rollingBack" class="cd-work-panel cd-work-panel-active" role="status">
        <div class="cd-work-head">
          <div class="cd-radar" aria-hidden="true">
            <span class="cd-radar-ring" />
            <span class="cd-radar-ring cd-radar-ring-delay" />
            <span class="cd-radar-core">
              <Icon :name="rollingBack ? 'refresh' : 'shield'" :size="16" :class="{ 'cd-spin': rollingBack }" />
            </span>
          </div>
          <div class="min-w-0 flex-1">
            <div class="cd-work-title">{{ phaseHeadline }}</div>
            <div class="cd-work-sub cd-code truncate" :title="execProgress?.current_path || ''">
              {{
                execProgress?.current_path || t("安全校验已启用，自动跳过占用文件", "Safety checks active; locked files skipped")
              }}
            </div>
          </div>
          <span class="cd-work-timer cd-code">{{ elapsedText }}</span>
        </div>

        <div class="cd-progress-track">
          <div
            class="cd-progress-fill"
            :class="{ 'cd-progress-indeterminate': rollingBack }"
            :style="rollingBack ? undefined : { width: `${execPercent}%` }"
          />
        </div>

        <ol v-if="!rollingBack" class="cd-stepper">
          <li
            v-for="(step, idx) in steps"
            :key="step.id"
            :data-state="idx < activeStepIdx ? 'done' : idx === activeStepIdx ? 'active' : 'todo'"
          >
            <span class="cd-step-dot">
              <Icon v-if="idx < activeStepIdx" name="check" :size="10" />
              <span v-else>{{ idx + 1 }}</span>
            </span>
            <span>{{ t(step.zh, step.en) }}</span>
          </li>
        </ol>

        <div v-if="execProgress && !rollingBack" class="cd-work-stats cd-code">
          <span>
            {{ t("路径进度", "Paths") }}
            <strong>{{ Math.min(execProgress.completed_actions, execProgress.total_actions) }}/{{ execProgress.total_actions }}</strong>
          </span>
          <span v-if="execProgress.moved_items > 0">
            {{ runningDry ? t("符合条件", "Eligible") : t("已排队/处理", "Processed") }}
            <strong>{{ execProgress.moved_items.toLocaleString() }} {{ t("项", "items") }}</strong>
          </span>
          <span v-if="execProgress.bytes_processed > 0">
            {{ t("体积", "Size") }}
            <strong>{{ formatBytes(execProgress.bytes_processed) }}</strong>
          </span>
        </div>
      </div>

      <template v-if="!finished && !running">
        <div
          v-if="showLowSpaceGuide && lowSpaceSourceVolume && recommendedCrossVolume"
          class="cd-result-banner"
          role="status"
          data-kind="warn"
        >
          <span class="cd-result-icon">
            <Icon name="alert" :size="16" />
          </span>
          <span class="min-w-0 flex-1 text-xs leading-relaxed">
            <strong>{{ t("原盘可用空间不足", "Source drive space is low") }}</strong>
            <span class="block mt-0.5">
              {{
                t(
                  `${lowSpaceSourceVolume.root.replace("\\", "")} 仅余 ${formatBytes(lowSpaceSourceVolume.free_bytes)}，建议改用跨盘隔离以立即释放原盘空间。`,
                  `${lowSpaceSourceVolume.root.replace("\\", "")} has ${formatBytes(lowSpaceSourceVolume.free_bytes)} free. Use cross-drive vault to free source space immediately.`
                )
              }}
            </span>
          </span>
          <button
            type="button"
            class="cd-button cd-button-outline cd-button-sm shrink-0"
            @click="switchToRecommendedCrossVault"
          >
            {{
              t(
                `切换至 ${recommendedCrossVolume.root.replace("\\", "")}`,
                `Use ${recommendedCrossVolume.root.replace("\\", "")}`
              )
            }}
          </button>
        </div>
        <fieldset class="approval-destinations" :disabled="running">
          <legend>{{ t("隔离去向", "Destination") }}</legend>
          <label v-for="option in options" :key="option.mode">
            <input
              v-model="trackMode"
              type="radio"
              name="cleanup-destination"
              :value="option.mode"
              :disabled="option.mode === 'cross_volume' && !crossVolumes.length"
            />
            <span>{{ t(option.zh, option.en) }}</span>
          </label>
        </fieldset>
        <div v-if="trackMode === 'same_volume' || trackMode === 'cross_volume'" class="cd-control-row">
          <div v-if="trackMode === 'cross_volume'" class="cd-inline-field">
            <span>{{ t("目标磁盘", "Vault drive") }}</span>
            <AppSelect
              v-model="crossVaultDrive"
              :options="crossVolumeOptions"
              :disabled="running || !crossVolumes.length"
              :aria-label="t('目标磁盘', 'Vault drive')"
            />
          </div>
          <div class="cd-inline-field">
            <span>{{ t("清空冷却期", "Cooldown before emptying") }}</span>
            <AppSelect
              v-model="coolingHours"
              :options="coolingSelectOptions"
              :disabled="running"
              :aria-label="t('清空冷却期', 'Cooldown before emptying')"
            />
          </div>
        </div>
        <div
          v-if="trackMode === 'permanent_delete'"
          class="cd-result-banner"
          role="alert"
          data-kind="warn"
        >
          <span class="cd-result-icon">
            <Icon name="alert" :size="15" />
          </span>
          <span class="min-w-0 flex-1 text-xs leading-relaxed">
            <strong>{{ t("不可撤销模式", "Irreversible deletion") }}</strong>
            <span class="block mt-0.5">
              {{
                t(
                  "直接永久删除目标文件并立即释放磁盘空间，无法通过回收站或隔离区还原（仍执行保护规则与占用校验）。",
                  "Permanently deletes targets for immediate free space without Recycle Bin or vault recovery (safety & lock checks still apply)."
                )
              }}
            </span>
          </span>
        </div>
        <dl class="cd-space-summary">
          <div>
            <dt>{{ t("原盘即时释放", "Immediate savings") }}</dt>
            <dd>
              {{
                trackMode === "permanent_delete"
                  ? formatBytes(plannedBytes)
                  : trackMode === "cross_volume"
                    ? t("预检后计算", "Pending")
                    : "0 B"
              }}
            </dd>
          </div>
          <div>
            <dt>
              {{
                trackMode === "permanent_delete"
                  ? t("直接删除", "Direct delete")
                  : `${t("预计移入", "Transfer size")} ${destinationLabel}`
              }}
            </dt>
            <dd>{{ formatBytes(plannedBytes) }}</dd>
          </div>
          <div>
            <dt>{{ t("清空后释放", "After purge") }}</dt>
            <dd>
              {{
                trackMode === "cross_volume" || trackMode === "permanent_delete"
                  ? "0 B"
                  : t("清空后计入", "On purge")
              }}
            </dd>
          </div>
        </dl>
        <p v-if="trackMode !== 'permanent_delete'" class="cd-muted">
          {{ trackMode === 'same_volume'
            ? t("移入同盘隔离区，清空前可随时还原，清空后释放空间。", "Moves to same-drive vault; restorable until purged.")
            : trackMode === 'cross_volume'
              ? t("转存至目标盘后即释放原盘空间，清空前可随时还原。", "Frees source space after transfer; restorable until purged.")
              : t("移入系统回收站，清空后释放空间。", "Moves to Recycle Bin; space frees on empty.") }}
        </p>
        <p v-if="hiddenPathCount" class="cd-inline-note" role="status">
          {{ t(`含 ${hiddenPathCount} 个筛选外路径，请核对下方清单。`,
            `Includes ${hiddenPathCount} filtered-out paths; review below.`) }}
        </p>
        <div class="approval-paths">
          <div
            v-for="action in activePlan.actions_preview"
            :key="action.rule_id + action.path"
            @contextmenu="openPathMenu($event, action.path)"
          >
            <span class="cd-code truncate" :title="action.path">{{ action.path }}</span>
            <strong class="cd-number">{{ formatBytes(action.estimated_bytes) }}</strong>
          </div>
        </div>
      </template>

      <p v-if="error" class="cd-error break-all" role="alert">{{ error }}</p>

      <div v-if="result && !running" class="cd-content-stack approval-result">
        <div
          class="cd-result-banner"
          role="status"
          :data-kind="result.rollback_recommended || result.total_unverified_items || result.total_skipped_items || !result.total_moved_items ? 'warn' : 'ok'"
        >
          <span class="cd-result-icon cd-pop-in">
            <Icon :name="result.rollback_recommended ? 'alert' : 'check'" :size="16" />
          </span>
          <span class="min-w-0 flex-1">
            <strong>
              {{
                result.dry_run
                  ? t("模拟预检完成", "Dry run complete")
                  : result.rollback_recommended
                    ? t("检测到应用异常，建议还原", "App issue detected — consider restoring")
                    : (result.total_unverified_items ?? 0) > 0
                      ? t("部分结果待核对", "Needs verification")
                      : !result.total_moved_items
                        ? t("未处理任何项目", "No items processed")
                        : result.total_skipped_items
                          ? t("部分完成", "Partially complete")
                          : t("清理完成", "Cleanup complete")
              }}
            </strong>
            <small class="block cd-code">
                {{ result.dry_run
                  ? t("预计处理", "Eligible")
                  : result.track_mode === "permanent_delete"
                    ? t("已永久删除", "Deleted")
                    : result.track_mode === "recycle_bin"
                      ? t("已移入回收站", "Recycled")
                      : t("已隔离", "Quarantined") }}
                {{ result.total_moved_items.toLocaleString() }} {{ t("项", "items") }} ·
                {{ (result.track_mode === "recycle_bin" || result.track_mode === "permanent_delete") && !result.dry_run ? t("估算体积", "Estimated size") + " " : "" }}
                {{ formatBytes(result.total_bytes_processed) }} ·
              {{ t("跳过", "Skipped") }} {{ result.total_skipped_items }}
              <template v-if="result.total_unverified_items">
                · {{ t("待核对", "Unverified") }} {{ result.total_unverified_items }}
              </template>
            </small>
          </span>
          <button
            v-if="
              !result.dry_run &&
              result.track_mode !== 'recycle_bin' &&
              result.track_mode !== 'permanent_delete' &&
              result.total_moved_items > 0 &&
              !restored
            "
            class="cd-button cd-button-outline cd-button-sm"
            :disabled="rollingBack"
            @click="restore"
          >
            {{ rollingBack ? t("还原中…", "Restoring…") : t("撤销还原", "Restore") }}
          </button>
        </div>
        <p v-if="restored" class="cd-inline-note" role="status">
          <Icon name="check" :size="14" />{{ restored }}
        </p>
        <ul v-if="restoreFailures.length" class="cd-muted break-all">
          <li v-for="(failure, index) in restoreFailures" :key="index">{{ failure }}</li>
        </ul>
        <VolumeSpaceSummary :result="result" :locale="locale" />
        <button
          v-if="result.details.length"
          class="cd-button cd-button-outline cd-button-sm justify-self-start"
          :aria-expanded="showDetails"
          @click="showDetails = !showDetails"
        >
          {{ showDetails ? t("收起明细", "Hide details") : t("查看明细", "View details") }}
        </button>
        <div v-if="showDetails" class="approval-paths">
          <div
            v-for="item in result.details"
            :key="item.rule_id + item.path"
            @contextmenu="openPathMenu($event, item.path)"
          >
            <span class="min-w-0">
              <span class="cd-path truncate" :title="item.path">{{ item.path }}</span>
              <small>{{ item.detail }}</small>
            </span>
            <span class="cd-number">
              {{ item.status === "queued" ? t("计划 ", "Planned ") : "" }}{{ formatBytes(item.bytes_processed) }}
            </span>
          </div>
          <p v-for="(reason, index) in result.skipped_reasons" :key="index" class="cd-muted break-all">{{ reason }}</p>
        </div>
      </div>
    </template>

    <template #footer>
      <button
        class="cd-button cd-button-quiet"
        :disabled="running || rollingBack"
        @click="close"
      >
        {{ finished ? t("完成", "Done") : t("取消", "Cancel") }}
      </button>
      <template v-if="!finished">
        <button
          class="cd-button cd-button-outline"
          :disabled="!executable"
          @click="execute(true)"
        >
          {{ running && runningDry ? t("预检中…", "Checking…") : t("模拟预检", "Dry run") }}
        </button>
        <button
          class="cd-button"
          :class="trackMode === 'permanent_delete' ? 'cd-button-danger' : 'cd-button-primary'"
          :disabled="!executable || !readyToMove"
          @click="execute(false)"
        >
          <span v-if="running && !runningDry" class="cd-spinner cd-spinner-invert" aria-hidden="true" />
          {{ running && !runningDry
            ? t("处理中…", "Processing…")
            : trackMode === "permanent_delete"
              ? t("确认永久删除", "Permanently delete")
              : trackMode === "recycle_bin"
                ? t("移入回收站", "Move to Recycle Bin")
                : trackMode === "cross_volume"
                  ? t(`隔离到 ${destinationLabel}`, `Quarantine on ${destinationLabel}`)
                  : t("移入同盘隔离区", "Move to same-drive vault") }}
        </button>
      </template>
      <button v-else-if="result && result.track_mode !== 'permanent_delete' && (result.total_moved_items > 0 || result.vault_root)" type="button"
        class="cd-button cd-button-primary" :disabled="rollingBack" @click="emit('open-recovery', result)">
        {{ t("查看记录", "View history") }}
      </button>
    </template>
  </RightDrawer>
</template>
