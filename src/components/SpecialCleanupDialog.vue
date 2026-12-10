<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { openPathMenu, pushToast, revealInExplorer } from "../uiFeedback";
import Icon from "./Icon.vue";
import PathContextMenu from "./PathContextMenu.vue";
import type {
  AccountsAuditReport,
  CandidateMatch,
  DehydrationReport,
  DismCleanupResult,
  MsiAuditReport,
  ProfileDeleteResult,
  WindowsUpgradeState,
} from "../types";

export type SpecialActionKind = "dism" | "cleanmgr" | "dehydrate" | "msi_audit" | "accounts_audit";

const props = defineProps<{
  kind: SpecialActionKind;
  candidate: CandidateMatch;
  drive: string;
  locale: "zh" | "en";
}>();

const emit = defineEmits<{
  close: [];
  completed: [];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const dialog = ref<HTMLDialogElement | null>(null);
const loading = ref(false);
const busy = ref(false);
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
const dehydratePaths = ref<string[]>([...props.candidate.matched_paths]);
const selectedDehydratePath = ref(props.candidate.matched_paths[0] ?? "");
const minAgeDays = ref(props.candidate.min_age_days ?? 30);
const dehydrateResult = ref<DehydrationReport | null>(null);

// MSI audit state
const msiReport = ref<MsiAuditReport | null>(null);

// Accounts & profiles audit state
const accountsReport = ref<AccountsAuditReport | null>(null);
const profileResult = ref<ProfileDeleteResult | null>(null);

const title = computed(() => {
  switch (props.kind) {
    case "dism":
      return t("WinSxS 官方 DISM 组件清理", "Official DISM WinSxS Cleanup");
    case "cleanmgr":
      return t("Windows 系统文件清理", "Windows System Cleanup");
    case "dehydrate":
      return t("OneDrive 本地冷文件脱水", "OneDrive Cloud Dehydration");
    case "msi_audit":
      return t("Windows Installer (.msi/.msp) 审计", "Windows Installer Audit");
    case "accounts_audit":
      return t("Microsoft 365 账号与邮箱审计", "Microsoft 365 & Accounts Audit");
  }
});

const subtitle = computed(() => {
  switch (props.kind) {
    case "dism":
      return t(
        "通过微软官方 DISM 接口清理过期系统组件，不直接删除 WinSxS 硬链接。",
        "Uses Microsoft DISM to clean superseded components without directly deleting WinSxS hardlinks."
      );
    case "cleanmgr":
      return t(
        "通过 Windows 内置「磁盘清理」安全移除系统更新缓存与旧版系统备份。",
        "Uses built-in Windows Disk Cleanup to safely remove update caches and previous Windows backups."
      );
    case "dehydrate":
      return t(
        "将长期未改动的本地实体文件转为 0 字节云占位符，云端文件完整保留，自动跳过「始终保留」文件。",
        "Converts cold local copies into 0-byte cloud placeholders. Cloud data stays intact; pinned files are skipped."
      );
    case "msi_audit":
      return t(
        "只读核对已安装软件与未引用安装包；切勿直接删文件，请通过系统卸载不需要的大型套件释放空间。",
        "Read-only audit of registered vs unreferenced packages. Uninstall unused suites rather than deleting directly."
      );
    case "accounts_audit":
      return t(
        "核对 Outlook 离线缓存 (.ost)、受保护归档 (.pst)、OneDrive 目录、WAM 令牌与旧用户配置文件。",
        "Inspects Outlook stores (.ost/.pst), OneDrive folders, WAM cache, and local Windows user profiles."
      );
  }
});

const removableProfiles = computed(() =>
  (accountsReport.value?.user_profiles ?? []).filter(
    (p) => !p.is_current_user && !p.is_special_system
  )
);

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

function close() {
  if (!busy.value) emit("close");
}

async function loadInitialData() {
  error.value = "";
  if (props.kind === "cleanmgr") {
    loading.value = true;
    try {
      upgradeState.value = await invoke<WindowsUpgradeState>("get_windows_upgrade_state");
    } catch (e) {
      error.value = String(e);
    } finally {
      loading.value = false;
    }
  } else if (props.kind === "msi_audit") {
    loading.value = true;
    try {
      msiReport.value = await invoke<MsiAuditReport>("run_msi_audit");
    } catch (e) {
      error.value = String(e);
    } finally {
      loading.value = false;
    }
  } else if (props.kind === "accounts_audit" || props.kind === "dehydrate") {
    loading.value = true;
    try {
      const report = await invoke<AccountsAuditReport>("inspect_accounts");
      accountsReport.value = report;
      if (props.kind === "dehydrate") {
        const merged = [
          ...new Set([
            ...props.candidate.matched_paths,
            ...report.onedrive_folders
              .filter((f) => f.is_registered_active || f.has_cloud_reparse_tag)
              .map((f) => f.path),
          ]),
        ];
        dehydratePaths.value = merged;
        if (!selectedDehydratePath.value && merged.length) {
          selectedDehydratePath.value = merged[0];
        }
      }
    } catch (e) {
      if (props.kind === "accounts_audit") error.value = String(e);
    } finally {
      loading.value = false;
    }
  }
}

async function runDism(dryRun: boolean) {
  if (busy.value) return;
  if (!dryRun) {
    const warn = dismResetBase.value
      ? t(
          "\n注意：已勾选 /ResetBase，执行后此前已安装的 Windows 更新将无法卸载。",
          "\nNote: /ResetBase is checked — previously installed Windows updates can no longer be uninstalled."
        )
      : "";
    const ok = window.confirm(
      t(
        `确认执行官方 DISM 组件存储清理？\n若当前非管理员权限，将弹出系统 UAC 授权窗口，执行可能耗时数分钟。${warn}`,
        `Run official DISM component store cleanup?\nA Windows UAC prompt will appear if not elevated; this may take several minutes.${warn}`
      )
    );
    if (!ok) return;
  }
  busy.value = true;
  error.value = "";
  dismResult.value = null;
  startClock();
  try {
    const res = await invoke<DismCleanupResult>("run_dism_component_cleanup", {
      resetBase: dismResetBase.value,
      dryRun,
    });
    dismResult.value = res;
    if (!dryRun && res.succeeded) {
      pushToast(t("DISM 组件清理已完成", "DISM component cleanup complete"), "ok");
      emit("completed");
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
    stopClock();
  }
}

async function launchCleanmgr() {
  if (busy.value) return;
  busy.value = true;
  error.value = "";
  try {
    cleanmgrLaunched.value = await invoke<string>("open_windows_cleanmgr", {
      drive: props.drive.slice(0, 2) || "C:",
    });
    pushToast(
      t(
        "已启动 Windows 磁盘清理，请在弹窗中点击「清理系统文件」",
        "Launched Windows Disk Cleanup — click 'Clean up system files' for OS items"
      ),
      "ok",
      4500
    );
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

async function runDehydrate(targetPath: string, dryRun: boolean) {
  if (busy.value || !targetPath) return;
  if (!dryRun) {
    const ok = window.confirm(
      t(
        `确认对以下 OneDrive 目录执行云端脱水（释放 ${minAgeDays.value} 天前冷文件的本地空间）？\n${targetPath}\n云端文件不会被删除，随时双击可按需下载。`,
        `Dehydrate cold files (>${minAgeDays.value}d) in this OneDrive folder?\n${targetPath}\nCloud files are preserved and download on demand.`
      )
    );
    if (!ok) return;
  }
  busy.value = true;
  error.value = "";
  dehydrateResult.value = null;
  startClock();
  try {
    const res = await invoke<DehydrationReport>("dehydrate_onedrive", {
      path: targetPath,
      minAgeDays: minAgeDays.value,
      dryRun,
    });
    dehydrateResult.value = res;
    if (!dryRun) {
      pushToast(
        t(
          `已转换 ${res.dehydrated_files} 个文件为云占位符（约释放 ${formatBytes(res.reclaimable_bytes)}）`,
          `Dehydrated ${res.dehydrated_files} files (~${formatBytes(res.reclaimable_bytes)})`
        ),
        "ok",
        4500
      );
      emit("completed");
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
    stopClock();
  }
}

async function runDeleteProfile(sid: string, profilePath: string, dryRun: boolean) {
  if (busy.value) return;
  if (!dryRun) {
    const ok = window.confirm(
      t(
        `确认通过 Windows 官方 DeleteProfileW 永久移除该离线用户配置文件？\n${profilePath}\n此操作不可回滚，请确认其中无未备份个人资料。`,
        `Permanently remove this unloaded user profile via Windows DeleteProfileW?\n${profilePath}\nThis cannot be rolled back.`
      )
    );
    if (!ok) return;
  }
  busy.value = true;
  error.value = "";
  profileResult.value = null;
  try {
    const res = await invoke<ProfileDeleteResult>("delete_windows_profile", {
      sid,
      profilePath,
      dryRun,
    });
    profileResult.value = res;
    if (!dryRun && res.succeeded) {
      pushToast(t("已移除用户配置文件", "User profile removed"), "ok");
      await loadInitialData();
      emit("completed");
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

onMounted(() => {
  dialog.value?.showModal();
  void loadInitialData();
});

onUnmounted(stopClock);
</script>

<template>
  <dialog
    ref="dialog"
    class="cd-dialog cd-approval"
    aria-labelledby="special-cleanup-title"
    @cancel.prevent="close"
  >
    <div class="cd-approval-header">
      <div class="min-w-0">
        <h2 id="special-cleanup-title">{{ title }}</h2>
        <p>{{ subtitle }}</p>
      </div>
      <button
        type="button"
        class="cd-button cd-button-quiet cd-button-icon"
        autofocus
        :aria-label="t('关闭', 'Close')"
        :disabled="busy"
        @click="close"
      >
        <Icon name="x" :size="16" />
      </button>
    </div>

    <div class="cd-content-stack cd-approval-body">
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
                ? t("正在运行 DISM（若弹出 UAC 请确认，完成后自动返回）…", "Running DISM (approve UAC if prompted)…")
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

      <!-- 1. DISM Component Store Cleanup -->
      <template v-if="kind === 'dism'">
        <dl class="cd-space-summary">
          <div>
            <dt>{{ t("目标组件存储", "Component store") }}</dt>
            <dd class="cd-code">{{ candidate.matched_paths[0] || "C:\\Windows\\WinSxS" }}</dd>
          </div>
          <div>
            <dt>{{ t("当前占用", "Measured size") }}</dt>
            <dd>{{ formatBytes(candidate.eligible_bytes) }}</dd>
          </div>
        </dl>

        <label class="flex items-start gap-2 text-xs cursor-pointer select-none" style="color: var(--cd-ink-2)">
          <input v-model="dismResetBase" type="checkbox" class="mt-0.5" :disabled="busy" />
          <span>
            <strong>{{ t("深度重置基线 (/ResetBase)", "Reset update base (/ResetBase)") }}</strong>
            <span class="block cd-muted mt-0.5">
              {{
                t(
                  "释放更多空间，但执行后将无法卸载此前已安装的 Windows 更新（系统运行不受影响）。",
                  "Reclaims more space, but previously installed Windows updates cannot be uninstalled afterward."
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
                  ? t("试运行校验通过", "Dry-run OK")
                  : dismResult.succeeded
                    ? t("DISM 组件清理完成", "DISM cleanup completed")
                    : t(`DISM 返回非零退出码 (${dismResult.exit_code})`, `DISM exited with code ${dismResult.exit_code}`)
              }}
            </strong>
            <code class="block cd-code mt-0.5 break-all">{{ dismResult.command_line }}</code>
            <pre v-if="dismResult.stdout_tail" class="mt-1 whitespace-pre-wrap text-[11px] cd-muted">{{ dismResult.stdout_tail }}</pre>
            <pre v-if="dismResult.stderr_tail" class="mt-1 whitespace-pre-wrap text-[11px] cd-error">{{ dismResult.stderr_tail }}</pre>
          </span>
        </div>
      </template>

      <!-- 2. Windows Disk Cleanup (cleanmgr) -->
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

        <dl v-if="upgradeState" class="cd-space-summary">
          <div>
            <dt>Windows.old</dt>
            <dd>{{ upgradeState.windows_old_exists ? formatBytes(upgradeState.windows_old_bytes) : t("无", "None") }}</dd>
          </div>
          <div>
            <dt>{{ t("升级暂存", "Upgrade staging") }}</dt>
            <dd>{{ formatBytes(upgradeState.upgrade_staging_bytes) }}</dd>
          </div>
          <div>
            <dt>{{ t("更新下载缓存", "Update download") }}</dt>
            <dd>{{ formatBytes(upgradeState.update_download_bytes) }}</dd>
          </div>
        </dl>

        <p class="cd-muted text-xs">
          {{
            t(
              "点击下方按钮将打开 Windows 原生磁盘清理工具。如需清理「以前的 Windows 安装」或「Windows 更新清理」，请在该窗口中点击「清理系统文件」。",
              "Clicking below opens Windows Disk Cleanup. Select 'Clean up system files' inside it to clear previous Windows installations or update caches."
            )
          }}
        </p>

        <div v-if="cleanmgrLaunched" class="cd-inline-note text-xs" role="status">
          <Icon name="check" :size="13" />
          <span>{{ cleanmgrLaunched }}</span>
        </div>
      </template>

      <!-- 3. OneDrive Cloud Dehydration -->
      <template v-else-if="kind === 'dehydrate'">
        <div class="cd-control-row flex-wrap gap-3">
          <label class="cd-inline-field flex-1 min-w-0">
            <span class="whitespace-nowrap">{{ t("OneDrive 目录", "OneDrive folder") }}</span>
            <select v-model="selectedDehydratePath" class="cd-field cd-code flex-1 min-w-0" :disabled="busy">
              <option v-for="p in dehydratePaths" :key="p" :value="p">{{ p }}</option>
            </select>
          </label>
          <label class="cd-inline-field shrink-0">
            <span class="whitespace-nowrap">{{ t("冷文件阈值", "Inactive for") }}</span>
            <select v-model.number="minAgeDays" class="cd-field" :disabled="busy">
              <option v-for="d in [7, 14, 30, 60, 90]" :key="d" :value="d">
                {{ d }} {{ t("天前", "days") }}
              </option>
            </select>
          </label>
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
                      `试运行：可脱水 ${dehydrateResult.eligible_files} 个文件 · 预计释放 ${formatBytes(dehydrateResult.reclaimable_bytes)}`,
                      `Dry run: ${dehydrateResult.eligible_files} eligible files · ${formatBytes(dehydrateResult.reclaimable_bytes)}`
                    )
                  : t(
                      `已脱水 ${dehydrateResult.dehydrated_files} 个文件 · 预计释放 ${formatBytes(dehydrateResult.reclaimable_bytes)}`,
                      `Dehydrated ${dehydrateResult.dehydrated_files} files · ${formatBytes(dehydrateResult.reclaimable_bytes)}`
                    )
              }}
            </strong>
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

      <!-- 4. Windows Installer MSI Audit -->
      <template v-else-if="kind === 'msi_audit' && msiReport">
        <dl class="cd-space-summary">
          <div>
            <dt>{{ t("总计 (.msi/.msp)", "Total packages") }}</dt>
            <dd>{{ formatBytes(msiReport.total_bytes) }} ({{ msiReport.total_msi_msp_files }})</dd>
          </div>
          <div>
            <dt>{{ t("已登记依赖", "Referenced") }}</dt>
            <dd>{{ formatBytes(msiReport.referenced_bytes) }} ({{ msiReport.referenced_files }})</dd>
          </div>
          <div>
            <dt>{{ t("未引用包（只读审计）", "Unreferenced") }}</dt>
            <dd>{{ formatBytes(msiReport.orphan_bytes) }} ({{ msiReport.orphan_files }})</dd>
          </div>
        </dl>

        <div v-if="msiReport.top_products.length" class="approval-paths">
          <div
            v-for="prod in msiReport.top_products"
            :key="prod.package_path"
            @contextmenu="openPathMenu($event, prod.package_path, { inDialog: true })"
          >
            <span class="min-w-0">
              <span class="block truncate font-medium">{{ prod.display_name }}</span>
              <small class="cd-code cd-muted truncate block" :title="prod.package_path">{{ prod.package_path }}</small>
            </span>
            <strong class="cd-number shrink-0">{{ formatBytes(prod.bytes) }}</strong>
          </div>
        </div>

        <p class="cd-muted text-xs">
          {{
            t(
              "建议前往「Windows 设置 → 应用 → 已安装的应用」卸载不再使用的大型软件，系统会自动回收对应的 MSI 缓存，避免破坏修复和卸载功能。",
              "Uninstall unused large suites from Windows Settings → Apps so Windows cleanly reclaims their MSI cache without breaking repair/uninstall."
            )
          }}
        </p>
      </template>

      <!-- 5. Microsoft 365 Accounts / Outlook / WAM / Profiles Audit -->
      <template v-else-if="kind === 'accounts_audit' && accountsReport">
        <div v-if="accountsReport.outlook_stores.length" class="cd-content-stack gap-1.5">
          <h3 class="text-xs font-semibold" style="color: var(--cd-ink)">
            {{ t("Outlook 离线缓存与本地归档", "Outlook offline caches & archives") }}
          </h3>
          <div class="approval-paths">
            <div
              v-for="store in accountsReport.outlook_stores"
              :key="store.path"
              @contextmenu="openPathMenu($event, store.path, { inDialog: true })"
            >
              <span class="min-w-0">
                <span class="flex items-center gap-1.5 flex-wrap">
                  <strong class="cd-code truncate">{{ store.file_name }}</strong>
                  <span
                    v-if="store.is_protected_pst"
                    class="sp-tag"
                    style="color: var(--cd-danger-ink)"
                  >
                    {{ t("L0 永久保护 (.pst)", "L0 Protected (.pst)") }}
                  </span>
                  <span
                    v-else-if="store.likely_orphan"
                    class="sp-tag"
                    style="color: var(--cd-warn-ink)"
                  >
                    {{ t("超过 30 天未写入", ">30d inactive") }}
                  </span>
                </span>
                <small class="block cd-muted mt-0.5">
                  {{ locale === "zh" ? store.recommendation_zh : store.recommendation_en }}
                </small>
              </span>
              <div class="flex items-center gap-2 shrink-0">
                <strong class="cd-number">{{ formatBytes(store.size_bytes) }}</strong>
                <button
                  type="button"
                  class="cd-button cd-button-quiet cd-button-xs"
                  @click="revealInExplorer(store.path, locale)"
                >
                  {{ t("打开位置", "Reveal") }}
                </button>
              </div>
            </div>
          </div>
        </div>

        <div v-if="accountsReport.onedrive_folders.length" class="cd-content-stack gap-1.5">
          <h3 class="text-xs font-semibold" style="color: var(--cd-ink)">
            {{ t("OneDrive 同步目录", "OneDrive sync folders") }}
          </h3>
          <div class="approval-paths">
            <div
              v-for="od in accountsReport.onedrive_folders"
              :key="od.path"
              @contextmenu="openPathMenu($event, od.path, { inDialog: true })"
            >
              <span class="min-w-0">
                <span class="cd-code truncate block" :title="od.path">{{ od.path }}</span>
                <small class="cd-muted block mt-0.5">
                  {{ t("本地", "Local") }} {{ od.local_hydrated_files.toLocaleString() }} ·
                  {{ t("仅云端", "Cloud") }} {{ od.cloud_only_files.toLocaleString() }} ·
                  {{ locale === "zh" ? od.recommendation_zh : od.recommendation_en }}
                </small>
              </span>
              <div class="flex items-center gap-2 shrink-0">
                <strong class="cd-number">{{ formatBytes(od.ondisk_bytes) }}</strong>
                <button
                  v-if="(od.is_registered_active || od.has_cloud_reparse_tag) && od.local_hydrated_files > 0"
                  type="button"
                  class="cd-button cd-button-outline cd-button-xs"
                  :disabled="busy"
                  @click="runDehydrate(od.path, false)"
                >
                  {{ t("释放空间", "Free space") }}
                </button>
              </div>
            </div>
          </div>
        </div>

        <div class="cd-inline-note text-xs">
          <span>
            <strong>{{ t("微软登录令牌缓存 (WAM)", "Microsoft WAM Identity Cache") }}：</strong>
            {{ formatBytes(accountsReport.wam_cache_bytes) }} ·
            {{
              t(
                "保存 M365/Teams/OneDrive 多账号登录凭证；如账号异常可在关闭所有 Office 应用后重置登录。",
                "Stores M365/Teams/OneDrive sign-in tokens; sign out & back in after closing Office apps if resetting."
              )
            }}
          </span>
        </div>

        <div v-if="removableProfiles.length" class="cd-content-stack gap-1.5">
          <h3 class="text-xs font-semibold" style="color: var(--cd-ink)">
            {{ t("其他本地用户配置文件", "Other local Windows user profiles") }}
          </h3>
          <div class="approval-paths">
            <div v-for="prof in removableProfiles" :key="prof.sid">
              <span class="min-w-0">
                <strong class="block truncate">{{ prof.username }}</strong>
                <small class="cd-code cd-muted truncate block" :title="prof.profile_path">
                  {{ prof.profile_path }} · {{ prof.is_loaded ? t("已挂载（不可删）", "Loaded") : t("未挂载", "Unloaded") }}
                </small>
              </span>
              <div class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="cd-button cd-button-quiet cd-button-xs"
                  :disabled="busy || prof.is_loaded"
                  @click="runDeleteProfile(prof.sid, prof.profile_path, true)"
                >
                  {{ t("检测", "Dry run") }}
                </button>
                <button
                  type="button"
                  class="cd-button cd-button-outline cd-button-xs"
                  :disabled="busy || prof.is_loaded"
                  @click="runDeleteProfile(prof.sid, prof.profile_path, false)"
                >
                  {{ t("移除配置", "Remove") }}
                </button>
              </div>
            </div>
          </div>
          <p v-if="profileResult" class="cd-inline-note text-xs" role="status">{{ profileResult.message }}</p>
        </div>
      </template>
    </div>

    <div class="cd-control-row cd-approval-footer">
      <button type="button" class="cd-button cd-button-quiet" :disabled="busy" @click="close">
        {{ t("关闭", "Close") }}
      </button>

      <template v-if="kind === 'dism'">
        <button type="button" class="cd-button cd-button-outline" :disabled="busy" @click="runDism(true)">
          {{ t("试运行", "Dry run") }}
        </button>
        <button type="button" class="cd-button cd-button-primary" :disabled="busy" @click="runDism(false)">
          {{ t("执行 DISM 清理", "Run DISM cleanup") }}
        </button>
      </template>

      <template v-else-if="kind === 'cleanmgr'">
        <button type="button" class="cd-button cd-button-primary" :disabled="busy" @click="launchCleanmgr">
          <Icon name="windows" :size="14" />
          {{ t("启动 Windows 磁盘清理", "Open Disk Cleanup") }}
        </button>
      </template>

      <template v-else-if="kind === 'dehydrate'">
        <button
          type="button"
          class="cd-button cd-button-outline"
          :disabled="busy || !selectedDehydratePath"
          @click="runDehydrate(selectedDehydratePath, true)"
        >
          {{ t("试运行预览", "Dry run") }}
        </button>
        <button
          type="button"
          class="cd-button cd-button-primary"
          :disabled="busy || !selectedDehydratePath"
          @click="runDehydrate(selectedDehydratePath, false)"
        >
          <Icon name="cloud" :size="14" />
          {{ t("释放本地空间", "Free up local space") }}
        </button>
      </template>

      <template v-else-if="kind === 'msi_audit' && msiReport">
        <button
          type="button"
          class="cd-button cd-button-outline"
          @click="revealInExplorer(msiReport.installer_dir, locale)"
        >
          <Icon name="folder" :size="14" />
          {{ t("打开 Installer 目录", "Open Installer folder") }}
        </button>
      </template>
    </div>
    <PathContextMenu :locale="locale" in-dialog />
  </dialog>
</template>
