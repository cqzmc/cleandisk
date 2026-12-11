<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { openPathMenu, pushToast, requestConfirm, revealInExplorer } from "../uiFeedback";
import { oneDriveReleaseBusy, releaseOneDriveFiles } from "../oneDriveRelease";
import Icon from "./Icon.vue";
import RightDrawer from "./RightDrawer.vue";
import type { AccountsAuditReport, DehydrationReport, MsiAuditReport, ProfileDeleteResult } from "../types";

export type AuditKind = "msi_audit" | "accounts_audit";

const props = defineProps<{
  kind: AuditKind;
  open: boolean;
  locale: "zh" | "en";
}>();

const emit = defineEmits<{ completed: [] }>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const showDialog = ref(false);
const loading = ref(false);
const busy = ref(false);
const loadError = ref("");
const error = ref("");
const msiReport = ref<MsiAuditReport | null>(null);
const accountsReport = ref<AccountsAuditReport | null>(null);
const profileResult = ref<ProfileDeleteResult | null>(null);
const dehydrateResult = ref<DehydrationReport | null>(null);

const title = computed(() => props.kind === "msi_audit"
  ? t("Windows Installer 缓存审计", "Windows Installer Audit")
  : t("Microsoft 365 与账号审计", "Microsoft 365 & Accounts Audit"));

const removableProfiles = computed(() =>
  (accountsReport.value?.user_profiles ?? []).filter(
    (profile) => !profile.is_current_user && !profile.is_special_system
  )
);

async function loadReport() {
  if (loading.value) return;
  loading.value = true;
  loadError.value = "";
  try {
    if (props.kind === "msi_audit") {
      msiReport.value = await invoke<MsiAuditReport>("run_msi_audit");
    } else {
      accountsReport.value = await invoke<AccountsAuditReport>("inspect_accounts");
    }
  } catch (e) {
    loadError.value = String(e);
  } finally {
    loading.value = false;
  }
}

watch(() => props.open, (open) => {
  if (open && !msiReport.value && !accountsReport.value) void loadReport();
}, { immediate: true });

function openFullReport() {
  showDialog.value = true;
}

function close() {
  if (busy.value) return;
  showDialog.value = false;
}

async function releaseAccountFiles(path: string) {
  if (busy.value) return;
  try {
    const report = await releaseOneDriveFiles(path, 30, false, props.locale, () => {
      busy.value = true;
      error.value = "";
      dehydrateResult.value = null;
    });
    if (!report) return;
    dehydrateResult.value = report;
    await loadReport();
    emit("completed");
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

async function runDeleteProfile(sid: string, profilePath: string, dryRun: boolean) {
  if (busy.value) return;
  if (!dryRun) {
    const ok = await requestConfirm({
      title: t("永久移除用户配置", "Remove User Profile"),
      message: t(
        "将调用 Windows 官方 DeleteProfileW 移除该离线用户配置文件。",
        "Removes this unloaded local user profile via Windows DeleteProfileW."
      ),
      detail: profilePath,
      warning: t(
        "此操作不可撤销，请确认该目录内已无未备份的个人文件。",
        "This action cannot be undone. Confirm no unbacked-up personal files remain."
      ),
      confirmText: t("移除用户配置文件", "Remove user profile"),
      cancelText: t("取消", "Cancel"),
      tone: "danger",
      icon: "trash",
    });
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
      await loadReport();
      emit("completed");
    }
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div class="cd-content-stack">
    <p v-if="loading" class="cd-muted text-xs" role="status">{{ t("正在生成审计报告…", "Loading audit report…") }}</p>
    <div v-if="loadError" class="cd-control-row flex-wrap">
      <p class="cd-inline-note cd-error text-xs break-all" role="alert">{{ loadError }}</p>
      <button type="button" class="cd-button cd-button-outline cd-button-xs" @click="loadReport">
        {{ t("重试", "Retry") }}
      </button>
    </div>

    <template v-if="msiReport">
      <dl class="cd-space-summary">
        <div>
          <dt>{{ t("总占用", "Total size") }}</dt>
          <dd>{{ formatBytes(msiReport.total_bytes) }} · {{ msiReport.total_msi_msp_files }}</dd>
        </div>
        <div>
          <dt>{{ t("已登记依赖", "Referenced") }}</dt>
          <dd>{{ formatBytes(msiReport.referenced_bytes) }} · {{ msiReport.referenced_files }}</dd>
        </div>
        <div>
          <dt>{{ t("未引用包（只读）", "Unreferenced (read-only)") }}</dt>
          <dd>{{ formatBytes(msiReport.orphan_bytes) }} · {{ msiReport.orphan_files }}</dd>
        </div>
      </dl>
      <ul v-if="msiReport.top_products.length" class="cleanup-summary-list">
        <li v-for="product in msiReport.top_products.slice(0, 3)" :key="product.package_path">
          <span class="truncate" :title="product.display_name">{{ product.display_name }}</span>
          <span class="cd-number">{{ formatBytes(product.bytes) }}</span>
        </li>
      </ul>
    </template>

    <dl v-else-if="accountsReport" class="cd-space-summary">
      <div>
        <dt>Outlook</dt>
        <dd>{{ t(`${accountsReport.outlook_stores.length} 个文件`, `${accountsReport.outlook_stores.length} stores`) }}</dd>
      </div>
      <div>
        <dt>OneDrive</dt>
        <dd>{{ t(`${accountsReport.onedrive_folders.length} 个目录`, `${accountsReport.onedrive_folders.length} folders`) }}</dd>
      </div>
      <div>
        <dt>{{ t("WAM 登录缓存", "WAM sign-in cache") }}</dt>
        <dd>{{ formatBytes(accountsReport.wam_cache_bytes) }}</dd>
      </div>
      <div>
        <dt>{{ t("其他本地用户配置", "Other local profiles") }}</dt>
        <dd>{{ removableProfiles.length }}</dd>
      </div>
    </dl>

    <button
      v-if="msiReport || accountsReport"
      type="button"
      class="cd-button cd-button-outline cd-button-xs self-start"
      aria-haspopup="dialog"
      @click="openFullReport"
    >
      {{ t("查看完整审计", "View full audit") }}
    </button>
  </div>

  <RightDrawer
    :open="showDialog"
    :title="title"
    :locale="locale"
    :closable="!busy"
    @close="close"
  >
    <p v-if="busy" class="cd-work-strip" role="status">{{ t("正在执行…", "Running…") }}</p>
    <p v-if="error || loadError" class="cd-inline-note cd-error text-xs break-all" role="alert">{{ error || loadError }}</p>

    <template v-if="msiReport">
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
          <dt>{{ t("未引用包（只读）", "Unreferenced") }}</dt>
          <dd>{{ formatBytes(msiReport.orphan_bytes) }} ({{ msiReport.orphan_files }})</dd>
        </div>
      </dl>

      <div v-if="msiReport.top_products.length" class="approval-paths">
        <div
          v-for="prod in msiReport.top_products"
          :key="prod.package_path"
          @contextmenu="openPathMenu($event, prod.package_path)"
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
            "请通过 Windows「设置 → 应用」卸载闲置软件以自动回收 MSI 缓存，避免破坏修复与卸载功能。",
            "Uninstall unused large suites from Windows Settings → Apps so Windows cleanly reclaims their MSI cache without breaking repair/uninstall."
          )
        }}
      </p>
    </template>

    <!-- 5. Microsoft 365 Accounts / Outlook / WAM / Profiles Audit -->
    <template v-else-if="accountsReport">
      <div v-if="accountsReport.outlook_stores.length" class="cd-content-stack gap-1.5">
        <h3 class="text-xs font-semibold" style="color: var(--cd-ink)">
          {{ t("Outlook 离线缓存与本地归档", "Outlook offline caches & archives") }}
        </h3>
        <div class="approval-paths">
          <div
            v-for="store in accountsReport.outlook_stores"
            :key="store.path"
            @contextmenu="openPathMenu($event, store.path)"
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
            @contextmenu="openPathMenu($event, od.path)"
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
                :disabled="busy || oneDriveReleaseBusy"
                @click="releaseAccountFiles(od.path)"
              >
                {{ t("释放空间", "Free space") }}
              </button>
            </div>
          </div>
        </div>
        <p v-if="dehydrateResult" class="cd-inline-note text-xs break-all" role="status">
          {{ dehydrateResult.root_path }} · {{ t(
            `已转换 ${dehydrateResult.dehydrated_files} 个文件，约释放 ${formatBytes(dehydrateResult.reclaimable_bytes)}，失败 ${dehydrateResult.failed_files} 个`,
            `Converted ${dehydrateResult.dehydrated_files} files, freed ~${formatBytes(dehydrateResult.reclaimable_bytes)}, ${dehydrateResult.failed_files} failed`,
          ) }}
        </p>
      </div>

      <div class="cd-inline-note text-xs">
        <span>
          <strong>{{ t("微软登录令牌缓存 (WAM)", "Microsoft WAM Identity Cache") }}：</strong>
          {{ formatBytes(accountsReport.wam_cache_bytes) }} ·
          {{
            t(
              "保存 M365 / Teams / OneDrive 登录令牌，异常时请关闭 Office 后重新登录。",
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
                {{ t("预检", "Check") }}
              </button>
              <button
                type="button"
                class="cd-button cd-button-outline cd-button-xs"
                :disabled="busy || prof.is_loaded"
                @click="runDeleteProfile(prof.sid, prof.profile_path, false)"
              >
                {{ t("移除", "Remove") }}
              </button>
            </div>
          </div>
        </div>
        <p v-if="profileResult" class="cd-inline-note text-xs" role="status">{{ profileResult.message }}</p>
      </div>
    </template>

    <template #footer>
      <button type="button" class="cd-button cd-button-quiet" :disabled="busy" @click="close">
        {{ t("关闭", "Close") }}
      </button>

      <template v-if="msiReport">
        <button
          type="button"
          class="cd-button cd-button-outline"
          @click="revealInExplorer(msiReport.installer_dir, locale)"
        >
          <Icon name="folder" :size="14" />
          {{ t("打开目录", "Open folder") }}
        </button>
      </template>
    </template>
  </RightDrawer>
</template>
