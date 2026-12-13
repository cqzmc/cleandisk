<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { openPathMenu, revealInExplorer } from "../uiFeedback";
import Icon from "./Icon.vue";
import VhdxCompactPanel from "./VhdxCompactPanel.vue";

export type SpaceSection = "apps" | "caches" | "docker";
type InstalledApp = {
  name: string;
  version: string | null;
  install_path: string | null;
  reported_bytes: number | null;
};
type CacheLocation = { app: string; path: string; logical_bytes: number | null };
type DockerUsage = { category: string; size: string; count: string; active: string };

const props = defineProps<{
  locale: "zh" | "en";
  initialSection: SpaceSection;
  refreshAfterRun?: () => void;
}>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const apps = ref<InstalledApp[] | null>(null);
const caches = ref<CacheLocation[] | null>(null);
const portable = ref<CacheLocation[] | null>(null);
const docker = ref<DockerUsage[] | null>(null);

const loadingApps = ref(false);
const loadingCaches = ref(false);
const loadingPortable = ref(false);
const loadingDocker = ref(false);

const appsError = ref("");
const cachesError = ref("");
const dockerStatus = ref<"" | "not_found" | "elevated" | "timeout" | "unavailable">("");

const query = ref("");
const shownApps = ref(10);
const measuredApps = ref<Record<string, number | null>>({});
const measuringPath = ref("");
const showPortableForm = ref(false);
const profilePath = ref("");

const filteredApps = computed(() => {
  const term = query.value.trim().toLocaleLowerCase();
  const list = apps.value ?? [];
  if (!term) return list;
  return list.filter(({ name, install_path }) =>
    `${name} ${install_path ?? ""}`.toLocaleLowerCase().includes(term)
  );
});
const displayedApps = computed(() =>
  query.value.trim() ? filteredApps.value.slice(0, 50) : filteredApps.value.slice(0, shownApps.value)
);
const remainingApps = computed(() =>
  Math.max(0, filteredApps.value.length - displayedApps.value.length)
);
const allCaches = computed(() => [...(portable.value ?? []), ...(caches.value ?? [])]);

const dockerStatusText = computed(() => {
  switch (dockerStatus.value) {
    case "not_found":
      return t("未检测到 Docker Desktop", "Docker Desktop not installed");
    case "elevated":
      return t("需普通权限读取 Docker 占用", "Standard user privilege required");
    case "timeout":
      return t("读取超时，请重试", "Request timed out");
    case "unavailable":
      return t("Docker 引擎未运行", "Docker engine is not running");
    default:
      return "";
  }
});

async function loadApps() {
  if (loadingApps.value) return;
  loadingApps.value = true;
  appsError.value = "";
  try {
    apps.value = await invoke<InstalledApp[]>("inspect_installed_app_storage");
    measuredApps.value = {};
  } catch {
    appsError.value = t("读取应用列表失败", "Failed to load installed apps");
  } finally {
    loadingApps.value = false;
  }
}

async function loadCaches() {
  if (loadingCaches.value) return;
  loadingCaches.value = true;
  cachesError.value = "";
  try {
    caches.value = await invoke<CacheLocation[]>("inspect_custom_cache_locations");
  } catch {
    cachesError.value = t("读取自定义缓存失败", "Failed to load custom caches");
  } finally {
    loadingCaches.value = false;
  }
}

async function inspectPortable() {
  const path = profilePath.value.trim();
  if (!path || loadingPortable.value) return;
  loadingPortable.value = true;
  cachesError.value = "";
  portable.value = null;
  try {
    portable.value = await invoke<CacheLocation[]>("inspect_custom_cache_locations", {
      portableProfile: path,
    });
  } catch (cause) {
    cachesError.value = String(cause).includes("invalid_profile_directory")
      ? t("请输入有效的本地配置目录绝对路径", "Enter a valid local profile folder path")
      : t("目录检查失败", "Folder inspection failed");
  } finally {
    loadingPortable.value = false;
  }
}

async function loadDocker() {
  if (loadingDocker.value) return;
  loadingDocker.value = true;
  dockerStatus.value = "";
  try {
    docker.value = await invoke<DockerUsage[]>("inspect_docker_usage");
  } catch (cause) {
    docker.value = null;
    const msg = String(cause);
    if (msg.includes("docker_not_found")) dockerStatus.value = "not_found";
    else if (msg.includes("docker_standard_user_only")) dockerStatus.value = "elevated";
    else if (msg.includes("docker_timeout")) dockerStatus.value = "timeout";
    else dockerStatus.value = "unavailable";
  } finally {
    loadingDocker.value = false;
  }
}

async function openWindowsApps() {
  try {
    await invoke("open_installed_apps_settings");
  } catch {
    appsError.value = t("无法打开系统应用设置", "Could not open Windows Apps settings");
  }
}

async function measureApp(path: string) {
  if (measuringPath.value || loadingApps.value) return;
  measuringPath.value = path;
  appsError.value = "";
  try {
    measuredApps.value[path] = await invoke<number | null>("measure_registered_app_location", {
      path,
    });
  } catch {
    appsError.value = t("安装目录不可用，请刷新列表", "Install folder unavailable; refresh list");
  } finally {
    measuringPath.value = "";
  }
}

function dockerLabel(category: string) {
  const labels: Record<string, string> = {
    Images: "镜像",
    Containers: "容器",
    "Local Volumes": "本地数据卷",
    "Build Cache": "构建缓存",
  };
  return props.locale === "zh" ? labels[category] ?? category : category;
}

onMounted(() => {
  void loadApps();
  void loadCaches();
  void loadDocker();
});
</script>

<template>
  <div class="sd-stack">
    <!-- 1. Installed Apps -->
    <section class="sd-section" :style="initialSection === 'apps' ? undefined : { order: 1 }">
      <header class="sd-section-head">
        <div class="sd-section-title">
          <h3>{{ t("已安装应用", "Installed apps") }}</h3>
          <span v-if="apps" class="hw-chip hw-chip-neutral cd-code">{{ apps.length }}</span>
        </div>
        <div class="sd-head-actions">
          <button type="button" class="cd-button cd-button-outline cd-button-xs" @click="openWindowsApps">
            <Icon name="external-link" :size="11" />
            <span>{{ t("系统卸载", "Uninstall") }}</span>
          </button>
          <button
            type="button"
            class="cd-button cd-button-quiet cd-button-icon-sm"
            :title="t('刷新', 'Refresh')"
            :aria-label="t('刷新应用列表', 'Refresh installed apps')"
            :disabled="loadingApps || !!measuringPath"
            @click="loadApps"
          >
            <Icon name="refresh" :size="13" :class="{ 'cd-spin': loadingApps }" />
          </button>
        </div>
      </header>

      <label class="cd-search cd-search-sm sd-search">
        <Icon name="search" :size="13" />
        <input
          v-model="query"
          type="search"
          :aria-label="t('搜索已安装应用', 'Search installed apps')"
          :placeholder="t('搜索应用名或路径', 'Search app or path')"
          @input="shownApps = 10"
        />
      </label>

      <p v-if="appsError" role="alert" class="sd-note sd-note-err">{{ appsError }}</p>
      <p v-else-if="loadingApps && !apps" role="status" class="sd-muted">{{ t("读取中…", "Loading…") }}</p>
      <p v-else-if="apps && !filteredApps.length" class="sd-muted">
        {{ t("无匹配应用", "No matching apps") }}
      </p>

      <ul v-if="displayedApps.length" class="sd-list" :aria-busy="!!measuringPath">
        <li
          v-for="(app, i) in displayedApps"
          :key="app.install_path || app.name + i"
          class="sd-row"
          @contextmenu="app.install_path && openPathMenu($event, app.install_path)"
        >
          <div class="sd-row-main">
            <div class="sd-row-title">
              <strong class="truncate" :title="app.name">{{ app.name }}</strong>
              <span v-if="app.version" class="sd-ver" :title="app.version">{{ app.version }}</span>
            </div>
            <button
              v-if="app.install_path"
              type="button"
              class="sd-path"
              :title="app.install_path"
              @click="revealInExplorer(app.install_path, locale)"
            >
              {{ app.install_path }}
            </button>
          </div>
          <div class="sd-row-end">
            <span v-if="app.reported_bytes !== null" class="sd-size cd-number">
              {{ formatBytes(app.reported_bytes) }}
            </span>
            <template v-else-if="app.install_path">
              <span v-if="measuredApps[app.install_path] !== undefined" class="sd-size cd-number">
                {{
                  measuredApps[app.install_path] === null
                    ? t("无法计量", "N/A")
                    : formatBytes(measuredApps[app.install_path]!)
                }}
              </span>
              <button
                v-else
                type="button"
                class="cd-button cd-button-quiet cd-button-xs"
                :disabled="!!measuringPath || loadingApps"
                @click="measureApp(app.install_path)"
              >
                {{ measuringPath === app.install_path ? t("测算中…", "Measuring…") : t("测算", "Measure") }}
              </button>
            </template>
            <span v-else class="sd-muted text-[11px]">{{ t("未登记", "Unreported") }}</span>
          </div>
        </li>
      </ul>

      <div v-if="remainingApps > 0" class="sd-foot-row">
        <button
          type="button"
          class="cd-button cd-button-quiet cd-button-xs"
          @click="shownApps += 20"
        >
          {{ t(`展开更多（剩余 ${remainingApps}）`, `Show more (${remainingApps} left)`) }}
        </button>
      </div>
    </section>

    <!-- 2. Containers & Virtual Disks (Docker + Inline VHDX, zero secondary drawer) -->
    <section class="sd-section" :style="initialSection === 'docker' ? { order: -1 } : { order: 2 }">
      <header class="sd-section-head">
        <div class="sd-section-title">
          <h3>{{ t("容器与虚拟磁盘", "Containers & virtual disks") }}</h3>
        </div>
        <div class="sd-head-actions">
          <button
            type="button"
            class="cd-button cd-button-quiet cd-button-icon-sm"
            :title="t('刷新 Docker 占用', 'Refresh Docker usage')"
            :aria-label="t('刷新 Docker 占用', 'Refresh Docker usage')"
            :disabled="loadingDocker"
            @click="loadDocker"
          >
            <Icon name="refresh" :size="13" :class="{ 'cd-spin': loadingDocker }" />
          </button>
        </div>
      </header>

      <p v-if="loadingDocker && !docker" role="status" class="sd-muted">
        {{ t("检测 Docker 引擎…", "Checking Docker engine…") }}
      </p>
      <div v-else-if="docker?.length" class="sd-docker-grid">
        <div v-for="row in docker" :key="row.category" class="sd-docker-card">
          <span class="sd-docker-label">{{ dockerLabel(row.category) }}</span>
          <strong class="sd-docker-val cd-number">{{ row.size }}</strong>
          <small class="sd-muted">{{ t(`${row.count} 项 · ${row.active} 活跃`, `${row.count} · ${row.active} active`) }}</small>
        </div>
      </div>
      <div v-else-if="dockerStatusText" class="sd-inline-status">
        <span class="sd-muted">{{ dockerStatusText }}</span>
        <button
          v-if="dockerStatus !== 'not_found'"
          type="button"
          class="ai-text-link"
          :disabled="loadingDocker"
          @click="loadDocker"
        >
          {{ t("重试", "Retry") }}
        </button>
      </div>

      <div class="sd-subblock">
        <VhdxCompactPanel
          :locale="locale"
          compact
          hide-header
          :refresh-after-run="refreshAfterRun"
        />
      </div>
    </section>

    <!-- 3. Custom Cache Locations -->
    <section class="sd-section" :style="initialSection === 'caches' ? { order: -1 } : { order: 3 }">
      <header class="sd-section-head">
        <div class="sd-section-title">
          <h3>{{ t("自定义缓存", "Custom caches") }}</h3>
          <span v-if="allCaches.length" class="hw-chip hw-chip-neutral cd-code">{{ allCaches.length }}</span>
        </div>
        <div class="sd-head-actions">
          <button
            type="button"
            class="cd-button cd-button-quiet cd-button-xs"
            :aria-expanded="showPortableForm"
            @click="showPortableForm = !showPortableForm"
          >
            {{ showPortableForm ? t("收起路径", "Hide path") : t("手动检测", "Inspect path") }}
          </button>
          <button
            type="button"
            class="cd-button cd-button-quiet cd-button-icon-sm"
            :title="t('刷新自定义缓存', 'Refresh custom caches')"
            :aria-label="t('刷新自定义缓存', 'Refresh custom caches')"
            :disabled="loadingCaches"
            @click="loadCaches"
          >
            <Icon name="refresh" :size="13" :class="{ 'cd-spin': loadingCaches }" />
          </button>
        </div>
      </header>

      <form v-if="showPortableForm" class="sd-portable-form" @submit.prevent="inspectPortable">
        <input
          v-model="profilePath"
          class="cd-field cd-field-compact min-w-0 flex-1"
          :aria-label="t('便携浏览器配置目录', 'Portable browser profile folder')"
          :disabled="loadingPortable"
          :placeholder="t('粘贴便携浏览器配置目录绝对路径', 'Paste portable browser profile path')"
          @input="portable = null"
        />
        <button
          type="submit"
          class="cd-button cd-button-outline cd-button-xs shrink-0"
          :disabled="loadingPortable || !profilePath.trim()"
        >
          {{ loadingPortable ? t("检查中…", "Checking…") : t("检查", "Check") }}
        </button>
      </form>

      <p v-if="cachesError" role="alert" class="sd-note sd-note-err">{{ cachesError }}</p>
      <p v-else-if="loadingCaches && !caches" role="status" class="sd-muted">{{ t("扫描中…", "Scanning…") }}</p>
      <p v-else-if="portable && !portable.length" class="sd-muted">
        {{ t("未识别到缓存（支持 Firefox 配置或 Chromium User Data 目录）", "No cache found (supports Firefox profile or Chromium User Data)") }}
      </p>
      <p v-else-if="!allCaches.length" class="sd-muted">
        {{ t("未检测到自定义路径缓存", "No custom cache locations detected") }}
      </p>

      <ul v-if="allCaches.length" class="sd-list">
        <li
          v-for="(row, i) in allCaches"
          :key="row.path + i"
          class="sd-row"
          @contextmenu="openPathMenu($event, row.path)"
        >
          <div class="sd-row-main">
            <strong class="block truncate text-xs">{{ row.app }}</strong>
            <button
              type="button"
              class="sd-path"
              :title="row.path"
              @click="revealInExplorer(row.path, locale)"
            >
              {{ row.path }}
            </button>
          </div>
          <span class="sd-size cd-number shrink-0">
            {{ row.logical_bytes === null ? t("待核对", "Unverified") : formatBytes(row.logical_bytes) }}
          </span>
        </li>
      </ul>
    </section>
  </div>
</template>

<style scoped>
.sd-stack {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: 0;
  width: 100%;
}
.sd-section {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 8px;
  min-width: 0;
  padding: 12px;
  border: 1px solid var(--cd-border);
  border-radius: 10px;
  background: var(--cd-surface-subtle);
  overflow: hidden;
}
.sd-section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}
.sd-section-title {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.sd-section-title h3 {
  margin: 0;
  font-size: 13px;
  font-weight: 650;
  color: var(--cd-ink);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sd-head-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
}
.sd-search {
  width: 100%;
  min-width: 0;
}
.sd-muted {
  margin: 0;
  font-size: 12px;
  color: var(--cd-ink-3);
}
.sd-note {
  margin: 0;
  padding: 6px 8px;
  border-radius: 7px;
  font-size: 12px;
  background: var(--cd-surface);
  border: 1px solid var(--cd-border);
  overflow-wrap: anywhere;
}
.sd-note-err {
  color: var(--cd-danger-ink);
  border-color: color-mix(in srgb, var(--cd-danger-ink) 28%, var(--cd-border));
}
.sd-list {
  margin: 0;
  padding: 0;
  list-style: none;
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 4px;
  min-width: 0;
}
.sd-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  min-width: 0;
  padding: 7px 9px;
  border-radius: 7px;
  background: var(--cd-surface);
  border: 1px solid var(--cd-border);
  overflow: hidden;
}
.sd-row-main {
  min-width: 0;
  flex: 1 1 auto;
  overflow: hidden;
}
.sd-row-title {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
  font-size: 12.5px;
  color: var(--cd-ink);
}
.sd-row-title strong {
  min-width: 0;
  flex: 0 1 auto;
}
.sd-ver {
  flex: 0 1 auto;
  max-width: 84px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 11px;
  color: var(--cd-ink-3);
}
.sd-path {
  display: block;
  width: 100%;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  margin-top: 2px;
  padding: 0;
  border: 0;
  background: transparent;
  text-align: left;
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 11px;
  color: var(--cd-ink-3);
  cursor: pointer;
}
.sd-path:hover {
  color: var(--cd-accent);
  text-decoration: underline;
}
.sd-row-end {
  flex: none;
  text-align: right;
  white-space: nowrap;
}
.sd-size {
  font-size: 12px;
  font-weight: 600;
  color: var(--cd-ink);
}
.sd-foot-row {
  display: flex;
  justify-content: center;
  padding-top: 2px;
}
.sd-docker-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
  min-width: 0;
}
.sd-docker-card {
  display: grid;
  gap: 2px;
  min-width: 0;
  padding: 8px 10px;
  border-radius: 8px;
  background: var(--cd-surface);
  border: 1px solid var(--cd-border);
}
.sd-docker-label {
  font-size: 11.5px;
  color: var(--cd-ink-2);
}
.sd-docker-val {
  font-size: 14px;
  font-weight: 650;
  color: var(--cd-ink);
}
.sd-inline-status {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.sd-subblock {
  padding-top: 8px;
  border-top: 1px solid var(--cd-border);
  min-width: 0;
}
.sd-portable-form {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
</style>
