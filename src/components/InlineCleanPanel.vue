<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { checkedCleanup } from "../checkedCleanup";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes, formatSignedBytes } from "../format";
import VolumeSpaceSummary from "./VolumeSpaceSummary.vue";
import { normalizePath } from "../scanInsights";
import { openPathMenu } from "../uiFeedback";
import AppSelect from "./AppSelect.vue";
import Icon from "./Icon.vue";
import type {
  CandidateMatch,
  CleanPlan,
  PlanExecutionResult,
  VaultMode,
  VolumeInfo,
} from "../types";

const props = defineProps<{
  candidates: CandidateMatch[];
  volumes: VolumeInfo[];
  locale: "zh" | "en";
  defaultTrack: VaultMode;
  defaultCoolingHours: number;
  retainedPaths?: string[];
  compactPaths?: boolean;
}>();

const emit = defineEmits<{
  close: [];
  executed: [result: PlanExecutionResult];
  restored: [result: PlanExecutionResult];
  "open-recovery": [result: PlanExecutionResult];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const building = ref(false);
const running = ref(false);
const cancelling = ref(false);
const rollingBack = ref(false);
const error = ref("");
const restored = ref("");
const plan = ref<CleanPlan | null>(null);
const result = ref<PlanExecutionResult | null>(null);

const sourceDrives = computed(
  () => new Set((plan.value?.actions_preview ?? []).map((item) => normalizePath(item.path).slice(0, 2)))
);
const crossVolumes = computed(() =>
  props.volumes.filter(
    (v) => v.drive_type === "Fixed" && v.filesystem.toUpperCase() === "NTFS" && !sourceDrives.value.has(normalizePath(v.root))
  )
);

const checking = ref(false);
let disposed = false;
onUnmounted(() => { disposed = true; });
const trackMode = ref<VaultMode>(props.defaultTrack);
const crossVaultDrive = ref("");
const coolingHours = ref(props.defaultCoolingHours);
function ensureCrossVaultDrive() {
  if (trackMode.value !== "cross_volume") return;
  if (crossVaultDrive.value && crossVolumes.value.some((v) => v.root === crossVaultDrive.value)) {
    return;
  }
  const preferred = crossVolumes.value[0];
  crossVaultDrive.value = preferred?.root ?? "";
}
const coolingOptions = [...new Set([24, 72, 168, 336, props.defaultCoolingHours])].sort(
  (a, b) => a - b
);
const crossVolumeSelectOptions = computed(() =>
  crossVolumes.value.map((v) => ({
    value: v.root,
    label: `${v.root} · ${formatBytes(v.free_bytes)}`,
  }))
);
const coolingSelectOptions = computed(() =>
  coolingOptions.map((hours) => ({
    value: hours,
    label: hours % 24 === 0 ? hours / 24 + t(" 天", " d") : hours + t(" 小时", " h"),
  }))
);

watch(
  crossVolumes,
  (vols) => {
    if (!vols.some((v) => v.root === crossVaultDrive.value)) {
      crossVaultDrive.value = "";
      ensureCrossVaultDrive();
    }
  },
  { immediate: true }
);

watch([trackMode, crossVaultDrive, coolingHours], () => {
  ensureCrossVaultDrive();
});

const finished = computed(() => result.value !== null);
const executable = computed(
  () =>
    !building.value &&
    !running.value &&
    !rollingBack.value &&
    !finished.value &&
    !!plan.value &&
    plan.value.actions_preview.length > 0 &&
    (trackMode.value !== "cross_volume" || !!crossVaultDrive.value)
);

const options: Array<{ mode: VaultMode; zh: string; en: string }> = [
  { mode: "same_volume", zh: "同盘隔离区", en: "Same-drive vault" },
  { mode: "cross_volume", zh: "跨盘隔离区", en: "Cross-drive vault" },
  { mode: "recycle_bin", zh: "系统回收站", en: "Recycle Bin" },
  { mode: "permanent_delete", zh: "永久性删除", en: "Permanent delete" },
];

async function buildPlan() {
  if (!props.candidates.length) return;
  building.value = true;
  error.value = "";
  plan.value = null;
  result.value = null;
  restored.value = "";
  try {
    const built = await invoke<CleanPlan>("build_custom_plan", {
      request: {
        selected_candidates: props.candidates,
        retained_paths: props.retainedPaths ?? [],
      },
    });
    plan.value = built;
    if (!built.actions_preview.length) {
      error.value = t(
        "目标路径命中安全保护规则或无可执行操作。",
        "Target path is protected by safety rules or has no executable action."
      );
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    building.value = false;
    ensureCrossVaultDrive();
  }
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

async function execute() {
  if (!executable.value || !plan.value) return;
  running.value = true;
  cancelling.value = false;
  error.value = "";
  try {
    checking.value = true;
    const target = plan.value;
    const report = await checkedCleanup({
      plan: target,
      approval_hash: target.approval_hash,
      track_mode: trackMode.value,
      cross_vault_drive: trackMode.value === "cross_volume" ? crossVaultDrive.value : null,
      cooling_hours: coolingHours.value,
    }, props.locale, () => !disposed && !cancelling.value && plan.value === target,
    () => { checking.value = false; });
    if (!report) return;
    result.value = report;
    emit("executed", report);
  } catch (e) {
    error.value = String(e);
    result.value = null;
  } finally {
    checking.value = false;
    if (!error.value && trackMode.value === "permanent_delete") trackMode.value = props.defaultTrack;
    running.value = false;
    cancelling.value = false;
  }
}

async function restore() {
  if (!result.value || rollingBack.value || restored.value) return;
  rollingBack.value = true;
  error.value = "";
  try {
    const report = await invoke<{ restored_items: number; failed_items: number }>(
      "rollback_vault_session",
      {
        sessionId: result.value.session_id,
        itemIds: null,
      }
    );
    const label = t(`已还原 ${report.restored_items} 项`, `Restored ${report.restored_items} item(s)`);
    if (report.failed_items) {
      error.value = `${label}${t(` · 失败 ${report.failed_items} 项`, ` · Failed ${report.failed_items}`)}`;
    } else {
      restored.value = label;
    }
    emit("restored", result.value);
  } catch (e) {
    error.value = String(e);
  } finally {
    rollingBack.value = false;
  }
}

onMounted(() => {
  void buildPlan();
});
</script>

<template>
  <div class="cd-inline-expand-card">
    <div v-if="building" class="cd-work-strip" role="status">
      <div class="flex items-center gap-2 text-xs">
        <span class="cd-spinner" aria-hidden="true" />
        <span>{{ t("正在校验安全保护规则…", "Verifying safety rules…") }}</span>
      </div>
    </div>

    <div v-else-if="running || rollingBack" class="cd-work-strip" role="status">
      <div class="flex items-center justify-between gap-2 text-xs">
        <div class="flex items-center gap-2 min-w-0">
          <span class="cd-spinner" aria-hidden="true" />
          <span class="font-medium truncate" style="color: var(--cd-ink)">
            {{
              rollingBack
                ? t("正在还原文件…", "Restoring…")
                : cancelling
                  ? t("正在取消清理…", "Cancelling cleanup…")
                  : checking
                    ? t("正在核对文件，尚未移动或删除…", "Checking files. No changes yet…")
                  : trackMode === "permanent_delete"
                    ? t("永久性删除中…", "Permanently deleting…")
                    : trackMode === "recycle_bin"
                      ? t("移入回收站…", "Moving to Recycle Bin…")
                      : t("安全移入隔离区…", "Moving to quarantine vault…")
            }}
          </span>
        </div>
        <button
          v-if="running && !rollingBack"
          type="button"
          class="cd-button cd-button-outline cd-button-xs shrink-0"
          :disabled="cancelling"
          @click="cancelExecution"
        >
          {{ cancelling ? t("取消中…", "Cancelling…") : t("取消", "Cancel") }}
        </button>
      </div>
      <div class="cd-progress-track cd-progress-track-thin">
        <div class="cd-progress-fill cd-progress-indeterminate" />
      </div>
    </div>

    <p v-if="error" class="cd-inline-note cd-error text-xs break-all" role="alert">{{ error }}</p>

    <template v-if="plan && plan.actions_preview.length && !finished && !running && !building">
      <div v-if="!compactPaths || plan.actions_preview.length > 1" class="cd-inline-paths">
        <div
          v-for="action in plan.actions_preview"
          :key="action.rule_id + action.path"
          class="cd-inline-path-row"
          @contextmenu="openPathMenu($event, action.path)"
        >
          <span class="cd-code truncate" :title="action.path">{{ action.path }}</span>
          <strong class="cd-number shrink-0">{{ formatBytes(action.estimated_bytes) }}</strong>
        </div>
      </div>

      <div class="cd-inline-expand-controls">
        <fieldset class="cd-inline-radio-group" :disabled="running">
          <legend class="sr-only">{{ t("隔离去向", "Destination") }}</legend>
          <label
            v-for="option in options"
            :key="option.mode"
            class="cd-inline-radio"
            :data-checked="trackMode === option.mode"
            :data-disabled="option.mode === 'cross_volume' && !crossVolumes.length"
          >
            <input
              v-model="trackMode"
              type="radio"
              :value="option.mode"
              :disabled="option.mode === 'cross_volume' && !crossVolumes.length"
            />
            <span>{{ t(option.zh, option.en) }}</span>
          </label>
        </fieldset>

        <div v-if="trackMode === 'same_volume' || trackMode === 'cross_volume'" class="cd-control-row flex-wrap gap-2">
          <div v-if="trackMode === 'cross_volume' && crossVolumes.length" class="cd-inline-field text-xs">
            <span>{{ t("目标盘", "Drive") }}</span>
            <AppSelect
              v-model="crossVaultDrive"
              size="compact"
              :options="crossVolumeSelectOptions"
              :disabled="running"
              :aria-label="t('目标盘', 'Drive')"
            />
          </div>
          <div class="cd-inline-field text-xs">
            <span>{{ t("保留期", "Retention") }}</span>
            <AppSelect
              v-model="coolingHours"
              size="compact"
              :options="coolingSelectOptions"
              :disabled="running"
              :aria-label="t('保留期', 'Retention')"
            />
          </div>
        </div>
      </div>

      <div class="cd-control-row justify-between flex-wrap gap-2">
        <span :class="trackMode === 'permanent_delete' ? 'cd-error text-xs' : 'cd-muted text-xs'">
          {{
            trackMode === "permanent_delete"
              ? t("确认后直接删除，无法还原。", "Confirm to delete permanently.")
              : trackMode === "cross_volume"
                ? t("占用目标盘，核对后估算原盘收益。", "Uses another drive. Check files for an estimate.")
                : trackMode === "recycle_bin"
                  ? t("移入回收站，清空后释放空间。", "Moves to Recycle Bin; space frees on empty.")
                  : t("移入同盘隔离区，清空前可随时还原。", "Moves to same-drive vault; restorable until purged.")
          }}
        </span>
        <div class="cd-control-row shrink-0">
          <button
            type="button"
            class="cd-button cd-button-quiet cd-button-xs"
            @click="emit('close')"
          >
            {{ t("收起", "Close") }}
          </button>
          <button
            type="button"
            class="cd-button cd-button-xs"
            :class="trackMode === 'permanent_delete' ? 'cd-button-danger' : 'cd-button-primary'"
            :disabled="!executable"
            @click="execute"
          >
            {{ trackMode === "permanent_delete" ? t("确认", "Confirm") : t("核对并继续", "Review and continue") }}
          </button>
        </div>
      </div>
    </template>

    <div v-if="result && !running" class="cd-result-banner" role="status" :data-kind="result.cancelled || result.rollback_recommended || result.total_skipped_items || result.total_unverified_items ? 'warn' : 'ok'">
      <span class="cd-result-icon">
        <Icon :name="result.cancelled || result.rollback_recommended ? 'alert' : 'check'" :size="15" />
      </span>
      <span class="min-w-0 flex-1 text-xs">
        <strong>
          {{
            result.cancelled
              ? t("已取消清理", "Cleanup cancelled")
              : result.total_unverified_items
                ? t("部分结果待核对", "Needs verification")
                : !result.total_moved_items
                  ? t("未处理任何项目", "No items processed")
                  : result.total_skipped_items
                    ? t("部分完成", "Partially complete")
                    : t("清理完成", "Cleanup complete")
          }}
        </strong>
        <span class="block cd-code mt-0.5">
          {{ result.track_mode === "permanent_delete"
            ? t("已永久删除", "Deleted")
            : result.track_mode === "recycle_bin"
              ? t("已移入回收站", "Recycled")
              : t("已隔离", "Quarantined") }}
          {{ result.total_moved_items.toLocaleString() }} {{ t("项", "items") }} ·
          {{ formatBytes(result.total_bytes_processed) }}
          <template v-if="(result.track_mode === 'permanent_delete' || result.track_mode === 'cross_volume') && typeof result.actual_freed_bytes === 'number'">
            · {{ t("观测变化", "Observed") }} {{ formatSignedBytes(result.actual_freed_bytes) }}
          </template>
          <template v-else-if="result.track_mode === 'recycle_bin' || result.track_mode === 'same_volume'">
            · {{ t("即时释放 0 B", "0 B freed now") }}
          </template>
          <template v-if="result.total_unverified_items">
            · {{ t("待核对", "Unverified") }} {{ result.total_unverified_items }}
          </template>
          <template v-if="result.total_skipped_items > (result.total_failed_items ?? 0)">
            · {{ t("跳过", "Skipped") }} {{ result.total_skipped_items - (result.total_failed_items ?? 0) }}
            <template v-if="result.total_changed_items">（{{ t("校验差异", "Verification mismatches") }} {{ result.total_changed_items }}）</template>
          </template>
          <template v-if="result.total_failed_items"> · {{ t("失败", "Failed") }} {{ result.total_failed_items }}</template>
        </span>
        <span v-if="restored" class="block mt-0.5">{{ restored }}</span>
      </span>
      <div class="cd-control-row shrink-0">
        <button
          v-if="!result.dry_run && result.track_mode !== 'recycle_bin' && result.track_mode !== 'permanent_delete' && result.total_moved_items > 0 && !restored"
          type="button"
          class="cd-button cd-button-outline cd-button-xs"
          :disabled="rollingBack"
          @click="restore"
        >
          {{ rollingBack ? t("还原中…", "Restoring…") : t("撤销还原", "Restore") }}
        </button>
        <button
          v-if="!result.dry_run && result.track_mode !== 'permanent_delete' && (result.total_moved_items > 0 || result.vault_root)"
          type="button"
          class="cd-button cd-button-outline cd-button-xs"
          @click="emit('open-recovery', result)"
        >
          {{ t("查看记录", "History") }}
        </button>
        <button
          type="button"
          class="cd-button cd-button-quiet cd-button-xs"
          @click="emit('close')"
        >
          {{ t("收起", "Close") }}
        </button>
      </div>
    </div>
    <VolumeSpaceSummary v-if="result && !running" :result="result" :locale="locale" />
  </div>
</template>
