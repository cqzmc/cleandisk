<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watchEffect } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes, formatSignedBytes } from "../format";
import { aiAppsState, toMiB, type AiContextItem, type AiLocalItemMeta } from "../aiContext";
import { openPathMenu, pushToast, requestConfirm, revealInExplorer } from "../uiFeedback";
import { cleanupError } from "../checkedCleanup";
import AppSelect from "./AppSelect.vue";
import Icon from "./Icon.vue";
import RightDrawer from "./RightDrawer.vue";
import type {
  AppLeftoverCleanResult,
  AppLeftoverReport,
  InstalledAppEntry,
  LeftoverRegistryItem,
  UninstallLaunchResult,
  VaultMode,
} from "../types";

const props = defineProps<{
  locale: "zh" | "en";
  defaultTrack: VaultMode;
  defaultCoolingHours: number;
  crossDriveFallback?: string;
}>();

const emit = defineEmits<{
  "refresh-overview": [];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const apps = ref<InstalledAppEntry[]>([]);
const loading = ref(false);
const error = ref("");
const query = ref("");
const filterMode = ref<"all" | "stale">("all");
const sortBy = ref<"size" | "name" | "date">("size");
const measuredBytes = ref<Record<string, number | null>>({});
const autoMeasuring = ref(false);
let pendingFocusReload = false;

// Active uninstall & leftover drawer state
const busyAppId = ref("");
const activeApp = ref<InstalledAppEntry | null>(null);
const scanningLeftovers = ref(false);
const leftoverReport = ref<AppLeftoverReport | null>(null);
const selectedFilePaths = ref<Set<string>>(new Set());
const selectedRegKeys = ref<Set<string>>(new Set());
const safeTrack = (): VaultMode => props.defaultTrack === "same_volume" ? "same_volume" : "recycle_bin";
const cleanTrack = ref<VaultMode>(safeTrack());
let disposed = false;
const checkingLeftovers = ref(false);
const cleaningLeftovers = ref(false);
const cleanResult = ref<AppLeftoverCleanResult | null>(null);
const drawerError = ref("");

const drawerOpen = computed(
  () =>
    !!busyAppId.value ||
    scanningLeftovers.value ||
    cleaningLeftovers.value ||
    leftoverReport.value !== null ||
    cleanResult.value !== null ||
    (!!activeApp.value && !!drawerError.value)
);

const drawerBusy = computed(
  () => !!busyAppId.value || scanningLeftovers.value || cleaningLeftovers.value
);

const drawerTitle = computed(() => {
  if (busyAppId.value) return t("正在卸载", "Uninstalling");
  if (scanningLeftovers.value) return t("正在检测残留", "Scanning leftovers");
  if (checkingLeftovers.value) return t("正在核对残留", "Checking leftovers");
  if (cleaningLeftovers.value) return t("正在清理残留", "Cleaning leftovers");
  if (cleanResult.value) return t("清理完成", "Cleanup complete");
  return t("残留检测", "Leftover review");
});

const drawerSubtitle = computed(
  () => activeApp.value?.name ?? leftoverReport.value?.app_name ?? ""
);

const sortOptions = computed(() => [
  { value: "size" as const, label: t("按占用", "By size") },
  { value: "date" as const, label: t("按日期", "By date") },
  { value: "name" as const, label: t("按名称", "By name") },
]);

const trackOptions = computed(() => [
  { mode: "recycle_bin" as VaultMode, zh: "回收站", en: "Recycle Bin" },
  { mode: "same_volume" as VaultMode, zh: "隔离区", en: "Vault" },
  { mode: "permanent_delete" as VaultMode, zh: "永久删除", en: "Delete" },
]);

const staleCount = computed(() => apps.value.filter((a) => a.is_stale_entry).length);
const totalReportedBytes = computed(() =>
  apps.value.reduce((sum, a) => sum + (effectiveSize(a) ?? 0), 0)
);

function effectiveSize(app: InstalledAppEntry): number | null {
  if (app.reported_bytes !== null) return app.reported_bytes;
  if (app.install_path && measuredBytes.value[app.install_path] !== undefined) {
    return measuredBytes.value[app.install_path];
  }
  return null;
}

const filteredApps = computed(() => {
  const term = query.value.trim().toLowerCase();
  let list = apps.value;
  if (filterMode.value === "stale") {
    list = list.filter((a) => a.is_stale_entry);
  }
  if (term) {
    list = list.filter((a) =>
      `${a.name} ${a.publisher ?? ""} ${a.install_path ?? ""}`.toLowerCase().includes(term)
    );
  }
  return [...list].sort((a, b) => {
    if (sortBy.value === "name") return a.name.localeCompare(b.name);
    if (sortBy.value === "date") {
      return (b.install_date ?? "").localeCompare(a.install_date ?? "") || a.name.localeCompare(b.name);
    }
    return (effectiveSize(b) ?? -1) - (effectiveSize(a) ?? -1) || a.name.localeCompare(b.name);
  });
});

function regItemKey(item: LeftoverRegistryItem): string {
  return `${item.hive}\\${item.key_path}::${item.value_name ?? ""}`;
}

const FILE_KINDS: Record<string, [string, string]> = {
  install_dir: ["安装目录", "Install dir"],
  appdata: ["应用数据", "AppData"],
  programdata: ["公共数据", "ProgramData"],
  shortcut: ["快捷方式", "Shortcut"],
};
const REG_KINDS: Record<string, [string, string]> = {
  uninstall_key: ["卸载项", "Uninstall"],
  software_key: ["配置键", "Config"],
  startup_value: ["自启项", "Startup"],
  app_path: ["应用路径", "App Path"],
};
const kindText = (map: Record<string, [string, string]>, key: string, fb: [string, string]) => {
  const pair = map[key] ?? fb;
  return t(pair[0], pair[1]);
};

function applyLeftoverReport(report: AppLeftoverReport) {
  cleanTrack.value = safeTrack();
  leftoverReport.value = report;
  cleanResult.value = null;
  selectedFilePaths.value = new Set(
    report.files.filter((f) => f.confidence === "high").map((f) => f.path)
  );
  selectedRegKeys.value = new Set(
    report.registry_items.filter((r) => r.confidence === "high").map(regItemKey)
  );
  if (report.still_registered && !activeApp.value?.is_stale_entry) {
    pendingFocusReload = true;
  }
}

async function autoMeasureMissingSizes(list: InstalledAppEntry[]) {
  const toMeasure = [
    ...new Set(
      list
        .filter(
          (a) =>
            a.reported_bytes === null &&
            !a.is_stale_entry &&
            a.install_path &&
            measuredBytes.value[a.install_path] === undefined
        )
        .map((a) => a.install_path!)
    ),
  ];
  if (!toMeasure.length || autoMeasuring.value) return;
  autoMeasuring.value = true;
  try {
    const map = await invoke<Record<string, number>>("measure_registered_app_locations", {
      paths: toMeasure,
    });
    if (map && typeof map === "object") {
      measuredBytes.value = { ...measuredBytes.value, ...map };
    }
  } catch {
    // Non-fatal: apps without measurable size display a centered dash.
  } finally {
    autoMeasuring.value = false;
  }
}

async function loadApps() {
  if (loading.value) return;
  loading.value = true;
  error.value = "";
  try {
    const list = await invoke<InstalledAppEntry[]>("list_installed_apps_detailed");
    apps.value = list;
    void autoMeasureMissingSizes(list);
  } catch (e) {
    error.value = String(e);
  } finally {
    loading.value = false;
  }
}

async function openWindowsApps() {
  pendingFocusReload = true;
  try {
    await invoke("open_installed_apps_settings");
  } catch (e) {
    pushToast(String(e), "error");
  }
}

async function handleUninstallClick(app: InstalledAppEntry) {
  if (drawerBusy.value) return;
  if (app.is_stale_entry) {
    await scanLeftoversFor(app);
    return;
  }
  const ok = await requestConfirm({
    title: t(`卸载 ${app.name}`, `Uninstall ${app.name}`),
    message: app.is_browser_app
      ? t(
          "将调用浏览器移除该网页应用；若浏览器未弹窗或已失效，卸载后可直接清理其残留项。",
          "Invokes the browser to remove this web app; if orphaned, you can clean its leftover entry afterwards."
        )
      : t(
          "将启动官方卸载程序，完成后自动检测残留文件与注册表项。",
          "Launches the official uninstaller, then scans leftover files and registry entries."
        ),
    detail: app.install_path ?? `${app.registry_hive}\\${app.registry_key}`,
    confirmText: t("确认卸载", "Uninstall"),
    cancelText: t("取消", "Cancel"),
    tone: "warn",
    icon: "trash",
  });
  if (!ok) return;

  busyAppId.value = app.id;
  activeApp.value = app;
  leftoverReport.value = null;
  cleanResult.value = null;
  drawerError.value = "";
  try {
    const res = await invoke<UninstallLaunchResult>("uninstall_registered_app", { appId: app.id });
    applyLeftoverReport(res.leftovers);
    await loadApps();
    emit("refresh-overview");
  } catch (e) {
    drawerError.value = String(e);
  } finally {
    busyAppId.value = "";
  }
}

async function scanLeftoversFor(app: InstalledAppEntry) {
  if (drawerBusy.value) return;
  activeApp.value = app;
  scanningLeftovers.value = true;
  leftoverReport.value = null;
  cleanResult.value = null;
  drawerError.value = "";
  try {
    const rep = await invoke<AppLeftoverReport>("scan_app_uninstall_leftovers", { app });
    applyLeftoverReport(rep);
  } catch (e) {
    drawerError.value = String(e);
  } finally {
    scanningLeftovers.value = false;
  }
}

function toggleIn(which: "file" | "reg", key: string, checked: boolean) {
  const target = which === "file" ? selectedFilePaths : selectedRegKeys;
  const next = new Set(target.value);
  if (checked) next.add(key);
  else next.delete(key);
  target.value = next;
}

const totalLeftoverCount = computed(
  () => (leftoverReport.value?.files.length ?? 0) + (leftoverReport.value?.registry_items.length ?? 0)
);
const totalSelectedLeftovers = computed(
  () => selectedFilePaths.value.size + selectedRegKeys.value.size
);
const allFilesSelected = computed(() => {
  const files = leftoverReport.value?.files ?? [];
  return files.length > 0 && files.every((f) => selectedFilePaths.value.has(f.path));
});
const someFilesSelected = computed(
  () => selectedFilePaths.value.size > 0 && !allFilesSelected.value
);
const allRegsSelected = computed(() => {
  const regs = leftoverReport.value?.registry_items ?? [];
  return regs.length > 0 && regs.every((r) => selectedRegKeys.value.has(regItemKey(r)));
});
const someRegsSelected = computed(
  () => selectedRegKeys.value.size > 0 && !allRegsSelected.value
);
const allLeftoversSelected = computed(
  () => totalLeftoverCount.value > 0 && totalSelectedLeftovers.value === totalLeftoverCount.value
);
const someLeftoversSelected = computed(
  () => totalSelectedLeftovers.value > 0 && !allLeftoversSelected.value
);
const selectedFileBytes = computed(() =>
  (leftoverReport.value?.files ?? []).reduce(
    (sum, item) => sum + (selectedFilePaths.value.has(item.path) ? item.size_bytes : 0),
    0
  )
);

function toggleAllFiles(checked: boolean) {
  const files = leftoverReport.value?.files ?? [];
  selectedFilePaths.value = checked ? new Set(files.map((f) => f.path)) : new Set();
}

function toggleAllRegs(checked: boolean) {
  const regs = leftoverReport.value?.registry_items ?? [];
  selectedRegKeys.value = checked ? new Set(regs.map(regItemKey)) : new Set();
}

function toggleAllLeftovers(checked: boolean) {
  toggleAllFiles(checked);
  toggleAllRegs(checked);
}

async function cleanSelectedLeftovers() {
  const rep = leftoverReport.value;
  if (!rep || !totalSelectedLeftovers.value || cleaningLeftovers.value) return;

  const regItems = rep.registry_items.filter((r) => selectedRegKeys.value.has(regItemKey(r)));
  const filePaths = [...selectedFilePaths.value];
  const track = cleanTrack.value;

  cleaningLeftovers.value = true;
  checkingLeftovers.value = true;
  drawerError.value = "";
  const request = {
    app_name: rep.app_name,
    file_paths: filePaths,
    registry_items: regItems,
    track_mode: track,
    cross_vault_drive: track === "cross_volume" ? props.crossDriveFallback || null : null,
    cooling_hours: props.defaultCoolingHours,
  };
  const run = (token: string | null) => invoke<AppLeftoverCleanResult>("clean_app_uninstall_leftovers", {
    request: { ...request, dry_run: token === null, expected_preflight: token },
  });
  try {
    const preview = await run(null);
    if (disposed || leftoverReport.value !== rep) return;
    if (!preview.preflight_token || preview.track_mode !== track || (!preview.eligible_files && !regItems.length)) {
      throw new Error(t("没有可核实的残留，请重新扫描。", "No verified leftovers. Rescan before continuing."));
    }
    const permanent = track === "permanent_delete" && preview.eligible_files > 0;
    const destination = trackOptions.value.find(option => option.mode === track);
    const action = destination && preview.eligible_files ? t(destination.zh, destination.en) : "";
    const ok = await requestConfirm({
      title: permanent ? t("确认永久删除", "Confirm permanent deletion") : t("核对卸载残留", "Review leftovers"),
      message: t(
        `文件残留 ${preview.eligible_files} 项${action ? "（" + action + "）" : ""}，跳过 ${preview.files_skipped} 项。备份后删除 ${regItems.length} 条注册表项。`,
        `File items: ${preview.eligible_files} ${action}, skipped: ${preview.files_skipped}. Back up and remove ${regItems.length} registry items.`
      ),
      warning: permanent ? t("永久删除的文件无法还原。", "Permanently deleted files cannot be restored.") : undefined,
      confirmText: permanent ? t("永久删除", "Delete permanently") : t("确认清理", "Confirm cleanup"),
      cancelText: t("取消", "Cancel"),
      tone: permanent || regItems.length ? "danger" : "primary",
      icon: "trash",
    });
    if (!ok || disposed || leftoverReport.value !== rep) return;
    checkingLeftovers.value = false;
    const res = await run(preview.preflight_token);
    cleanResult.value = res;
    leftoverReport.value = null;
    pendingFocusReload = false;
    await loadApps();
    emit("refresh-overview");
  } catch (e) {
    drawerError.value = cleanupError(e, props.locale);
  } finally {
    if (track === "permanent_delete") cleanTrack.value = safeTrack();
    checkingLeftovers.value = false;
    cleaningLeftovers.value = false;
  }
}

function dismissSession() {
  if (drawerBusy.value) return;
  activeApp.value = null;
  leftoverReport.value = null;
  cleanResult.value = null;
  drawerError.value = "";
  pendingFocusReload = false;
}

function onWindowFocus() {
  if (!pendingFocusReload || loading.value || drawerBusy.value) return;
  pendingFocusReload = false;
  void loadApps();
  if (activeApp.value && leftoverReport.value?.still_registered && !activeApp.value.is_stale_entry) {
    void scanLeftoversFor(activeApp.value);
  }
}

watchEffect(() => {
  const list = apps.value;
  if (!list.length) {
    aiAppsState.value = null;
    return;
  }
  const now = Date.now();
  const ranked = [...list].sort(
    (a, b) =>
      Number(b.is_stale_entry) - Number(a.is_stale_entry) ||
      (effectiveSize(b) ?? -1) - (effectiveSize(a) ?? -1)
  );
  const items: AiContextItem[] = [];
  const localMeta: Record<number, AiLocalItemMeta> = {};
  ranked.slice(0, 15).forEach((app, idx) => {
    const id = idx + 1;
    const sz = effectiveSize(app);
    const parsedTs = app.install_date ? Date.parse(app.install_date) : NaN;
    const ageDays = Number.isFinite(parsedTs)
      ? Math.max(0, Math.floor((now - parsedTs) / 86_400_000))
      : undefined;
    const tags = [
      app.is_stale_entry ? "stale" : "",
      app.is_browser_app ? "browser_pwa" : "",
      app.is_windows_installer ? "msi" : "",
    ].filter(Boolean);
    items.push({
      id,
      label: app.name,
      category: app.publisher || "app",
      size_mib: sz !== null ? toMiB(sz) : undefined,
      age_days: ageDays,
      risk_tag: tags.join(",") || undefined,
      detail: app.version ? `v${app.version}` : undefined,
    });
    localMeta[id] = {
      title: app.name,
      localPath: app.install_path ?? undefined,
      metricText: sz !== null ? formatBytes(sz) : app.is_stale_entry ? t("失效项", "Stale") : "—",
    };
  });
  const pwaCount = list.filter((a) => a.is_browser_app).length;
  aiAppsState.value = {
    fingerprint: `${list.length}:${staleCount.value}:${totalReportedBytes.value}:${props.locale}`,
    summaryMetrics: [
      { key: t("已安装应用", "Installed apps"), value: String(list.length) },
      { key: t("合计占用", "Total size"), value: formatBytes(totalReportedBytes.value) },
      ...(staleCount.value ? [{ key: t("失效项", "Stale"), value: String(staleCount.value) }] : []),
      ...(pwaCount ? [{ key: t("网页应用", "Web apps"), value: String(pwaCount) }] : []),
    ],
    items,
    localMeta,
  };
});

onMounted(() => {
  void loadApps();
  window.addEventListener("focus", onWindowFocus);
});

onUnmounted(() => {
  disposed = true;
  window.removeEventListener("focus", onWindowFocus);
});
</script>

<template>
  <div class="cd-content-stack gap-3">
    <!-- Toolbar -->
    <div class="cd-control-row justify-between flex-wrap gap-2">
      <div class="cd-control-row min-w-0 flex-1 flex-wrap gap-2">
        <label class="cd-search cd-search-sm min-w-[200px] flex-1 max-w-[340px]">
          <Icon name="search" :size="14" />
          <input
            v-model="query"
            type="search"
            :aria-label="t('搜索应用', 'Search apps')"
            :placeholder="t('搜索应用名、发布者或路径', 'Search app, publisher, or path')"
          />
        </label>
        <AppSelect
          v-model="sortBy"
          size="compact"
          :options="sortOptions"
          :aria-label="t('排序方式', 'Sort by')"
        />
        <button
          v-if="staleCount > 0"
          type="button"
          class="cd-button cd-button-xs"
          :class="filterMode === 'stale' ? 'cd-button-primary' : 'cd-button-outline'"
          @click="filterMode = filterMode === 'stale' ? 'all' : 'stale'"
        >
          {{ t(`失效项 (${staleCount})`, `Stale (${staleCount})`) }}
        </button>
      </div>
      <div class="cd-control-row shrink-0">
        <button type="button" class="cd-button cd-button-outline cd-button-sm" @click="openWindowsApps">
          <Icon name="external-link" :size="13" />
          {{ t("应用设置", "App settings") }}
        </button>
      </div>
    </div>

    <div class="cd-control-row justify-between flex-wrap gap-2 text-xs cd-muted px-1">
      <span>
        {{ t(`共 ${apps.length} 个已安装应用`, `${apps.length} installed apps`) }}
        <template v-if="totalReportedBytes > 0">
          · {{ t("合计占用", "Total") }} <strong class="cd-number" style="color: var(--cd-ink)">{{ formatBytes(totalReportedBytes) }}</strong>
        </template>
      </span>
      <span>{{ t("卸载后自动检测残留 · 注册表备份保留 30 天", "Auto-detects leftovers · .reg backups kept 30d") }}</span>
    </div>

    <p v-if="error" class="cd-inline-note cd-error text-xs break-all" role="alert">{{ error }}</p>

    <!-- Installed Apps Full-Width Table -->
    <div v-if="loading && !apps.length" class="cd-empty text-xs" role="status">
      {{ t("正在读取已安装应用…", "Loading installed apps…") }}
    </div>
    <div v-else-if="!filteredApps.length" class="cd-empty text-xs">
      {{ t("无匹配应用", "No matching apps") }}
    </div>
    <section v-else class="sp-card p-0 overflow-hidden">
      <table class="cd-data-table cd-data-table-compact au-table">
        <thead>
          <tr>
            <th>{{ t("应用名称", "Application") }}</th>
            <th>{{ t("安装日期", "Installed") }}</th>
            <th>{{ t("占用大小", "Size") }}</th>
            <th class="cd-number">{{ t("操作", "Action") }}</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="app in filteredApps"
            :key="app.id"
            :data-active="busyAppId === app.id || (drawerOpen && activeApp?.id === app.id)"
            @contextmenu="app.install_path && openPathMenu($event, app.install_path)"
          >
            <td class="min-w-0">
              <div class="flex items-center gap-1.5 min-w-0">
                <strong class="truncate text-[13px]" :title="app.name">{{ app.name }}</strong>
                <span v-if="app.version" class="cd-muted text-[11px] shrink-0">{{ app.version }}</span>
                <span v-if="app.publisher" class="cd-muted text-[11px] truncate hidden sm:inline">· {{ app.publisher }}</span>
                <span v-if="app.is_stale_entry" class="sp-tag shrink-0">
                  {{ t("失效项", "Stale") }}
                </span>
                <span v-else-if="app.is_browser_app" class="sp-tag shrink-0">
                  {{ t("网页应用", "Web App") }}
                </span>
              </div>
              <button
                v-if="app.install_path"
                type="button"
                class="cd-path cd-code truncate text-[11px] block max-w-full text-left hover:underline"
                :title="app.install_path"
                @click="revealInExplorer(app.install_path, locale)"
              >
                {{ app.install_path }}
              </button>
              <span v-else class="cd-muted text-[11px]">{{ app.registry_hive }}\{{ app.registry_key }}</span>
            </td>
            <td class="whitespace-nowrap text-xs cd-muted cd-code">
              {{ app.install_date || "—" }}
            </td>
            <td class="whitespace-nowrap">
              <strong v-if="effectiveSize(app) !== null" class="text-xs cd-number">
                {{ formatBytes(effectiveSize(app)!) }}
              </strong>
              <span v-else-if="autoMeasuring && app.install_path && !app.is_stale_entry" class="cd-muted text-[11px]">
                {{ t("计算中…", "…") }}
              </span>
              <span v-else class="cd-muted text-xs">—</span>
            </td>
            <td class="cd-number whitespace-nowrap">
              <button
                v-if="app.is_stale_entry || app.can_uninstall"
                type="button"
                class="cd-button cd-button-outline cd-button-xs au-row-action"
                :disabled="drawerBusy"
                @click="handleUninstallClick(app)"
              >
                {{ busyAppId === app.id ? t("卸载中…", "Working…") : t("卸载", "Uninstall") }}
              </button>
              <button
                v-else
                type="button"
                class="cd-button cd-button-quiet cd-button-xs au-row-action"
                @click="openWindowsApps"
              >
                {{ t("应用设置", "Settings") }}
              </button>
            </td>
          </tr>
        </tbody>
      </table>
    </section>

    <!-- Slide-over Drawer for Uninstall Progress, Leftover Review & Result (never loses table scroll position) -->
    <RightDrawer
      :open="drawerOpen"
      :title="drawerTitle"
      :subtitle="drawerSubtitle"
      :locale="locale"
      :closable="!drawerBusy"
      @close="dismissSession"
    >
      <template #header-extra>
        <button
          v-if="leftoverReport && activeApp && !drawerBusy"
          type="button"
          class="cd-button cd-button-outline cd-button-xs"
          @click="scanLeftoversFor(activeApp)"
        >
          {{ t("重新扫描", "Rescan") }}
        </button>
      </template>

      <div v-if="drawerBusy" class="cd-work-strip" role="status">
        <div class="flex items-center gap-2 text-xs">
          <span class="cd-spinner" aria-hidden="true" />
          <span class="font-medium" style="color: var(--cd-ink)">
            {{
              busyAppId
                ? t(`正在卸载「${activeApp?.name ?? ""}」…`, `Uninstalling ${activeApp?.name ?? ""}…`)
                : scanningLeftovers
                  ? t(`正在检测「${activeApp?.name ?? ""}」残留…`, `Scanning leftovers for ${activeApp?.name ?? ""}…`)
                  : t("正在清理残留并备份注册表…", "Cleaning leftovers & backing up registry…")
            }}
          </span>
        </div>
        <div class="cd-progress-track cd-progress-track-thin">
          <div class="cd-progress-fill cd-progress-indeterminate" />
        </div>
      </div>

      <p v-if="drawerError" class="cd-inline-note cd-error text-xs break-all" role="alert">
        {{ drawerError }}
      </p>

      <!-- Cleanup completion receipt -->
      <template v-if="cleanResult && !drawerBusy">
        <div
          class="cd-result-banner"
          role="status"
          :data-kind="cleanResult.registry_failed || cleanResult.files_skipped ? 'warn' : 'ok'"
        >
          <span class="cd-result-icon">
            <Icon :name="cleanResult.registry_failed ? 'alert' : 'check'" :size="15" />
          </span>
          <span class="min-w-0 flex-1 text-xs">
            <strong>{{ t("残留清理完成", "Leftovers cleaned") }}</strong>
            <span class="block cd-code mt-0.5">
              {{ t("文件", "Files") }} {{ cleanResult.files_cleaned }}
              <template v-if="cleanResult.bytes_freed > 0"> ({{ formatBytes(cleanResult.bytes_freed) }})</template>
              <template v-if="cleanResult.files_cleaned > 0 && (cleanResult.track_mode === 'permanent_delete' || cleanResult.track_mode === 'cross_volume') && typeof cleanResult.actual_freed_bytes === 'number'">
                · {{ t("原盘可用空间变化", "Observed free space change") }} {{ formatSignedBytes(cleanResult.actual_freed_bytes) }}
              </template>
              <template v-else-if="cleanResult.files_cleaned > 0 && (cleanResult.track_mode === 'recycle_bin' || cleanResult.track_mode === 'same_volume')">
                · {{ t("已移入，清空后释放空间", "Moved; space frees on empty") }}
              </template>
              · {{ t("注册表", "Registry") }} {{ cleanResult.registry_cleaned }}
              <template v-if="cleanResult.files_skipped || cleanResult.registry_failed">
                · {{ t("跳过", "Skipped") }} {{ cleanResult.files_skipped + cleanResult.registry_failed }}
              </template>
            </span>
            <span v-if="cleanResult.needs_admin_count" class="block mt-0.5 cd-muted">
              {{ t("部分 HKLM 项需以管理员身份运行后清除。", "Some HKLM keys require Administrator elevation.") }}
            </span>
          </span>
        </div>
        <ul v-if="cleanResult.errors.length" class="cd-muted text-xs break-all pl-4 list-disc">
          <li v-for="(msg, idx) in cleanResult.errors" :key="idx">{{ msg }}</li>
        </ul>
      </template>

      <!-- Leftover review list -->
      <template v-else-if="leftoverReport && !drawerBusy">
        <p class="cd-muted text-xs">
          {{
            leftoverReport.files.length || leftoverReport.registry_items.length
              ? t(
                  `检出 ${leftoverReport.files.length} 个文件残留（${formatBytes(leftoverReport.total_file_bytes)}）与 ${leftoverReport.registry_items.length} 条注册表项。`,
                  `${leftoverReport.files.length} file(s) (${formatBytes(leftoverReport.total_file_bytes)}) and ${leftoverReport.registry_items.length} registry item(s).`
                )
              : t("未发现残留项。", "No leftovers found.")
          }}
        </p>

        <div
          v-if="leftoverReport.still_registered && !activeApp?.is_stale_entry"
          class="cd-inline-note text-xs"
          role="status"
        >
          <Icon name="alert" :size="13" class="inline mr-1" />
          {{
            activeApp?.is_browser_app
              ? t(
                  "浏览器网页应用需在浏览器弹窗确认；若未弹出或已失效，可勾选下方项直接清除。",
                  "Confirm removal in your browser; if orphaned, select the leftover items below to remove directly."
                )
              : t(
                  "卸载尚未完成，结束后可点击右上角「重新扫描」。",
                  "Uninstall still active. Click Rescan once it finishes."
                )
          }}
        </div>

        <div v-if="totalLeftoverCount > 0" class="au-leftover-toolbar">
          <label class="au-select-all">
            <input
              type="checkbox"
              :checked="allLeftoversSelected"
              :indeterminate="someLeftoversSelected"
              @change="toggleAllLeftovers(($event.target as HTMLInputElement).checked)"
            />
            <span>{{ allLeftoversSelected ? t("取消全选", "Deselect all") : t("全选", "Select all") }}</span>
          </label>
          <span class="cd-muted text-xs cd-number">
            {{ t("已选", "Selected") }} {{ totalSelectedLeftovers }}/{{ totalLeftoverCount }}
            <template v-if="selectedFileBytes > 0"> · {{ formatBytes(selectedFileBytes) }}</template>
          </span>
        </div>

        <div v-if="leftoverReport.files.length" class="cd-content-stack gap-1.5">
          <div class="au-leftover-section-head">
            <label class="au-select-all text-xs font-semibold" style="color: var(--cd-ink)">
              <input
                type="checkbox"
                :checked="allFilesSelected"
                :indeterminate="someFilesSelected"
                @change="toggleAllFiles(($event.target as HTMLInputElement).checked)"
              />
              <span>{{ t("文件残留", "File leftovers") }} ({{ leftoverReport.files.length }})</span>
            </label>
            <span class="cd-muted text-[11px] cd-number">
              {{ selectedFilePaths.size }}/{{ leftoverReport.files.length }}
            </span>
          </div>
          <div class="au-leftover-list">
            <label
              v-for="item in leftoverReport.files"
              :key="item.path"
              class="au-leftover-row"
              @contextmenu="openPathMenu($event, item.path)"
            >
              <input
                type="checkbox"
                :checked="selectedFilePaths.has(item.path)"
                @change="toggleIn('file', item.path, ($event.target as HTMLInputElement).checked)"
              />
              <span class="min-w-0 flex-1">
                <span class="flex items-center gap-1.5 min-w-0">
                  <span class="sp-tag">{{ kindText(FILE_KINDS, item.kind, ["残留", "Leftover"]) }}</span>
                  <span class="cd-code text-xs truncate" :title="item.path">{{ item.path }}</span>
                </span>
                <small class="block cd-muted text-[11px] truncate">{{ item.reason }}</small>
              </span>
              <strong class="cd-number text-xs shrink-0">{{ formatBytes(item.size_bytes) }}</strong>
            </label>
          </div>
        </div>

        <div v-if="leftoverReport.registry_items.length" class="cd-content-stack gap-1.5">
          <div class="au-leftover-section-head">
            <label class="au-select-all text-xs font-semibold" style="color: var(--cd-ink)">
              <input
                type="checkbox"
                :checked="allRegsSelected"
                :indeterminate="someRegsSelected"
                @change="toggleAllRegs(($event.target as HTMLInputElement).checked)"
              />
              <span>{{ t("注册表残留", "Registry leftovers") }} ({{ leftoverReport.registry_items.length }})</span>
            </label>
            <span class="cd-muted text-[11px] cd-number">
              {{ selectedRegKeys.size }}/{{ leftoverReport.registry_items.length }}
            </span>
          </div>
          <div class="au-leftover-list">
            <label
              v-for="item in leftoverReport.registry_items"
              :key="regItemKey(item)"
              class="au-leftover-row"
            >
              <input
                type="checkbox"
                :checked="selectedRegKeys.has(regItemKey(item))"
                @change="toggleIn('reg', regItemKey(item), ($event.target as HTMLInputElement).checked)"
              />
              <span class="min-w-0 flex-1">
                <span class="flex items-center gap-1.5 min-w-0">
                  <span class="sp-tag">{{ kindText(REG_KINDS, item.kind, ["注册表", "Registry"]) }}</span>
                  <span class="cd-code text-xs truncate" :title="`${item.hive}\\${item.key_path}`">
                    {{ item.hive }}\{{ item.key_path }}<template v-if="item.value_name"> [{{ item.value_name }}]</template>
                  </span>
                </span>
                <small class="block cd-muted text-[11px] truncate">{{ item.reason }}</small>
              </span>
              <span class="text-[11px] cd-muted shrink-0">
                {{ item.confidence === "high" ? t("高置信", "High") : t("复核", "Review") }}
              </span>
            </label>
          </div>
        </div>

        <fieldset v-if="leftoverReport.files.length" class="cd-inline-radio-group pt-1">
          <legend class="sr-only">{{ t("文件处理方式", "File cleanup mode") }}</legend>
          <label
            v-for="opt in trackOptions"
            :key="opt.mode"
            class="cd-inline-radio"
            :data-checked="cleanTrack === opt.mode"
          >
            <input type="radio" :checked="cleanTrack === opt.mode" @change="cleanTrack = opt.mode" />
            <span>{{ t(opt.zh, opt.en) }}</span>
          </label>
        </fieldset>
        <p v-else-if="leftoverReport.registry_items.length" class="cd-muted text-xs">
          {{ t("删除前自动备份注册表（保留 30 天）", "Auto-backs up registry before deletion (kept 30d)") }}
        </p>
      </template>

      <template #footer>
        <template v-if="cleanResult && !drawerBusy">
          <button
            v-if="cleanResult.registry_backup_path"
            type="button"
            class="cd-button cd-button-outline cd-button-sm"
            @click="revealInExplorer(cleanResult.registry_backup_path, locale)"
          >
            {{ t("查看备份", "View backup") }}
          </button>
          <button type="button" class="cd-button cd-button-primary cd-button-sm" @click="dismissSession">
            {{ t("完成", "Done") }}
          </button>
        </template>
        <template v-else-if="leftoverReport && (leftoverReport.files.length || leftoverReport.registry_items.length) && !drawerBusy">
          <button type="button" class="cd-button cd-button-quiet cd-button-sm" @click="dismissSession">
            {{ t("取消", "Cancel") }}
          </button>
          <button
            type="button"
            class="cd-button cd-button-sm"
            :class="cleanTrack === 'permanent_delete' && selectedFilePaths.size ? 'cd-button-danger' : 'cd-button-primary'"
            :disabled="!totalSelectedLeftovers || drawerBusy"
            @click="cleanSelectedLeftovers"
          >
            {{ t(`核对并继续 (${totalSelectedLeftovers})`, `Review (${totalSelectedLeftovers})`) }}
          </button>
        </template>
        <button
          v-else-if="!drawerBusy"
          type="button"
          class="cd-button cd-button-primary cd-button-sm"
          @click="dismissSession"
        >
          {{ t("关闭", "Close") }}
        </button>
      </template>
    </RightDrawer>
  </div>
</template>
