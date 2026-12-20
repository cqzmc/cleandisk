<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { requestConfirm } from "../uiFeedback";

const props = defineProps<{ locale: "zh" | "en" }>();
const t = (zh: string, en: string) => props.locale === "zh" ? zh : en;

interface MaintenanceStatus {
  state: "NotInstalled" | "Managed" | "ExternalTask" | "Unavailable";
  enabled: boolean | null;
  last_result: number | null;
  next_run: string | null;
  error: string | null;
  paused_until?: string | null;
  low_space_only?: boolean;
  automatic_isolation?: boolean;
  legacy_can_pause?: boolean;
  legacy_paused?: boolean;
  legacy_active?: boolean;
  recent_runs: {
    ran_at: string;
    checked_candidates: number | null;
    checked_bytes: number | null;
    skipped_reason?: string | null;
    isolation_preview?: boolean;
    total_quarantined_files?: number;
    total_quarantined_bytes?: number;
  }[];
}

const status = ref<MaintenanceStatus | null>(null);
const busy = ref(false);
const error = ref("");
const hours = ref(168);
const autoIsolate = ref(false);
const migrationBackup = ref("");
const preview = computed(() => status.value?.recent_runs.find((run) => run.isolation_preview));
const previewCurrent = computed(() => !!preview.value && !preview.value.skipped_reason
  && Date.now() - new Date(preview.value.ran_at).getTime() < 24 * 60 * 60 * 1000);
const latestCheck = computed(() =>
  status.value?.recent_runs.find((run) => run.checked_candidates != null)
);
const latestSkip = computed(() => {
  switch (status.value?.recent_runs[0]?.skipped_reason) {
    case "paused": return t("计划已暂停", "Paused");
    case "space_sufficient": return t("空间充足", "Space sufficient");
    case "volume_unavailable": return t("磁盘空间不可读", "Drive unavailable");
    case "batch_limit": return t("超出单次上限", "Batch limit reached");
    case "vault_limit": return t("隔离区已达上限", "Vault limit reached");
    case "low_space_or_unavailable": return t("磁盘空间不足", "Low space");
    case "elevated": return t("提权环境跳过", "Skipped (elevated)");
    case "busy": return t("文件操作占用中", "Busy");
    default: return "";
  }
});
const date = (value: string) => new Date(value).toLocaleString(props.locale === "zh" ? "zh-CN" : "en");

async function act(action?: string, args?: Record<string, unknown>) {
  if (busy.value) return;
  busy.value = true;
  error.value = "";
  try {
    if (action === "export_and_pause_legacy_guard") {
      migrationBackup.value = await invoke<string>(action);
    } else if (action) {
      await invoke(action, args);
    }
    status.value = await invoke<MaintenanceStatus>("get_guard_status");
  } catch (err) {
    error.value = String(err);
  } finally {
    busy.value = false;
  }
}

async function migrateLegacyTask() {
  const accepted = await requestConfirm({
    title: t("备份并停用遗留任务", "Back up & disable legacy task"),
    message: t("导出遗留任务配置并停用，随后可启用新计划。", "Exports and disables the legacy task so you can enable a new schedule."),
    confirmText: t("确认停用", "Disable"),
    cancelText: t("取消", "Cancel"),
    tone: "warn",
  });
  if (accepted) await act("export_and_pause_legacy_guard");
}

function onWindowFocus() {
  if (!busy.value) void act();
}

onMounted(() => {
  void act();
  window.addEventListener("focus", onWindowFocus);
});
onUnmounted(() => window.removeEventListener("focus", onWindowFocus));
</script>

<template>
  <section class="settings-card" aria-labelledby="maintenance-heading">
    <h3 id="maintenance-heading">{{ t("定时检查", "Scheduled checks") }}</h3>
    <p class="cd-muted">{{ t("电源空闲只读巡检，不自动清理。", "Read-only cache check on AC idle; never auto-deletes.") }}</p>
    <p v-if="status?.state === 'ExternalTask'" class="cd-inline-note" role="status">
      {{ t("存在遗留计划任务（含直删风险），请先停用。", "Legacy task detected (direct-delete risk); disable first.") }}
      <button v-if="status.legacy_can_pause" type="button" class="cd-button cd-button-outline cd-button-sm"
        :disabled="busy" @click="migrateLegacyTask">
        {{ t("备份并停用", "Backup & disable") }}
      </button>
    </p>
    <p v-else-if="status?.state === 'Unavailable'" class="cd-inline-note" role="status">
      {{ t("计划任务状态不可用", "Task Scheduler unavailable") }}
      <small v-if="status.error" class="break-all">{{ status.error }}</small>
    </p>
    <div v-else-if="status?.state === 'Managed'" class="cd-control-row flex-wrap">
      <small v-if="status.low_space_only">{{ t("低空间触发", "Low-space trigger") }}</small>
      <small v-if="status.automatic_isolation">{{ t("ETL 自动隔离", "ETL auto-quarantine") }}</small>
      <span v-if="status.paused_until">{{ t("暂停至", "Paused until") }} · {{ date(status.paused_until) }}</span>
      <span v-else-if="status.enabled && status.next_run">{{ t("下次运行", "Next run") }} · {{ date(status.next_run) }}</span>
      <span v-else>{{ t("未运行", "Inactive") }}</span>
      <button v-if="status.enabled" type="button" class="cd-button cd-button-quiet cd-button-sm" :disabled="busy"
        @click="act('set_maintenance_pause', { paused: !status.paused_until })">
        {{ status.paused_until ? t("恢复计划", "Resume") : t("暂停 7 天", "Pause 7d") }}
      </button>
      <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="busy" @click="act('uninstall_guard_schedule')">
        {{ t("关闭计划", "Disable") }}
      </button>
    </div>
    <p v-if="status?.state === 'Managed' && status.legacy_active" class="cd-inline-note" role="status">
      {{ t("旧任务未停用，已阻止自动隔离。", "Legacy task active; auto-quarantine blocked.") }}
    </p>
    <p v-if="status?.legacy_paused" class="cd-muted">{{ t("旧任务已停用，可启用新计划。", "Legacy task disabled.") }}</p>
    <p v-if="migrationBackup" class="cd-muted break-all" role="status">{{ t("旧任务已备份至", "Backup saved to") }} {{ migrationBackup }}</p>
    <div v-if="status?.state === 'NotInstalled'" class="cd-control-row flex-wrap">
      <select :value="hours" :aria-label="t('检查频率', 'Check frequency')" :disabled="busy" @change="hours = Number(($event.target as HTMLSelectElement).value)">
        <option :value="168">{{ t("每周", "Weekly") }}</option>
        <option :value="24">{{ t("每天", "Daily") }}</option>
        <option :value="0">{{ t("低空间触发", "Low space") }}</option>
      </select>
      <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="busy"
        @click="act('install_guard_schedule', { intervalHours: hours || 24, lowSpaceOnly: hours === 0, automaticIsolation: false })">
        {{ t("开启计划", "Enable") }}
      </button>
    </div>
    <div v-if="status?.state === 'NotInstalled' && hours" class="cd-inline-note">
      <label>
        <input :checked="autoIsolate" type="checkbox" :disabled="busy" @change="autoIsolate = ($event.target as HTMLInputElement).checked" />
        {{ t("启用 ETL 日志自动隔离", "Auto-quarantine ETL traces") }}
      </label>
      <template v-if="autoIsolate">
        <p>
          {{ t("仅隔离 >30 分钟的远程桌面 ETL 日志（单次 ≤256 MiB，上限 1 GiB），不自动清空。", "Quarantines RDP ETL traces >30m (≤256 MiB/run, 1 GiB cap); never auto-purges.") }}
        </p>
        <p v-if="previewCurrent">{{ t("预演结果", "Preview") }} · {{ preview?.total_quarantined_files ?? 0 }}
          {{ t("项", "items") }} · {{ formatBytes(preview?.total_quarantined_bytes ?? 0) }}</p>
        <div class="cd-control-row flex-wrap">
          <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="busy" @click="act('preview_maintenance_isolation')">
            {{ t("预演隔离", "Preview") }}
          </button>
          <button type="button" class="cd-button cd-button-outline cd-button-sm" :disabled="busy || !previewCurrent"
            @click="act('install_guard_schedule', { intervalHours: hours, lowSpaceOnly: false, automaticIsolation: true })">
            {{ t("启用自动隔离", "Enable auto-quarantine") }}
          </button>
        </div>
      </template>
    </div>
    <p v-if="latestCheck" role="status">
      {{ t("上次巡检", "Last check") }} · {{ date(latestCheck.ran_at) }} ·
      {{ latestCheck.checked_candidates }} {{ t("组候选", "groups") }} · {{ formatBytes(latestCheck.checked_bytes ?? 0) }}
    </p>
    <p v-if="latestSkip" class="cd-muted" role="status">{{ t("最近跳过", "Last skip") }} · {{ latestSkip }}</p>
    <p v-if="status?.last_result && status.state === 'Managed'" class="cd-muted">
      {{ t("任务退出码", "Exit code") }} {{ status.last_result }}
    </p>
    <div class="cd-control-row flex-wrap">
      <button type="button" class="cd-button cd-button-quiet cd-button-sm" :disabled="busy" @click="act('run_readonly_maintenance_check')">
        {{ busy ? t("检查中…", "Checking…") : t("立即检查", "Check now") }}
      </button>
    </div>
    <p v-if="error" class="cd-error break-all" role="alert">{{ error }}</p>
  </section>
</template>
