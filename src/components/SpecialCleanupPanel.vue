<script lang="ts">
import { reactive } from "vue";

export type SpecialToolKind = "dism" | "cleanmgr" | "dehydrate";

const runningTools = reactive(new Set<SpecialToolKind>());
</script>

<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { openPathMenu, requestConfirm } from "../uiFeedback";
import { oneDriveReleaseBusy, releaseOneDriveFiles } from "../oneDriveRelease";
import { containsPath } from "../scanInsights";
import AppSelect from "./AppSelect.vue";
import Icon from "./Icon.vue";
import type {
  AccountsAuditReport,
  CandidateMatch,
  DehydrationReport,
  DismCleanupResult,
  WindowsUpgradeState,
} from "../types";

const props = defineProps<{
  kind: SpecialToolKind;
  open: boolean;
  candidate: CandidateMatch;
  drive: string;
  locale: "zh" | "en";
  refreshAfterRun: () => void;
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const loading = ref(false);
const busy = computed(() => props.kind === "dehydrate" ? oneDriveReleaseBusy.value : runningTools.has(props.kind));
const error = ref("");
const elapsedMs = ref(0);
let tickTimer: number | null = null;

// DISM state
const dismResetBase = ref(false);
const dismResult = ref<DismCleanupResult | null>(null);

// CleanMgr / Windows upgrade state
const upgradeState = ref<WindowsUpgradeState | null>(null);
const cleanmgrLaunched = ref("");

// OneDrive dehydration state
const discoveredOneDrivePaths = ref<string[]>([]);
const selectedDehydratePath = ref(props.candidate.matched_paths[0] ?? "");
const minAgeDays = ref(props.candidate.min_age_days ?? 30);
const ageOptions = [...new Set([7, 14, 30, 60, 90, minAgeDays.value])].sort((a, b) => a - b);
const dehydrateResult = ref<DehydrationReport | null>(null);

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

const dehydratePaths = computed(() => [...new Set([
  ...props.candidate.matched_paths,
  ...discoveredOneDrivePaths.value.filter((path) => containsPath(props.drive, path)),
])]);
const dehydratePathOptions = computed(() =>
  dehydratePaths.value.map((p) => ({ value: p, label: p }))
);
const ageSelectOptions = computed(() =>
  ageOptions.map((d) => ({
    value: d,
    label: `${d} ${t("天前", "days")}`,
  }))
);

const selectedOneDriveBytes = computed(() => {
  const index = props.candidate.matched_paths.indexOf(selectedDehydratePath.value);
  if (index < 0) return undefined;
  return props.candidate.matched_path_sizes?.[index]
    ?? (props.candidate.matched_paths.length === 1 ? props.candidate.eligible_bytes : undefined);
});

watch(dehydratePaths, (paths) => {
  if (!paths.includes(selectedDehydratePath.value)) {
    selectedDehydratePath.value = paths[0] ?? "";
  }
});

watch([selectedDehydratePath, minAgeDays], () => {
  if (dehydrateResult.value?.dry_run) dehydrateResult.value = null;
});
watch(dismResetBase, () => {
  if (dismResult.value?.dry_run) dismResult.value = null;
});

async function loadToolData() {
  if (props.kind === "dism") return;
  loading.value = true;
  try {
    if (props.kind === "cleanmgr") {
      upgradeState.value = await invoke<WindowsUpgradeState>("get_windows_upgrade_state");
    } else {
      const report = await invoke<AccountsAuditReport>("inspect_accounts");
      discoveredOneDrivePaths.value = report.onedrive_folders
        .filter((folder) => folder.is_registered_active || folder.has_cloud_reparse_tag)
        .map((folder) => folder.path);
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    loading.value = false;
  }
}

const status = computed(() => {
  if (busy.value) return t("执行中…", "Running…");
  if (error.value || dismResult.value?.succeeded === false) return t("出错", "Error");
  if (dismResult.value) return dismResult.value.dry_run
    ? t("已预览", "Preview ready") : t("已完成", "Completed");
  if (cleanmgrLaunched.value) return t("已打开", "Opened");
  if (dehydrateResult.value) {
    if (dehydrateResult.value.dry_run) return t("已预估", "Estimate ready");
    return dehydrateResult.value.failed_files
      ? t("有失败项", "Some files failed") : t("已完成", "Completed");
  }
  return "";
});

const rowStatus = defineModel<string>("status");
watch(status, (value) => { rowStatus.value = value; }, { immediate: true });
let loaded = false;
watch(() => props.open, (open) => {
  if (open && !loaded) {
    loaded = true;
    void loadToolData();
  }
}, { immediate: true });

async function runDism(dryRun: boolean) {
  if (busy.value) return;
  const resetBase = dismResetBase.value;
  if (!dryRun) {
    const ok = await requestConfirm({
      title: t("开始 WinSxS 组件清理", "Start WinSxS Cleanup"),
      message: t(
        "将调用 Windows 官方 DISM 清理过期组件。若当前非管理员权限，系统会弹出 UAC 授权窗口，执行可能需要数分钟。",
        "Runs official Windows DISM component cleanup. A UAC prompt will appear if not elevated, and execution may take several minutes."
      ),
      detail: props.candidate.matched_paths[0] || "C:\\Windows\\WinSxS",
      warning: resetBase
        ? t(
            "已勾选「重置更新基线 (/ResetBase)」，执行后此前已安装的 Windows 更新将无法卸载。",
            "/ResetBase is selected — previously installed Windows updates can no longer be uninstalled."
          )
        : undefined,
      confirmText: t("开始清理", "Start cleanup"),
      cancelText: t("取消", "Cancel"),
      tone: resetBase ? "warn" : "primary",
      icon: "windows",
    });
    if (!ok || busy.value) return;
  }
  runningTools.add("dism");
  error.value = "";
  dismResult.value = null;
  startClock();
  try {
    const res = await invoke<DismCleanupResult>("run_dism_component_cleanup", {
      resetBase,
      dryRun,
    });
    dismResult.value = res;
    if (!dryRun && res.succeeded) {
      props.refreshAfterRun();
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    runningTools.delete("dism");
    stopClock();
  }
}

async function launchCleanmgr() {
  if (busy.value || loading.value) return;
  runningTools.add("cleanmgr");
  error.value = "";
  cleanmgrLaunched.value = "";
  try {
    cleanmgrLaunched.value = await invoke<string>("open_windows_cleanmgr", {
      drive: props.drive.slice(0, 2) || "C:",
    });
  } catch (e) {
    error.value = String(e);
  } finally {
    runningTools.delete("cleanmgr");
  }
}

async function runDehydrate(targetPath: string, dryRun: boolean) {
  if (busy.value || loading.value || !targetPath) return;
  try {
    const res = await releaseOneDriveFiles(targetPath, minAgeDays.value, dryRun, props.locale, () => {
      error.value = "";
      dehydrateResult.value = null;
      startClock();
    });
    if (!res) return;
    dehydrateResult.value = res;
    if (!dryRun) {
      props.refreshAfterRun();
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    stopClock();
  }
}

onUnmounted(stopClock);
</script>

<template>
  <div class="cd-content-stack">
    <div v-if="loading" class="cd-work-strip" role="status">
      <div class="flex items-center gap-2 text-xs">
        <span class="cd-spinner" aria-hidden="true" />
        <span>{{ t("正在只读核查系统状态…", "Inspecting state read-only…") }}</span>
      </div>
    </div>

    <div v-if="busy" class="cd-work-strip" role="status">
      <div class="flex items-center gap-2 text-xs">
        <span class="cd-spinner" aria-hidden="true" />
        <span class="font-medium" style="color: var(--cd-ink)">
          {{
            kind === "dism"
              ? t("正在运行 DISM（如提示 UAC，请在系统窗口确认）…", "Running DISM (approve UAC if prompted)…")
              : t("正在执行…", "Running…")
          }}
        </span>
        <span v-if="elapsedMs > 0" class="cd-code cd-muted ml-auto">
          {{ (elapsedMs / 1000).toFixed(1) }}s
        </span>
      </div>
      <div class="cd-progress-track cd-progress-track-thin">
        <div class="cd-progress-fill cd-progress-indeterminate" />
      </div>
    </div>

    <p v-if="error" class="cd-inline-note cd-error text-xs break-all" role="alert">{{ error }}</p>

    <template v-if="kind === 'dism'">
      <dl class="cd-space-summary">
        <div>
          <dt>{{ t("目标目录", "Target folder") }}</dt>
          <dd class="cd-code break-all" @contextmenu="candidate.matched_paths[0] && openPathMenu($event, candidate.matched_paths[0])">
            {{ candidate.matched_paths[0] || "C:\\Windows\\WinSxS" }}
          </dd>
        </div>
        <div>
          <dt>{{ t("扫描占用", "Scanned size") }}</dt>
          <dd>{{ formatBytes(candidate.eligible_bytes) }}</dd>
        </div>
      </dl>

      <label class="flex items-start gap-2 text-xs cursor-pointer select-none" style="color: var(--cd-ink-2)">
        <input :checked="dismResetBase" type="checkbox" class="mt-0.5" :disabled="busy" @change="dismResetBase = ($event.target as HTMLInputElement).checked" />
        <span>
          <strong>{{ t("重置更新基线 (/ResetBase)", "Reset update base (/ResetBase)") }}</strong>
          <span v-if="dismResetBase" class="block mt-0.5 cleanup-tool-warning">
            {{
              t(
                "执行后，此前已安装的 Windows 更新将无法卸载。",
                "Previously installed Windows updates cannot be uninstalled afterward."
              )
            }}
          </span>
        </span>
      </label>

      <div
        v-if="dismResult"
        class="cd-result-banner"
        role="status"
        :data-kind="dismResult.succeeded ? 'ok' : 'warn'"
      >
        <span class="cd-result-icon">
          <Icon :name="dismResult.succeeded ? 'check' : 'alert'" :size="15" />
        </span>
        <span class="min-w-0 flex-1 text-xs">
          <strong>
            {{
              dismResult.dry_run
                ? t("命令预览（未执行）", "Command preview (not executed)")
                : dismResult.succeeded
                  ? t("DISM 组件清理已完成", "DISM cleanup complete")
                  : t(`DISM 返回退出码 (${dismResult.exit_code})`, `DISM exited with code ${dismResult.exit_code}`)
            }}
          </strong>
          <code class="block cd-code mt-0.5 break-all">{{ dismResult.command_line }}</code>
          <pre v-if="dismResult.stdout_tail" class="mt-1 whitespace-pre-wrap text-[11px] cd-muted">{{ dismResult.stdout_tail }}</pre>
          <pre v-if="dismResult.stderr_tail" class="mt-1 whitespace-pre-wrap text-[11px] cd-error">{{ dismResult.stderr_tail }}</pre>
        </span>
      </div>
    </template>

    <template v-else-if="kind === 'cleanmgr'">
      <div
        v-if="upgradeState?.within_10_day_rollback_window"
        class="cd-result-banner"
        role="status"
        data-kind="warn"
      >
        <span class="cd-result-icon"><Icon name="alert" :size="15" /></span>
        <span class="min-w-0 flex-1 text-xs">
          <strong>{{ t("Windows.old 仍在 10 天回滚期内", "Windows.old is inside the 10-day rollback window") }}</strong>
          <span class="block mt-0.5">
            {{
              t(
                `创建于 ${upgradeState.windows_old_age_days ?? 0} 天前（${formatBytes(upgradeState.windows_old_bytes)}）。清除后将无法一键回退到升级前的 Windows 版本。`,
                `Created ${upgradeState.windows_old_age_days ?? 0}d ago (${formatBytes(upgradeState.windows_old_bytes)}). Removing it disables OS rollback.`
              )
            }}
          </span>
        </span>
      </div>

      <dl class="cd-space-summary">
        <div>
          <dt>{{ t("目标盘", "Target drive") }}</dt>
          <dd class="cd-code">{{ drive }}</dd>
        </div>
        <div v-if="upgradeState">
          <dt>Windows.old</dt>
          <dd>{{ upgradeState.windows_old_exists ? formatBytes(upgradeState.windows_old_bytes) : t("无", "None") }}</dd>
        </div>
        <div v-if="upgradeState">
          <dt>{{ t("升级暂存", "Upgrade staging") }}</dt>
          <dd>{{ formatBytes(upgradeState.upgrade_staging_bytes) }}</dd>
        </div>
        <div v-if="upgradeState">
          <dt>{{ t("更新下载缓存", "Update download") }}</dt>
          <dd>{{ formatBytes(upgradeState.update_download_bytes) }}</dd>
        </div>
      </dl>

      <ul v-if="candidate.matched_paths.length" class="cleanup-summary-list">
        <li v-for="(path, index) in candidate.matched_paths" :key="path" @contextmenu="openPathMenu($event, path)">
          <span class="cd-code truncate" :title="path">{{ path }}</span>
          <span v-if="candidate.matched_path_sizes?.[index] !== undefined" class="cd-number shrink-0">
            {{ formatBytes(candidate.matched_path_sizes[index]) }}
          </span>
        </li>
      </ul>

      <p class="cd-muted text-xs">
        {{
          candidate.rule_id === "win-explorer-thumbnail-cache"
            ? t("在磁盘清理中勾选「缩略图」后确认。", "Select Thumbnails in Disk Cleanup and confirm.")
            : t(
                "调用系统「磁盘清理」；清理系统更新或旧版安装请点击「清理系统文件」。",
                "Opens Windows Disk Cleanup. Select 'Clean up system files' to remove updates or previous installations."
              )
        }}
      </p>

      <div v-if="cleanmgrLaunched" class="cd-inline-note text-xs" role="status">
        <Icon name="check" :size="13" />
        <span>{{ t("已打开 Windows 磁盘清理", "Windows Disk Cleanup opened") }}</span>
      </div>
    </template>

    <template v-else-if="kind === 'dehydrate'">
      <div class="cd-control-row flex-wrap gap-3">
        <div class="cd-inline-field flex-1 min-w-0">
          <span class="whitespace-nowrap">{{ t("OneDrive 目录", "OneDrive folder") }}</span>
          <AppSelect
            v-model="selectedDehydratePath"
            class="flex-1 min-w-0"
            full-width
            :options="dehydratePathOptions"
            :disabled="busy"
            :aria-label="t('OneDrive 目录', 'OneDrive folder')"
          />
        </div>
        <div class="cd-inline-field shrink-0">
          <span class="whitespace-nowrap">{{ t("闲置阈值", "Inactive for") }}</span>
          <AppSelect
            v-model="minAgeDays"
            :options="ageSelectOptions"
            :disabled="busy"
            :aria-label="t('闲置阈值', 'Inactive threshold')"
          />
        </div>
      </div>

      <div v-if="selectedDehydratePath" class="cd-control-row flex-wrap justify-between" @contextmenu="openPathMenu($event, selectedDehydratePath)">
        <span class="cd-code break-all">{{ selectedDehydratePath }}</span>
        <span v-if="selectedOneDriveBytes !== undefined" class="cd-number">{{ formatBytes(selectedOneDriveBytes) }}</span>
      </div>

      <div
        v-if="dehydrateResult"
        class="cd-result-banner"
        role="status"
        :data-kind="dehydrateResult.failed_files > 0 ? 'warn' : 'ok'"
      >
        <span class="cd-result-icon">
          <Icon :name="dehydrateResult.failed_files > 0 ? 'alert' : 'check'" :size="15" />
        </span>
        <span class="min-w-0 flex-1 text-xs">
          <strong>
            {{
              dehydrateResult.dry_run
                ? t(
                    `预估可释放：${dehydrateResult.eligible_files} 个文件 · 约 ${formatBytes(dehydrateResult.reclaimable_bytes)}`,
                    `Estimated: ${dehydrateResult.eligible_files} eligible files · ~${formatBytes(dehydrateResult.reclaimable_bytes)}`
                  )
                : t(
                    `已释放本地空间：${dehydrateResult.dehydrated_files} 个文件 · 约 ${formatBytes(dehydrateResult.reclaimable_bytes)}`,
                    `Freed local space: ${dehydrateResult.dehydrated_files} files · ~${formatBytes(dehydrateResult.reclaimable_bytes)}`
                  )
            }}
          </strong>
          <span class="block cd-code break-all">{{ dehydrateResult.root_path }}</span>
          <small class="block cd-muted mt-0.5">
            {{
              t(
                `跳过已云端 ${dehydrateResult.skipped_already_cloud} 个 · 跳过常驻固定 ${dehydrateResult.skipped_pinned_files} 个${dehydrateResult.failed_files ? ` · 失败 ${dehydrateResult.failed_files} 个` : ""}`,
                `Already cloud: ${dehydrateResult.skipped_already_cloud} · Pinned skipped: ${dehydrateResult.skipped_pinned_files}${dehydrateResult.failed_files ? ` · Failed: ${dehydrateResult.failed_files}` : ""}`
              )
            }}
          </small>
          <ul v-if="dehydrateResult.sample_paths.length" class="mt-1.5 space-y-0.5 cd-code text-[11px] cd-muted">
            <li v-for="sp in dehydrateResult.sample_paths.slice(0, 6)" :key="sp" class="truncate" :title="sp">
              {{ sp }}
            </li>
          </ul>
          <ul v-if="dehydrateResult.errors.length" class="mt-1 space-y-0.5 text-[11px] cd-error">
            <li v-for="(err, idx) in dehydrateResult.errors.slice(0, 5)" :key="idx" class="break-all">{{ err }}</li>
          </ul>
        </span>
      </div>
    </template>

    <div class="cd-control-row flex-wrap">
    <template v-if="kind === 'dism'">
      <button type="button" class="cd-button cd-button-outline" :disabled="busy" @click="runDism(true)">
        {{ t("预览命令", "Preview command") }}
      </button>
      <button type="button" class="cd-button cd-button-primary" :disabled="busy" @click="runDism(false)">
        {{ t("开始清理", "Start cleanup") }}
      </button>
    </template>

    <template v-else-if="kind === 'cleanmgr'">
      <button type="button" class="cd-button cd-button-primary" :disabled="busy || loading" @click="launchCleanmgr">
        <Icon name="windows" :size="14" />
        {{ t("系统磁盘清理", "Disk Cleanup") }}
      </button>
    </template>

    <template v-else-if="kind === 'dehydrate'">
      <button
        type="button"
        class="cd-button cd-button-outline"
        :disabled="busy || loading || !selectedDehydratePath"
        @click="runDehydrate(selectedDehydratePath, true)"
      >
        {{ t("预估空间", "Estimate space") }}
      </button>
      <button
        type="button"
        class="cd-button cd-button-primary"
        :disabled="busy || loading || !selectedDehydratePath"
        @click="runDehydrate(selectedDehydratePath, false)"
      >
        <Icon name="cloud" :size="14" />
        {{ t("开始释放", "Free space") }}
      </button>
    </template>

    </div>
  </div>
</template>
