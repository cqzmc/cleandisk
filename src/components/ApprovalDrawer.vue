<script setup lang="ts">
import { checkedCleanup, CleanupCheckError } from "../checkedCleanup";
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { formatBytes, formatSignedBytes } from "../format";
import VolumeSpaceSummary from "./VolumeSpaceSummary.vue";
import { normalizePath } from "../scanInsights";
import { estimatedSelection } from "../cleanupSelection";
import { openPathMenu, pushToast } from "../uiFeedback";
import Icon from "./Icon.vue";
import AppSelect from "./AppSelect.vue";
import RightDrawer from "./RightDrawer.vue";
import {
  assessCandidatesWithAi,
  impactVerdictMeta,
  summarizeImpactToast,
  type CandidateImpactInput,
  type CandidateImpactResult,
} from "../aiImpact";
import type {
  CandidateMatch,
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
  candidates?: CandidateMatch[];
  aiEndpoint?: string;
  aiModel?: string;
  aiApiKey?: string;
}>();
const emit = defineEmits<{
  close: [];
  executed: [result: PlanExecutionResult];
  "open-recovery": [result: PlanExecutionResult];
  "update:defaultTrack": [mode: VaultMode];
  "configure-ai": [];
}>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const isOpen = computed(() => props.plan !== null);
const activePlan = ref<CleanPlan | null>(props.plan);
const selectionBytes = computed(() => estimatedSelection(activePlan.value?.actions_preview ?? []));
const sourceDrives = computed(
  () => new Set((activePlan.value?.actions_preview ?? []).map((item) => normalizePath(item.path).slice(0, 2)))
);
const LOW_SPACE_BYTES = 10 * 1024 * 1024 * 1024; // 10 GiB
const crossVolumes = computed(() =>
  props.volumes.filter(
    (volume) =>
      volume.drive_type === "Fixed" && volume.filesystem.toUpperCase() === "NTFS" && !sourceDrives.value.has(normalizePath(volume.root))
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
  const bytes = selectionBytes.value;
  const minRequired = bytes + Math.max(Math.floor(bytes / 20), 64 * 1024 * 1024);
  const ntfsCandidates = crossVolumes.value
    .filter(volume => volume.free_bytes >= minRequired)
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
const trackMode = ref<VaultMode>(props.defaultTrack);
const crossVaultDrive = ref("");
const coolingHours = ref(props.defaultCoolingHours);
function ensureCrossVaultDrive() {
  if (trackMode.value !== "cross_volume") return;
  if (crossVaultDrive.value && crossVolumes.value.some((v) => v.root === crossVaultDrive.value)) {
    return;
  }
  const preferred = recommendedCrossVolume.value ?? crossVolumes.value[0];
  crossVaultDrive.value = preferred?.root ?? "";
}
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
const cancelling = ref(false);
const rollingBack = ref(false);
const error = ref("");
const checkProblems = ref<CleanupCheckError["problems"]>([]);
const excludedCount = computed(() =>
  (props.plan?.actions_preview.length ?? 0) - (activePlan.value?.actions_preview.length ?? 0));
const restored = ref("");
const result = ref<PlanExecutionResult | null>(null);
const showDetails = ref(false);
const restoreFailures = ref<string[]>([]);
const execProgress = ref<CleanupExecProgress | null>(null);
const elapsedMs = ref(0);
const aiImpactBusy = ref(false);
const aiImpactError = ref("");
const aiImpactResults = ref<Record<string, CandidateImpactResult>>({});
const aiImpactProgress = ref({ done: 0, total: 0 });
let aiImpactSeq = 0;
let aiImpactAbortCtrl: AbortController | null = null;

function cancelPlanAiImpact() {
  aiImpactAbortCtrl?.abort();
}

const riskyPlanItems = computed<CandidateImpactInput[]>(() => {
  const actions = activePlan.value?.actions_preview ?? [];
  if (!actions.length) return [];
  const candById = new Map<string, CandidateMatch>(
    (props.candidates ?? []).map((c) => [c.rule_id, c])
  );
  const grouped = new Map<string, CandidateImpactInput>();
  for (const act of actions) {
    if (act.tier === "L4") continue;
    const matched = candById.get(act.rule_id);
    const existing = grouped.get(act.rule_id);
    if (existing) {
      existing.size_bytes += act.estimated_bytes;
      existing.files += act.estimated_files;
      if (!existing.paths.includes(act.path)) existing.paths.push(act.path);
    } else {
      grouped.set(act.rule_id, {
        key: act.rule_id,
        rule_id: act.rule_id,
        name: matched
          ? props.locale === "zh"
            ? matched.name_zh
            : matched.name_en
          : act.rule_id,
        description: matched
          ? props.locale === "zh"
            ? matched.description_zh
            : matched.description_en
          : props.locale === "zh"
            ? "用户勾选的规则外或中/高风险清理目录"
            : "Selected medium/high-risk or unruled review path",
        tier: act.tier,
        category: matched?.category ?? "desktop_app",
        action: act.action,
        rebuild_cost: matched?.rebuild_cost ?? "lossy",
        size_bytes: act.estimated_bytes,
        files: act.estimated_files,
        paths: [act.path],
        min_age_days: act.min_age_days,
        need_admin: act.need_admin,
        required_closed_processes: act.required_closed_processes ?? [],
      });
    }
  }
  return [...grouped.values()].sort((a, b) => b.size_bytes - a.size_bytes);
});

const hasAiImpactResults = computed(() => Object.keys(aiImpactResults.value).length > 0);

async function runPlanAiImpact() {
  if (aiImpactBusy.value || !riskyPlanItems.value.length) return;
  const endpoint = (props.aiEndpoint ?? "").trim();
  const model = (props.aiModel ?? "").trim();
  const apiKey = (props.aiApiKey ?? "").trim();
  if (!endpoint || !model || !apiKey) {
    emit("configure-ai");
    return;
  }
  const seq = ++aiImpactSeq;
  aiImpactAbortCtrl?.abort();
  const ctrl = new AbortController();
  aiImpactAbortCtrl = ctrl;
  aiImpactBusy.value = true;
  aiImpactError.value = "";
  aiImpactProgress.value = { done: 0, total: riskyPlanItems.value.length };
  try {
    const res = await assessCandidatesWithAi(riskyPlanItems.value, {
      endpoint,
      model,
      apiKey,
      locale: props.locale,
      signal: ctrl.signal,
      onProgress: (prog) => {
        if (seq !== aiImpactSeq) return;
        aiImpactProgress.value = { done: prog.completed, total: prog.total };
        if (prog.partialResults && Object.keys(prog.partialResults).length) {
          aiImpactResults.value = { ...aiImpactResults.value, ...prog.partialResults };
        }
      },
    });
    if (seq === aiImpactSeq) {
      aiImpactResults.value = res;
      const assessedCount = Object.keys(res).length;
      const aborted = ctrl.signal.aborted;
      pushToast(
        summarizeImpactToast(res, props.locale, { aborted }),
        aborted ? "info" : assessedCount > 0 ? "ok" : "info",
        4000
      );
    }
  } catch (e) {
    if (seq === aiImpactSeq) {
      const msg = String(e);
      aiImpactError.value = msg;
      pushToast(msg, "error", 5000);
    }
  } finally {
    if (seq === aiImpactSeq) {
      if (aiImpactAbortCtrl === ctrl) aiImpactAbortCtrl = null;
      aiImpactBusy.value = false;
    }
  }
}
let tickTimer: number | null = null;
let unlistenExec: UnlistenFn | null = null;

const checking = ref(false);
let disposed = false;
watch(
  () => props.plan,
  (nextPlan) => {
    if (!nextPlan) return;
    activePlan.value = nextPlan;
    trackMode.value = props.defaultTrack;
    coolingHours.value = props.defaultCoolingHours;
    crossVaultDrive.value = "";
    ensureCrossVaultDrive();
    running.value = false;
    cancelling.value = false;
    rollingBack.value = false;
    error.value = "";
    checkProblems.value = [];
    restored.value = "";
    result.value = null;
    showDetails.value = false;
    restoreFailures.value = [];
    execProgress.value = null;
    ++aiImpactSeq;
    aiImpactAbortCtrl?.abort();
    aiImpactAbortCtrl = null;
    aiImpactBusy.value = false;
    aiImpactError.value = "";
    aiImpactResults.value = {};
    aiImpactProgress.value = { done: 0, total: 0 };
  },
  { immediate: true }
);

watch(crossVolumes, (vols) => {
  if (!vols.some((v) => v.root === crossVaultDrive.value)) {
    crossVaultDrive.value = "";
    ensureCrossVaultDrive();
  }
});

const finished = computed(() => result.value !== null);
watch([trackMode, crossVaultDrive, coolingHours], () => {
  if (running.value) return;
  ensureCrossVaultDrive();
});
const executable = computed(
  () =>
    !running.value &&
    !rollingBack.value &&
    !finished.value &&
    (activePlan.value?.actions_preview.length ?? 0) > 0 &&
    (trackMode.value !== "cross_volume" || !!crossVaultDrive.value)
);
const drawerTitle = computed(() =>
  running.value
    ? checking.value ? t("正在核对文件", "Checking files") : t("正在安全清理", "Cleaning safely")
    : finished.value
      ? t("处理结果", "Cleanup results")
      : t("选择清理方式", "Choose cleanup mode")
);
const drawerSubtitle = computed(() =>
  running.value && activePlan.value
    ? `${activePlan.value.actions_preview.length} ${t("个路径", "paths")} · ${t("预计处理", "Planned")} ${formatBytes(selectionBytes.value)}`
    : ""
);

const destinationCards = computed(() => {
  const crossDriveTag = crossVaultDrive.value
    ? normalizePath(crossVaultDrive.value).toUpperCase()
    : recommendedCrossVolume.value
      ? normalizePath(recommendedCrossVolume.value.root).toUpperCase()
      : "";
  return [
    {
      mode: "recycle_bin" as VaultMode,
      title: t("系统回收站", "Recycle Bin"),
      badge: t("可还原", "Restorable"),
      badgeKind: "soft",
      desc: t("清空回收站后释放空间。", "Frees space when emptied."),
      disabled: false,
    },
    {
      mode: "same_volume" as VaultMode,
      title: t("同盘隔离区", "Same-drive vault"),
      badge: t("一键撤销", "1-click undo"),
      badgeKind: "soft",
      desc: t("可在恢复中心还原，清空后释放空间。", "Restore in Recovery. Frees space when emptied."),
      disabled: false,
    },
    {
      mode: "cross_volume" as VaultMode,
      title: crossDriveTag
        ? t(`跨盘隔离区 (${crossDriveTag})`, `Cross-drive vault (${crossDriveTag})`)
        : t("跨盘隔离区", "Cross-drive vault"),
      badge: showLowSpaceGuide.value
        ? t("推荐", "Suggested")
        : t("异盘保留", "Off-drive copy"),
      badgeKind: showLowSpaceGuide.value ? "accent" : "soft",
      desc: crossVolumes.value.length
        ? t("移至其他磁盘，释放原盘空间。还原时需要两块盘。", "Free up this drive. Both drives are needed to restore.")
        : t("当前无其他可用固定磁盘。", "No other fixed drive available."),
      disabled: !crossVolumes.value.length,
    },
    {
      mode: "permanent_delete" as VaultMode,
      title: t("永久性删除", "Permanent delete"),
      badge: t("不可撤销", "Irreversible"),
      badgeKind: "danger",
      desc: t("确认后直接删除，无法还原。自动跳过变更或占用项。", "Deletes immediately on confirmation. Changed or busy items are skipped."),
      disabled: false,
    },
  ];
});

const steps = computed(() => [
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
]);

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
    return Math.round(18 + ratio * 34);
  }
  if (p.phase === "moving") {
    const total = p.total_targets ?? 0;
    const done = p.completed_targets ?? 0;
    const ratio = total > 0 ? Math.min(1, done / total) : 0.35;
    return Math.round(52 + ratio * 38);
  }
  if (p.phase === "health_check") return 94;
  return 20;
});

const phaseHeadline = computed(() => {
  if (rollingBack.value) return t("正在还原文件…", "Restoring…");
  if (cancelling.value) return t("正在取消清理…", "Cancelling cleanup…");
  if (checking.value) return t("正在核对文件，尚未移动或删除…", "Checking files. No changes yet…");
  const phase = execProgress.value?.phase ?? "verify";
  if (phase === "verify") return t("校验方案与保护规则…", "Verifying plan…");
  if (phase === "lock_check") return t("检测文件占用…", "Checking file locks…");
  if (phase === "moving")
    return trackMode.value === "permanent_delete"
      ? t("永久性删除中…", "Permanently deleting…")
      : trackMode.value === "recycle_bin"
        ? t("移入回收站…", "Moving to Recycle Bin…")
        : t("移入隔离区…", "Moving to vault…");
  if (phase === "health_check") return t("应用完整性检查…", "Checking app integrity…");
  return t("即将完成…", "Finalizing…");
});

const realFreedDelta = computed(() => result.value?.actual_freed_bytes ?? null);

const skipped = computed(() => Math.max(0,
  (result.value?.total_skipped_items ?? 0) - (result.value?.total_failed_items ?? 0)
));
const partial = computed(() => result.value && (result.value.cancelled || result.value.rollback_recommended ||
  result.value.total_unverified_items || result.value.total_skipped_items || !result.value.total_moved_items));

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
  disposed = true;
  stopClock();
  unlistenExec?.();
});

function close() {
  if (!running.value && !rollingBack.value) emit("close");
}

async function cancelExecution() {
  if (!running.value || cancelling.value) return;
  cancelling.value = true;
  try {
    await invoke<boolean>("cancel_cleanup_exec");
  } catch (e) {
    error.value = String(e);
  }
}

async function execute(skipProblems = false) {
  if (!executable.value || !activePlan.value) return;
  let planToRun = activePlan.value;
  const paths = skipProblems ? checkProblems.value.map(p => p.path) : [];
  const mode = trackMode.value;
  checking.value = true;
  running.value = true;
  cancelling.value = false;
  execProgress.value = {
    phase: "verify",
    completed_actions: 0,
    total_actions: planToRun.actions_preview.length,
    completed_targets: 0,
    total_targets: 0,
    moved_items: 0,
    bytes_processed: 0,
    current_path: "",
    dry_run: true,
  };
  error.value = "";
  checkProblems.value = [];
  startClock();
  try {
    if (paths.length) {
      const narrowed = await invoke<CleanPlan>("exclude_cleanup_paths", { plan: planToRun, paths });
      if (disposed || cancelling.value || !isOpen.value || activePlan.value !== planToRun) return;
      activePlan.value = narrowed;
      planToRun = activePlan.value;
      execProgress.value.total_actions = planToRun.actions_preview.length;
      aiImpactResults.value = {};
    }
    const report = await checkedCleanup({
      plan: planToRun,
      approval_hash: planToRun.approval_hash,
      track_mode: mode,
      cross_vault_drive: mode === "cross_volume" ? crossVaultDrive.value : null,
      cooling_hours: coolingHours.value,
    }, props.locale, () => !disposed && !cancelling.value && isOpen.value && activePlan.value === planToRun,
    () => { checking.value = false; }, excludedCount.value);
    if (!report) return;
    if (mode !== "permanent_delete" && mode !== props.defaultTrack) {
      emit("update:defaultTrack", mode);
    }
    result.value = report;
    emit("executed", report);
  } catch (e) {
    if (e instanceof CleanupCheckError) {
      checkProblems.value = e.problems;
      error.value = e.message;
    } else {
      error.value = String(e);
    }
    result.value = null;
  } finally {
    running.value = false;
    checking.value = false;
    // On a failed check the same drawer can retry. Never persist permanent deletion.
    if (!error.value && trackMode.value === "permanent_delete") trackMode.value = props.defaultTrack;
    cancelling.value = false;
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

        <ol v-if="!rollingBack && !checking" class="cd-stepper">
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
          <span v-if="execProgress.phase === 'moving' && (execProgress.total_targets ?? 0) > 0">
            {{ t("处理进度", "Targets") }}
            <strong>{{ Math.min(execProgress.completed_targets ?? 0, execProgress.total_targets ?? 0) }}/{{ execProgress.total_targets }}</strong>
          </span>
          <span v-else>
            {{ t("路径进度", "Paths") }}
            <strong>{{ Math.min(execProgress.completed_actions, execProgress.total_actions) }}/{{ execProgress.total_actions }}</strong>
          </span>
          <span v-if="execProgress.moved_items > 0">
            {{ t("已完成", "Done") }}
            <strong>{{ execProgress.moved_items.toLocaleString() }} {{ t("项", "items") }}</strong>
          </span>
          <span v-if="execProgress.bytes_processed > 0">
            {{ t("已处理体积", "Processed") }}
            <strong>{{ formatBytes(execProgress.bytes_processed) }}</strong>
          </span>
        </div>
      </div>

      <template v-if="!finished && !running">
        <section v-if="error" class="cd-result-banner" role="alert" data-kind="warn">
          <Icon name="alert" :size="16" />
          <div class="min-w-0 flex-1 text-xs leading-relaxed">
            <strong class="block break-all">{{ error }}</strong>
            <div v-if="checkProblems.length" class="max-h-32 overflow-y-auto mt-1">
              <div v-for="item in checkProblems" :key="item.path" class="mb-1">
                <span>{{ item.reason }}</span>
                <span class="block cd-code break-all" @contextmenu="openPathMenu($event, item.path)">{{ item.path }}</span>
              </div>
            </div>
            <button v-if="checkProblems.length && checkProblems.length < activePlan.actions_preview.length"
              type="button" class="cd-button cd-button-outline cd-button-sm mt-2" @click="execute(true)">
              {{ t("跳过这些路径，重新核对其余项", "Skip these paths and review the rest") }}
            </button>
          </div>
        </section>
        <small v-if="excludedCount > 0" class="cd-muted">
          {{ t(`本次已排除 ${excludedCount} 个路径（含重叠路径）。关闭后可重新选择。`,
            `${excludedCount} path(s) excluded, including overlaps. Close to start over.`) }}
        </small>
        <details class="approval-paths-disclosure" :open="Boolean(hiddenPathCount)">
          <summary>
            <span>{{ t("已选大小", "Selected") }} <strong class="cd-number">{{ formatBytes(selectionBytes) }}</strong></span>
            <span class="cd-control-row">{{ t("待清理路径清单", "Paths to clean") }} ({{ activePlan.actions_preview.length }}) <Icon name="chevron-down" :size="15" /></span>
          </summary>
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
        </details>

        <fieldset class="approval-track-cards" :disabled="running">
          <legend class="sr-only">{{ t("处理方式", "Destination") }}</legend>
          <label
            v-for="card in destinationCards"
            :key="card.mode"
            class="approval-track-card"
            :data-checked="trackMode === card.mode"
            :data-danger="card.mode === 'permanent_delete'"
            :data-disabled="card.disabled"
          >
            <input
              v-model="trackMode"
              type="radio"
              name="cleanup-destination"
              :value="card.mode"
              :disabled="card.disabled"
            />
            <span class="approval-track-body">
              <span class="approval-track-head">
                <strong>{{ card.title }}</strong>
                <span class="approval-track-badge" :data-kind="card.badgeKind">{{ card.badge }}</span>
              </span>
              <small>{{ card.desc }}</small>
            </span>
          </label>
        </fieldset>

        <div v-if="trackMode === 'same_volume' || trackMode === 'cross_volume'" class="cd-control-row flex-wrap">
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

        <p v-if="hiddenPathCount" class="cd-inline-note" role="status">
          {{ t(`含 ${hiddenPathCount} 个筛选外路径，请核对下方清单。`,
            `Includes ${hiddenPathCount} filtered-out paths; review below.`) }}
        </p>

        <section v-if="riskyPlanItems.length" class="approval-ai-box">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span class="text-xs" style="color: var(--cd-ink-2)">
              {{
                t(
                  `含 ${riskyPlanItems.length} 项中/高风险项目`,
                  `${riskyPlanItems.length} medium/high-risk items`
                )
              }}
            </span>
            <button
              type="button"
              class="cd-button cd-button-outline cd-button-xs shrink-0"
              :class="{ 'cd-ai-busy-btn': aiImpactBusy }"
              :disabled="aiImpactBusy"
              :title="t('基于脱敏特征评估所选风险项影响', 'Assess selected risky items via anonymized metadata')"
              @click="runPlanAiImpact"
            >
              <span v-if="aiImpactBusy" class="cd-spinner cd-spinner-xs" aria-hidden="true" />
              <Icon v-else name="sparkles" :size="12" />
              <span>
                {{
                  aiImpactBusy
                    ? aiImpactProgress.total
                      ? t(`评估中 ${aiImpactProgress.done}/${aiImpactProgress.total}`, `Assessing ${aiImpactProgress.done}/${aiImpactProgress.total}`)
                      : t("评估中…", "Assessing…")
                    : hasAiImpactResults
                      ? t("重新评估", "Re-assess")
                      : t("风险评估", "Risk check")
                }}
              </span>
            </button>
          </div>
          <div v-if="aiImpactBusy" class="cd-work-strip mt-2" role="status">
            <div class="flex items-center gap-2 text-xs">
              <div class="cd-work-dots" aria-hidden="true"><span /><span /><span /></div>
              <span class="truncate">
                {{
                  t(
                    `风险评估 ${aiImpactProgress.done}/${aiImpactProgress.total || riskyPlanItems.length}`,
                    `Risk check ${aiImpactProgress.done}/${aiImpactProgress.total || riskyPlanItems.length}`
                  )
                }}
              </span>
              <button
                type="button"
                class="cd-button cd-button-quiet cd-button-xs ml-auto shrink-0"
                @click="cancelPlanAiImpact"
              >
                {{ t("停止", "Stop") }}
              </button>
            </div>
            <div class="cd-progress-track cd-progress-track-thin">
              <div
                v-if="aiImpactProgress.done > 0 && aiImpactProgress.total > 0"
                class="cd-progress-fill"
                :style="{ width: `${Math.min(98, Math.round((aiImpactProgress.done / aiImpactProgress.total) * 100))}%` }"
              />
              <div v-else class="cd-progress-fill cd-progress-indeterminate" />
            </div>
          </div>
          <p v-if="aiImpactError" class="text-xs cd-error mt-1.5" role="alert">{{ aiImpactError }}</p>
          <div v-if="hasAiImpactResults" class="approval-ai-list mt-2">
            <article
              v-for="item in riskyPlanItems"
              :key="item.key"
              class="cd-ai-impact-card"
            >
              <template v-if="aiImpactResults[item.key]">
                <div class="flex flex-wrap items-center justify-between gap-1.5">
                  <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                    <strong class="text-xs truncate">{{ item.name }}</strong>
                    <span :class="impactVerdictMeta(aiImpactResults[item.key].verdict, locale).chipClass">
                      {{ impactVerdictMeta(aiImpactResults[item.key].verdict, locale).label }}
                    </span>
                  </div>
                  <span class="cd-code text-[11px] cd-muted shrink-0">{{ formatBytes(item.size_bytes) }}</span>
                </div>
                <p v-if="aiImpactResults[item.key].evidenceSummary" class="text-[11px] cd-muted cd-code">
                  {{ aiImpactResults[item.key].evidenceSummary }}
                </p>
                <dl class="cd-ai-impact-grid">
                  <div>
                    <dt>{{ t("影响", "Impact") }}</dt>
                    <dd>{{ aiImpactResults[item.key].impact }}</dd>
                  </div>
                  <div v-if="aiImpactResults[item.key].recovery">
                    <dt>{{ t("恢复", "Recovery") }}</dt>
                    <dd>{{ aiImpactResults[item.key].recovery }}</dd>
                  </div>
                  <div v-if="aiImpactResults[item.key].recommendation">
                    <dt>{{ t("建议", "Action") }}</dt>
                    <dd>{{ aiImpactResults[item.key].recommendation }}</dd>
                  </div>
                </dl>
              </template>
            </article>
          </div>
        </section>

      </template>

      <p v-if="error && (finished || running)" class="cd-error break-all" role="alert">{{ error }}</p>

      <div v-if="result && !running" class="cd-content-stack approval-result">
        <div class="clean-receipt" role="status" :data-partial="Boolean(partial)">
          <span class="receipt-icon"><Icon :name="partial ? 'alert' : 'check'" :size="24" /></span>
          <h2>
              {{
                result.cancelled
                  ? t("已取消清理", "Cleanup cancelled")
                  : result.rollback_recommended
                    ? t("检测到应用异常", "App issue detected")
                    : (result.total_unverified_items ?? 0) > 0
                      ? t("部分结果待核对", "Needs verification")
                      : !result.total_moved_items
                        ? t("未处理任何项目", "No items processed")
                        : result.total_skipped_items
                          ? t("部分完成", "Partially complete")
                          : t("清理完成", "Cleanup complete")
              }}
          </h2>
          <strong :title="t('成功处理的文件大小', 'Logical size processed')" class="receipt-size">{{ formatBytes(result.total_bytes_processed) }}</strong>
          <p>
              {{ result.track_mode === "permanent_delete"
                ? t("已永久删除", "Deleted")
                : result.track_mode === "recycle_bin"
                  ? t("已移入回收站", "Recycled")
                  : t("已隔离", "Quarantined") }}
              {{ result.total_moved_items.toLocaleString() }} {{ t("项", "items") }}
          </p>
          <p class="cd-muted">
            <template v-if="result.track_mode === 'permanent_delete' || result.track_mode === 'cross_volume'">
              {{ t("原盘可用空间变化（实测）", "Observed free space change") }}
              <strong>{{ realFreedDelta !== null ? formatSignedBytes(realFreedDelta) : t("未测得", "Unavailable") }}</strong>
            </template>
            <template v-else>{{ t("原盘即时释放 0 B", "0 B freed immediately") }}</template>
          </p>
          <p v-if="skipped || result.total_failed_items || result.total_unverified_items" class="receipt-exceptions">
            <span v-if="skipped && skipped === result.total_changed_items">{{ t(`校验差异，已跳过 ${skipped} 项`, `${skipped} skipped due to verification mismatches`) }}</span>
            <span v-else-if="skipped">
              {{ t(`已跳过 ${skipped} 项`, `${skipped} skipped`) }}
              <template v-if="result.total_changed_items">{{ t(`（校验差异 ${result.total_changed_items} 项）`, ` (${result.total_changed_items} verification mismatches)`) }}</template>
            </span>
            <span v-if="result.total_failed_items">{{ t(`失败 ${result.total_failed_items} 项`, `${result.total_failed_items} failed`) }}</span>
            <span v-if="result.total_unverified_items">{{ t(`待核对 ${result.total_unverified_items} 项`, `${result.total_unverified_items} unverified`) }}</span>
          </p>
          <button
            v-if="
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
        <button
          v-if="result.details.length || result.skipped_reasons?.length || result.volume_space?.length"
          class="cd-button cd-button-outline cd-button-sm justify-self-start"
          :aria-expanded="showDetails"
          @click="showDetails = !showDetails"
        >
          {{ showDetails ? t("收起明细", "Hide details") : t("查看明细", "View details") }}
        </button>
        <VolumeSpaceSummary v-if="showDetails" :result="result" :locale="locale" />
        <div v-if="showDetails" class="approval-paths">
          <div
            v-for="item in result.details"
            :key="item.rule_id + item.path"
            @contextmenu="openPathMenu($event, item.path)"
          >
            <span class="min-w-0">
              <span class="cd-path truncate" :title="item.path">{{ item.path }}</span>
              <small v-if="result.track_mode === 'permanent_delete'">
                {{ t("已删除", "Deleted") }} {{ item.moved_items }}
                <template v-if="item.skipped_items"> · {{ t("未删除", "Not deleted") }} {{ item.skipped_items }}</template>
              </small>
              <small v-else>{{ item.detail }}</small>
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
        v-if="running"
        type="button"
        class="cd-button cd-button-outline"
        :disabled="cancelling || rollingBack"
        @click="cancelExecution"
      >
        {{ cancelling ? t("正在取消…", "Cancelling…") : t("取消清理", "Cancel cleanup") }}
      </button>
      <button
        v-else
        type="button"
        class="cd-button cd-button-quiet"
        :disabled="rollingBack"
        @click="close"
      >
        {{ finished ? t("完成", "Done") : t("取消", "Cancel") }}
      </button>
      <button
        v-if="!finished"
        class="cd-button"
        :class="trackMode === 'permanent_delete' ? 'cd-button-danger' : 'cd-button-primary'"
        :disabled="!executable"
        @click="execute()"
      >
        <span v-if="running" class="cd-spinner cd-spinner-invert" aria-hidden="true" />
        {{ running
          ? t("处理中…", "Processing…")
          : trackMode === "permanent_delete" ? t("确认", "Confirm") : t("核对并继续", "Review and continue") }}
      </button>
      <button
        v-else-if="result && result.track_mode !== 'permanent_delete' && (result.total_moved_items > 0 || result.vault_root)"
        type="button"
        class="cd-button cd-button-primary"
        :disabled="rollingBack"
        @click="emit('open-recovery', result)"
      >
        {{ t("查看记录", "View history") }}
      </button>
    </template>
  </RightDrawer>
</template>
