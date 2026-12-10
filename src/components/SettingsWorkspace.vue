<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import Icon, { type IconName } from "./Icon.vue";
import VaultRecyclePanel from "./VaultRecyclePanel.vue";
import WindowControls from "./WindowControls.vue";
import { formatBytes } from "../format";
import { pushToast } from "../uiFeedback";
import {
  aiModelCache,
  normalizeEndpointKey,
  updateAiModelCache,
  type CachedModelsEntry,
} from "../aiContext";
import type {
  AppMetadata,
  FetchModelsResponse,
  ScanSpeed,
  ThemeMode,
  UpdateCheckResult,
  VaultMode,
  VolumeInfo,
} from "../types";

export type SettingsTab = "general" | "cleanup" | "ai" | "vault" | "about";

const props = defineProps<{
  drive: string;
  volumes: VolumeInfo[];
  appMeta: AppMetadata;
  updateInfo: UpdateCheckResult | null;
  checkingUpdate: boolean;
  updateError: string;
}>();
const activeTab = defineModel<SettingsTab>("activeTab", { required: true });
const locale = defineModel<"zh" | "en">("locale", { required: true });
const theme = defineModel<ThemeMode>("theme", { required: true });
const scanSpeed = defineModel<ScanSpeed>("scanSpeed", { required: true });
const defaultTrack = defineModel<VaultMode>("defaultTrack", { required: true });
const defaultCoolingHours = defineModel<number>("defaultCoolingHours", { required: true });
const aiEndpoint = defineModel<string>("aiEndpoint", { required: true });
const aiModel = defineModel<string>("aiModel", { required: true });
const aiKey = defineModel<string>("aiKey", { required: true });
const autoCheckUpdates = defineModel<boolean>("autoCheckUpdates", { required: true });
const minimizeToTray = defineModel<boolean>("minimizeToTray", { required: true });
const emit = defineEmits<{ close: []; "check-updates": [] }>();
const t = (zh: string, en: string) => (locale.value === "zh" ? zh : en);

const recoveryView = ref<"vault" | "recycle">("vault");
const backButton = ref<HTMLButtonElement | null>(null);
const settingsScroll = ref<HTMLElement | null>(null);

// Language pill popover (Image 2 style)
const langMenuOpen = ref(false);
const langPickerRef = ref<HTMLElement | null>(null);

// API Key auto-save state (session memory only)
const showApiKey = ref(false);
const keySavedNotice = ref(false);
let keySavedTimer: number | null = null;

// Custom model dropdown & API verification
const fetchingModels = ref(false);
const fetchError = ref("");
const fetchNotice = ref("");
const customModelInput = ref(false);
const modelMenuOpen = ref(false);
const modelPickerRef = ref<HTMLElement | null>(null);

function markKeyAutoSaved() {
  fetchError.value = "";
  keySavedNotice.value = Boolean(aiKey.value.trim());
  if (keySavedTimer !== null) window.clearTimeout(keySavedTimer);
  if (keySavedNotice.value) {
    keySavedTimer = window.setTimeout(() => {
      keySavedNotice.value = false;
      keySavedTimer = null;
    }, 1800);
  }
}

async function openExternal(url: string) {
  try {
    await invoke("open_external_url", { url });
  } catch (e) {
    pushToast(String(e), "error");
  }
}

function formatReleaseDate(iso: string | null | undefined): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso.slice(0, 10);
  return d.toLocaleDateString(locale.value === "zh" ? "zh-CN" : "en", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  });
}

function formatCheckedAt(iso: string | null | undefined): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleString(locale.value === "zh" ? "zh-CN" : "en", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

const hasUpdateAvailable = computed(() => props.updateInfo?.status === "update_available");

const activeModelEntry = computed<CachedModelsEntry | null>(() => {
  const key = normalizeEndpointKey(aiEndpoint.value);
  if (!key) return null;
  return aiModelCache.value[key] ?? null;
});
const fetchedModels = computed(() => activeModelEntry.value?.models ?? []);

const sections: Array<{ id: SettingsTab; icon: IconName; zh: string; en: string }> = [
  { id: "general", icon: "settings", zh: "常规", en: "General" },
  { id: "cleanup", icon: "disk", zh: "扫描清理", en: "Scan & clean" },
  { id: "ai", icon: "sparkles", zh: "模型设置", en: "Model settings" },
  { id: "vault", icon: "archive", zh: "恢复管理", en: "Recovery" },
  { id: "about", icon: "info", zh: "关于", en: "About" },
];
const selected = computed(
  () => sections.find((section) => section.id === activeTab.value) ?? sections[0]
);
const allowedCooling = computed(() =>
  [...new Set([24, 72, 168, 336, defaultCoolingHours.value])].sort((a, b) => a - b)
);
const invalidEndpoint = computed(() => {
  if (!aiEndpoint.value) return false;
  try {
    const url = new URL(aiEndpoint.value);
    return (
      url.protocol !== "https:" ||
      !!(url.username || url.password || url.search || url.hash)
    );
  } catch {
    return true;
  }
});

const themeOptions: Array<{ id: ThemeMode; zh: string; en: string }> = [
  { id: "system", zh: "跟随系统", en: "System" },
  { id: "light", zh: "浅色", en: "Light" },
  { id: "dark", zh: "深色", en: "Dark" },
];

const localeOptions: Array<{ id: "en" | "zh"; label: string }> = [
  { id: "en", label: "English" },
  { id: "zh", label: "中文" },
];

function chooseLocale(next: "zh" | "en") {
  locale.value = next;
  langMenuOpen.value = false;
}

function chooseModel(id: string) {
  aiModel.value = id;
  customModelInput.value = false;
  modelMenuOpen.value = false;
}

function formatFetchedTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleTimeString(locale.value === "zh" ? "zh-CN" : "en", {
    hour: "2-digit",
    minute: "2-digit",
  });
}

async function refreshModels() {
  fetchError.value = "";
  fetchNotice.value = "";
  if (!aiEndpoint.value.trim() || invalidEndpoint.value) {
    fetchError.value = t("请先填写有效的 HTTPS API 地址。", "Enter a valid HTTPS API base URL first.");
    return;
  }
  const effectiveKey = aiKey.value.trim();
  if (!effectiveKey) {
    fetchError.value = t("请先填写 API Key 以校验接口版本。", "Enter your API Key to verify the endpoint.");
    return;
  }
  fetchingModels.value = true;
  modelMenuOpen.value = false;
  try {
    const res = await invoke<FetchModelsResponse>("fetch_ai_models", {
      request: {
        endpoint: aiEndpoint.value.trim(),
        api_key: effectiveKey,
        max_models: 6,
      },
    });
    showApiKey.value = false;
    const entry: CachedModelsEntry = {
      apiVersion: res.api_version,
      resolvedBaseUrl: res.resolved_base_url,
      totalFetched: res.total_fetched,
      filteredOut: res.filtered_out,
      fetchedAt: new Date().toISOString(),
      models: res.models,
    };
    const nextCache = { ...aiModelCache.value };
    nextCache[normalizeEndpointKey(aiEndpoint.value)] = entry;
    if (res.resolved_base_url) {
      nextCache[normalizeEndpointKey(res.resolved_base_url)] = entry;
    }
    updateAiModelCache(nextCache);

    const notices: string[] = [];
    if (
      res.resolved_base_url &&
      normalizeEndpointKey(res.resolved_base_url) !== normalizeEndpointKey(aiEndpoint.value)
    ) {
      aiEndpoint.value = res.resolved_base_url;
      notices.push(
        t(`已自动对齐地址至 ${res.resolved_base_url}`, `Endpoint aligned to ${res.resolved_base_url}`)
      );
    }

    if (res.models.length > 0 && !res.models.some((m) => m.id === aiModel.value)) {
      const prev = aiModel.value;
      aiModel.value = res.models[0].id;
      notices.push(
        prev
          ? t(
              `原模型 ${prev} 未在最新可用列表中，已切换为 ${res.models[0].id}`,
              `Switched from ${prev} to latest model ${res.models[0].id}`
            )
          : t(`已自动选择最新模型 ${res.models[0].id}`, `Selected latest model ${res.models[0].id}`)
      );
    }
    customModelInput.value = false;
    fetchNotice.value = notices.join(" · ");
  } catch (e) {
    fetchError.value = String(e);
  } finally {
    fetchingModels.value = false;
  }
}

function onDocPointerDown(ev: PointerEvent) {
  const target = ev.target as Node | null;
  if (langMenuOpen.value && langPickerRef.value && target && !langPickerRef.value.contains(target)) {
    langMenuOpen.value = false;
  }
  if (
    modelMenuOpen.value &&
    modelPickerRef.value &&
    target &&
    !modelPickerRef.value.contains(target)
  ) {
    modelMenuOpen.value = false;
  }
}

function onDocKeydown(ev: KeyboardEvent) {
  if (ev.key === "Escape") {
    if (langMenuOpen.value || modelMenuOpen.value) {
      ev.stopPropagation();
      langMenuOpen.value = false;
      modelMenuOpen.value = false;
    }
  }
}

onMounted(() => {
  backButton.value?.focus();
  document.addEventListener("pointerdown", onDocPointerDown);
  document.addEventListener("keydown", onDocKeydown, true);
});

onUnmounted(() => {
  showApiKey.value = false;
  if (keySavedTimer !== null) window.clearTimeout(keySavedTimer);
  document.removeEventListener("pointerdown", onDocPointerDown);
  document.removeEventListener("keydown", onDocKeydown, true);
});

watch(activeTab, () => {
  showApiKey.value = false;
  langMenuOpen.value = false;
  modelMenuOpen.value = false;
  if (settingsScroll.value) settingsScroll.value.scrollTop = 0;
});

watch(aiEndpoint, () => {
  fetchError.value = "";
  fetchNotice.value = "";
});
</script>

<template>
  <div class="cd-shell cd-settings-shell">
    <aside class="cd-sidebar settings-sidebar">
      <div class="cd-sidebar-top" data-tauri-drag-region>
        <button
          ref="backButton"
          class="cd-button cd-button-quiet settings-back"
          @click="emit('close')"
        >
          <Icon name="arrow-left" :size="15" />
          <span>{{ t("返回", "Back") }}</span>
        </button>
      </div>
      <div class="cd-sidebar-body">
        <h2 class="settings-sidebar-title">{{ t("设置", "Settings") }}</h2>
        <nav class="cd-nav-list" :aria-label="t('设置导航', 'Settings navigation')">
          <button
            v-for="section in sections"
            :key="section.id"
            class="cd-nav-item"
            :aria-current="activeTab === section.id ? 'page' : undefined"
            @click="activeTab = section.id"
          >
            <Icon :name="section.icon" :size="16" />
            <span>{{ t(section.zh, section.en) }}</span>
            <span
              v-if="section.id === 'about' && hasUpdateAvailable"
              class="cd-bg-dot"
              :title="t('有新版本', 'Update available')"
              aria-hidden="true"
            />
          </button>
        </nav>
      </div>
    </aside>

    <div class="cd-main">
      <header class="cd-page-header" data-tauri-drag-region>
        <div class="cd-page-title" data-tauri-drag-region>
          <h1 data-tauri-drag-region>{{ t(selected.zh, selected.en) }}</h1>
        </div>
        <div class="cd-header-end">
          <WindowControls :locale="locale" :minimize-to-tray="minimizeToTray" />
        </div>
      </header>

      <main ref="settingsScroll" class="cd-main-scroll">
        <div class="cd-workspace settings-content">
          <!-- General: Language (Image 2 style) & Color Mode (Image 3 style) -->
          <div
            v-if="activeTab === 'general'"
            class="settings-section cd-fade-in"
            :aria-label="t('常规偏好', 'General preferences')"
          >
            <div class="settings-row settings-row-agent">
              <div class="settings-label">
                <span>{{ t("界面语言", "Interface language") }}</span>
                <small>{{ t("选择应用 UI 的显示语言。", "Choose the display language for the app UI.") }}</small>
              </div>
              <div ref="langPickerRef" class="cd-popover-anchor">
                <button
                  type="button"
                  class="cd-pill-select"
                  aria-haspopup="listbox"
                  :aria-expanded="langMenuOpen"
                  :aria-label="t('界面语言', 'Interface language')"
                  @click="langMenuOpen = !langMenuOpen"
                >
                  <span>{{ locale === "zh" ? "中文" : "English" }}</span>
                  <Icon
                    name="chevron-down"
                    :size="14"
                    class="cd-pill-chevron"
                    :class="{ 'is-open': langMenuOpen }"
                  />
                </button>
                <Transition name="cd-pop">
                  <div
                    v-if="langMenuOpen"
                    class="cd-popover-menu"
                    role="listbox"
                    :aria-label="t('选择语言', 'Choose language')"
                  >
                    <button
                      v-for="opt in localeOptions"
                      :key="opt.id"
                      type="button"
                      role="option"
                      class="cd-popover-option"
                      :aria-selected="locale === opt.id"
                      @click="chooseLocale(opt.id)"
                    >
                      <span>{{ opt.label }}</span>
                      <Icon v-if="locale === opt.id" name="check" :size="13" />
                    </button>
                  </div>
                </Transition>
              </div>
            </div>

            <div class="settings-row settings-row-agent settings-row-theme">
              <div class="settings-label">
                <span>{{ t("界面主题", "Interface theme") }}</span>
                <small>
                  {{
                    t(
                      "选择浅色、深色或跟随系统主题。",
                      "Choose light, dark, or follow system theme."
                    )
                  }}
                </small>
              </div>
              <div
                class="theme-picker"
                role="radiogroup"
                :aria-label="t('界面主题', 'Interface theme')"
              >
                <button
                  v-for="opt in themeOptions"
                  :key="opt.id"
                  type="button"
                  role="radio"
                  class="theme-option"
                  :aria-checked="theme === opt.id"
                  @click="theme = opt.id"
                >
                  <span class="theme-card" :class="`theme-card-${opt.id}`" aria-hidden="true">
                    <!-- Split System Preview -->
                    <template v-if="opt.id === 'system'">
                      <span class="theme-half theme-half-light">
                        <span class="tp-frame tp-light">
                          <span class="tp-sidebar"><i class="tp-glyph" /></span>
                          <span class="tp-body">
                            <i class="tp-bar tp-accent" style="width: 66%" />
                            <i class="tp-bar tp-muted" style="width: 58%" />
                            <i class="tp-bar tp-muted" style="width: 44%" />
                            <i class="tp-bar tp-accent tp-push" style="width: 72%" />
                            <i class="tp-input"><b class="tp-dot" /></i>
                          </span>
                        </span>
                      </span>
                      <span class="theme-half theme-half-dark">
                        <span class="tp-frame tp-dark">
                          <span class="tp-sidebar"><i class="tp-glyph" /></span>
                          <span class="tp-body">
                            <i class="tp-bar tp-accent" style="width: 66%" />
                            <i class="tp-bar tp-muted" style="width: 58%" />
                            <i class="tp-bar tp-muted" style="width: 44%" />
                            <i class="tp-bar tp-accent tp-push" style="width: 72%" />
                            <i class="tp-input"><b class="tp-dot" /></i>
                          </span>
                        </span>
                      </span>
                    </template>
                    <!-- Light / Dark Single Preview -->
                    <span
                      v-else
                      class="tp-frame"
                      :class="opt.id === 'light' ? 'tp-light' : 'tp-dark'"
                    >
                      <span class="tp-sidebar"><i class="tp-glyph" /></span>
                      <span class="tp-body">
                        <i class="tp-bar tp-accent" style="width: 64%" />
                        <i class="tp-bar tp-muted" style="width: 52%" />
                        <i class="tp-bar tp-muted" style="width: 72%" />
                        <i class="tp-bar tp-accent tp-push" style="width: 76%" />
                        <i class="tp-input"><b class="tp-dot" /></i>
                      </span>
                    </span>
                  </span>
                  <span class="theme-option-label">{{ t(opt.zh, opt.en) }}</span>
                </button>
              </div>
            </div>

            <div class="settings-row settings-row-agent">
              <div class="settings-label">
                <span>{{ t("最小化到系统托盘", "Minimize to system tray") }}</span>
                <small>
                  {{
                    t(
                      "最小化窗口时自动收进任务栏右下角托盘，点击托盘图标可恢复。",
                      "Hide to the system tray when minimized; click the tray icon to restore."
                    )
                  }}
                </small>
              </div>
              <button
                type="button"
                role="switch"
                class="cd-switch"
                :aria-checked="minimizeToTray"
                :aria-label="t('最小化到系统托盘', 'Minimize to system tray')"
                @click="minimizeToTray = !minimizeToTray"
              >
                <span class="cd-switch-thumb" />
              </button>
            </div>
          </div>

          <!-- Scan & Cleanup -->
          <div
            v-else-if="activeTab === 'cleanup'"
            class="settings-section cd-fade-in"
            :aria-label="t('磁盘扫描与清理策略', 'Disk scan and cleanup policy')"
          >
            <label class="settings-row">
              <span class="settings-label">
                {{ t("扫描模式", "Scan mode") }}
                <small>{{ t("控制扫描时的 CPU 与 I/O 占用", "CPU and I/O priority while scanning") }}</small>
              </span>
              <select v-model="scanSpeed" class="cd-field cd-field-soft">
                <option value="balanced">{{ t("低占用", "Low impact") }}</option>
                <option value="fast">{{ t("全速扫描", "High speed") }}</option>
              </select>
            </label>

            <label class="settings-row">
              <span class="settings-label">
                {{ t("默认清理方式", "Default destination") }}
                <small>{{ t("清理默认去向，执行前可修改", "Default target; overridable per run") }}</small>
              </span>
              <select v-model="defaultTrack" class="cd-field cd-field-soft">
                <option value="recycle_bin">{{ t("系统回收站", "Recycle Bin") }}</option>
                <option value="same_volume">{{ t("同盘隔离区", "Same-drive vault") }}</option>
                <option value="cross_volume">{{ t("跨盘隔离区", "Cross-drive vault") }}</option>
              </select>
            </label>

            <label class="settings-row">
              <span class="settings-label">
                {{ t("隔离冷却期", "Vault retention") }}
                <small>{{ t("保护期内禁止常规清空", "Protection window before purging") }}</small>
              </span>
              <select v-model.number="defaultCoolingHours" class="cd-field cd-field-soft">
                <option v-for="hours in allowedCooling" :key="hours" :value="hours">
                  {{
                    hours % 24 === 0
                      ? hours / 24 + t(" 天", " days")
                      : hours + t(" 小时", " hours")
                  }}
                </option>
              </select>
            </label>
          </div>

          <!-- Model Settings -->
          <div v-else-if="activeTab === 'ai'" class="settings-section cd-fade-in">
            <p class="settings-intro">
              {{
                t(
                  "支持 OpenAI 兼容 HTTPS 接口。仅发送脱敏摘要（类别、体积、计数），不上传路径、用户名或文件内容。",
                  "Supports OpenAI-compatible HTTPS APIs. Sends anonymized metadata only — never paths, usernames, or file contents."
                )
              }}
            </p>

            <label class="settings-row settings-row-wide">
              <span class="settings-label">
                {{ t("API 地址", "API URL") }}
                <small>{{ t("HTTPS 根地址，自动保存", "HTTPS root URL, auto-saved") }}</small>
              </span>
              <span class="settings-field-stack">
                <input
                  v-model.trim="aiEndpoint"
                  type="url"
                  class="cd-field cd-code"
                  placeholder="https://api.deepseek.com"
                  :aria-invalid="invalidEndpoint"
                  :aria-describedby="invalidEndpoint ? 'ai-address-error' : undefined"
                />
                <small v-if="invalidEndpoint" id="ai-address-error" class="cd-error">
                  {{ t("请输入有效的 HTTPS API 地址。", "Enter a valid HTTPS API URL.") }}
                </small>
              </span>
            </label>

            <div class="settings-row settings-row-wide">
              <label class="settings-label" for="ai-api-key">
                <span>API Key</span>
                <small :class="{ 'hw-val-ok': keySavedNotice }">
                  {{
                    keySavedNotice
                      ? t("已自动保存", "Auto-saved")
                      : t("自动保存 · 仅当前会话有效", "Auto-saved · session only")
                  }}
                </small>
              </label>
              <div class="settings-field-stack">
                <span class="cd-secret-field">
                  <input
                    id="ai-api-key"
                    v-model.trim="aiKey"
                    :type="showApiKey ? 'text' : 'password'"
                    autocomplete="new-password"
                    spellcheck="false"
                    class="cd-field cd-code cd-secret-input"
                    :disabled="fetchingModels"
                    :placeholder="t('输入 API Key（自动保存）', 'Enter API Key (auto-saved)')"
                    @input="markKeyAutoSaved"
                    @blur="showApiKey = false"
                  />
                  <button
                    type="button"
                    class="cd-secret-toggle"
                    :title="showApiKey ? t('隐藏', 'Hide') : t('显示', 'Show')"
                    :aria-label="showApiKey ? t('隐藏', 'Hide') : t('显示', 'Show')"
                    :aria-pressed="showApiKey"
                    @mousedown.prevent
                    @click="showApiKey = !showApiKey"
                  >
                    <Icon :name="showApiKey ? 'eye-off' : 'eye'" :size="14" />
                  </button>
                </span>
              </div>
            </div>

            <div class="settings-row settings-row-wide settings-row-model">
              <div class="settings-label">
                <span>{{ t("模型", "Model") }}</span>
                <small>{{ t("校验版本并保留最新对话模型", "Verify API and keep latest chat models") }}</small>
              </div>
              <div class="settings-field-stack gap-1.5">
                <div class="ai-model-bar">
                  <div
                    v-if="fetchedModels.length && !customModelInput"
                    ref="modelPickerRef"
                    class="cd-popover-anchor flex-1 min-w-0"
                  >
                    <button
                      type="button"
                      class="cd-field ai-model-trigger"
                      aria-haspopup="listbox"
                      :aria-expanded="modelMenuOpen"
                      @click="modelMenuOpen = !modelMenuOpen"
                    >
                      <span class="cd-code truncate">{{ aiModel || t("选择模型", "Select model") }}</span>
                      <Icon
                        name="chevron-down"
                        :size="13"
                        class="cd-pill-chevron shrink-0"
                        :class="{ 'is-open': modelMenuOpen }"
                      />
                    </button>
                    <Transition name="cd-pop">
                      <div
                        v-if="modelMenuOpen"
                        class="cd-popover-menu cd-popover-menu-models"
                        role="listbox"
                        :aria-label="t('可用最新模型', 'Latest verified models')"
                      >
                        <button
                          v-for="(m, idx) in fetchedModels"
                          :key="m.id"
                          type="button"
                          role="option"
                          class="cd-popover-option cd-popover-model"
                          :aria-selected="aiModel === m.id"
                          @click="chooseModel(m.id)"
                        >
                          <span class="min-w-0">
                            <strong class="cd-code truncate block">{{ m.id }}</strong>
                            <small v-if="m.release_date || idx === 0" class="cd-muted">
                              <template v-if="idx === 0">{{ t("最新", "Latest") }}</template>
                              <template v-if="idx === 0 && m.release_date"> · </template>
                              <template v-if="m.release_date">{{ m.release_date }}</template>
                            </small>
                          </span>
                          <Icon v-if="aiModel === m.id" name="check" :size="13" class="shrink-0" />
                        </button>
                        <div class="cd-popover-divider" />
                        <button
                          type="button"
                          class="cd-popover-option cd-popover-custom"
                          @click="customModelInput = true; modelMenuOpen = false"
                        >
                          <span>{{ t("手动输入模型 ID…", "Enter custom model ID…") }}</span>
                        </button>
                      </div>
                    </Transition>
                  </div>
                  <input
                    v-else
                    v-model.trim="aiModel"
                    class="cd-field cd-code flex-1 min-w-0"
                    placeholder="deepseek-chat"
                    :aria-label="t('模型 ID', 'Model ID')"
                  />
                  <button
                    type="button"
                    class="cd-button cd-button-outline shrink-0"
                    :disabled="fetchingModels"
                    @click="refreshModels"
                  >
                    <Icon name="refresh" :size="13" :class="{ 'cd-spin': fetchingModels }" />
                    <span>
                      {{ fetchingModels ? t("校验中…", "Verifying…") : t("刷新模型", "Refresh models") }}
                    </span>
                  </button>
                </div>

                <div v-if="fetchedModels.length && customModelInput" class="flex justify-end">
                  <button
                    type="button"
                    class="ai-text-link"
                    @click="customModelInput = false"
                  >
                    {{ t("返回已校验列表", "Choose from verified list") }} ({{ fetchedModels.length }})
                  </button>
                </div>

                <p v-if="fetchError" class="ai-status ai-status-err" role="alert">
                  <Icon name="alert" :size="13" />
                  <span>{{ fetchError }}</span>
                </p>

                <div v-else-if="activeModelEntry" class="ai-status ai-status-ok" role="status">
                  <Icon name="check" :size="13" />
                  <span>
                    {{ t("接口已校验", "Verified") }}
                    <code class="ai-ver-tag">{{ activeModelEntry.apiVersion }}</code>
                    ·
                    {{
                      t(
                        `已保留 ${activeModelEntry.models.length}/${activeModelEntry.totalFetched} 个最新模型`,
                        `${activeModelEntry.models.length}/${activeModelEntry.totalFetched} latest`
                      )
                    }}
                    <template v-if="formatFetchedTime(activeModelEntry.fetchedAt)">
                      · {{ formatFetchedTime(activeModelEntry.fetchedAt) }}
                    </template>
                  </span>
                </div>

                <p v-if="fetchNotice" class="ai-status-note">{{ fetchNotice }}</p>
              </div>
            </div>
          </div>

          <!-- Vault & Recovery -->
          <template v-else-if="activeTab === 'vault'">
            <nav class="cd-tabs cd-workspace-tabs" :aria-label="t('恢复位置', 'Recovery locations')">
              <button
                :aria-pressed="recoveryView === 'vault'"
                @click="recoveryView = 'vault'"
              >
                {{ t("隔离区", "Vault") }}
              </button>
              <button
                :aria-pressed="recoveryView === 'recycle'"
                @click="recoveryView = 'recycle'"
              >
                {{ t("回收站", "Recycle Bin") }}
              </button>
            </nav>
            <VaultRecyclePanel
              :section="recoveryView"
              :locale="locale"
              :drive="drive"
              :volumes="volumes"
            />
          </template>

          <!-- About -->
          <div v-else class="settings-section cd-fade-in" :aria-label="t('关于 CleanDisk', 'About CleanDisk')">
            <section class="about-hero">
              <div class="about-hero-brand">
                <span class="cd-mark about-mark" aria-hidden="true">
                  <Icon name="target" :size="24" />
                </span>
                <div class="min-w-0">
                  <div class="about-hero-title">
                    <h2>{{ appMeta.name }}</h2>
                    <span class="hw-chip hw-chip-neutral cd-code">v{{ appMeta.version }}</span>
                    <span class="hw-chip hw-chip-ok">{{ appMeta.license }}</span>
                  </div>
                  <p class="about-hero-desc">
                    {{
                      t(
                        "安全、可回滚的开源 Windows 磁盘分析与清理工具。",
                        "Open-source, rollback-first Windows disk analyzer and cleaner."
                      )
                    }}
                  </p>
                </div>
              </div>
              <button
                type="button"
                class="cd-button cd-button-outline cd-button-sm shrink-0"
                :disabled="checkingUpdate"
                @click="emit('check-updates')"
              >
                <Icon name="refresh" :size="13" :class="{ 'cd-spin': checkingUpdate }" />
                <span>{{ checkingUpdate ? t("检查中…", "Checking…") : t("检查更新", "Check for updates") }}</span>
              </button>
            </section>

            <!-- Update Status -->
            <div v-if="updateError" class="about-update-card" data-state="error" role="alert">
              <Icon name="alert" :size="14" class="shrink-0 mt-0.5" />
              <span class="min-w-0 flex-1 text-xs">{{ updateError }}</span>
            </div>
            <div
              v-else-if="updateInfo?.status === 'update_available'"
              class="about-update-card about-update-available"
              data-state="available"
              role="status"
            >
              <div class="about-update-head">
                <div class="min-w-0">
                  <strong>
                    {{ t("发现新版本", "Update available") }}
                    <span class="cd-code">v{{ updateInfo.latest_version }}</span>
                  </strong>
                  <small v-if="updateInfo.published_at" class="cd-muted ml-2 cd-code">
                    {{ formatReleaseDate(updateInfo.published_at) }}
                  </small>
                </div>
                <div class="cd-control-row shrink-0">
                  <button
                    type="button"
                    class="cd-button cd-button-primary cd-button-sm"
                    @click="openExternal(updateInfo.download_url || updateInfo.release_url)"
                  >
                    <Icon name="download" :size="13" />
                    <span>
                      {{ t("下载更新", "Download") }}
                      <template v-if="updateInfo.download_size">
                        ({{ formatBytes(updateInfo.download_size) }})
                      </template>
                    </span>
                  </button>
                  <button
                    type="button"
                    class="cd-button cd-button-quiet cd-button-sm"
                    @click="openExternal(updateInfo.release_url)"
                  >
                    {{ t("发行说明", "Release notes") }}
                  </button>
                </div>
              </div>
              <p v-if="updateInfo.release_notes" class="about-notes">{{ updateInfo.release_notes }}</p>
            </div>
            <div
              v-else-if="updateInfo?.status === 'up_to_date'"
              class="about-update-card"
              data-state="ok"
              role="status"
            >
              <Icon name="check" :size="14" class="shrink-0 hw-val-ok" />
              <span class="text-xs flex-1">
                {{ t(`当前已是最新版本 (v${updateInfo.current_version})`, `You are up to date (v${updateInfo.current_version})`) }}
              </span>
              <span v-if="formatCheckedAt(updateInfo.checked_at)" class="cd-muted cd-code text-[11px] shrink-0">
                {{ formatCheckedAt(updateInfo.checked_at) }}
              </span>
            </div>
            <div
              v-else-if="updateInfo?.status === 'no_releases'"
              class="about-update-card"
              role="status"
            >
              <Icon name="info" :size="14" class="shrink-0 cd-muted" />
              <span class="text-xs flex-1">
                {{ t("GitHub 仓库暂未发布正式版本。", "No published releases found on GitHub yet.") }}
              </span>
              <button
                type="button"
                class="ai-text-link shrink-0"
                @click="openExternal(appMeta.releases_url)"
              >
                Releases
              </button>
            </div>

            <div class="settings-row">
              <div class="settings-label">
                <span>{{ t("自动检测更新", "Automatic update check") }}</span>
                <small>{{ t("启动时自动检测 GitHub 最新发布版本。", "Check GitHub Releases automatically on startup.") }}</small>
              </div>
              <button
                type="button"
                role="switch"
                class="cd-switch"
                :aria-checked="autoCheckUpdates"
                :aria-label="t('自动检测更新', 'Automatic update check')"
                @click="autoCheckUpdates = !autoCheckUpdates"
              >
                <span class="cd-switch-thumb" />
              </button>
            </div>

            <div class="settings-row">
              <div class="settings-label">
                <span>{{ t("当前版本", "Version") }}</span>
              </div>
              <span class="cd-code text-xs" style="color: var(--cd-ink)">v{{ appMeta.version }}</span>
            </div>

            <div class="settings-row">
              <div class="settings-label">
                <span>{{ t("开发者", "Developer") }}</span>
              </div>
              <span class="text-xs" style="color: var(--cd-ink)">
                <span class="cd-code">{{ appMeta.developer }}</span>
                <span class="cd-muted"> · {{ appMeta.contributors }}</span>
              </span>
            </div>

            <div class="settings-row">
              <div class="settings-label">
                <span>{{ t("开源协议", "License") }}</span>
              </div>
              <span class="text-xs" style="color: var(--cd-ink)">{{ appMeta.license }} License</span>
            </div>

            <div class="settings-row">
              <div class="settings-label">
                <span>{{ t("技术栈", "Built with") }}</span>
              </div>
              <span class="cd-code text-xs cd-muted">{{ appMeta.tech_stack }}</span>
            </div>

            <div class="settings-row">
              <div class="settings-label">
                <span>GitHub</span>
              </div>
              <button
                type="button"
                class="about-link-btn cd-code"
                @click="openExternal(appMeta.repository_url)"
              >
                <Icon name="github" :size="13" />
                <span>{{ appMeta.repository_url }}</span>
                <Icon name="external-link" :size="12" />
              </button>
            </div>

            <div class="settings-row">
              <div class="settings-label">
                <span>{{ t("相关链接", "Links") }}</span>
              </div>
              <div class="cd-control-row">
                <button
                  type="button"
                  class="cd-button cd-button-quiet cd-button-xs"
                  @click="openExternal(appMeta.releases_url)"
                >
                  <span>{{ t("发行版本", "Releases") }}</span>
                  <Icon name="external-link" :size="11" />
                </button>
                <button
                  type="button"
                  class="cd-button cd-button-quiet cd-button-xs"
                  @click="openExternal(appMeta.issues_url)"
                >
                  <span>{{ t("问题反馈", "Issues") }}</span>
                  <Icon name="external-link" :size="11" />
                </button>
              </div>
            </div>
          </div>
        </div>
      </main>
    </div>
  </div>
</template>
