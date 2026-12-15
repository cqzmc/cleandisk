<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import Icon from "./Icon.vue";
import { openPathMenu } from "../uiFeedback";
import {
  aiModelCache,
  aiResultCache,
  aiThinkingCache,
  aiThinkingChoices,
  normalizeEndpointKey,
  setAiCachedResult,
  setProbedThinkingCapability,
  setThinkingChoice,
  thinkingCacheKey,
  type AiPageContext,
  type AiRiskLevel,
  type WorkspaceAiResponse,
} from "../aiContext";
import type { ModelThinkingCapability, ThinkingSupportSource } from "../types";

const props = defineProps<{
  open: boolean;
  locale: "zh" | "en";
  context: AiPageContext;
  cacheKey: string;
  endpoint: string;
  apiKey: string;
}>();

const model = defineModel<string>("model", { required: true });

const emit = defineEmits<{
  close: [];
  configure: [];
  locate: [path: string];
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const busy = ref(false);
const error = ref("");
const elapsedMs = ref(0);
const question = ref("");
const pendingQuestion = ref("");
const pendingCacheKey = ref("");
const lastAttemptedQuestion = ref("");
const presetsExpanded = ref(false);

const modelMenuOpen = ref(false);
const thinkingMenuOpen = ref(false);
const probingThinking = ref(false);
const probeError = ref("");

const stageRef = ref<HTMLElement | null>(null);
const textareaRef = ref<HTMLTextAreaElement | null>(null);
const modelAnchorRef = ref<HTMLElement | null>(null);
const thinkingAnchorRef = ref<HTMLElement | null>(null);

const localSpecCap = ref<ModelThinkingCapability | null>(null);

let tickTimer: number | null = null;
let requestSeq = 0;
let specSeq = 0;

const UNKNOWN_CAP: ModelThinkingCapability = {
  configurable: false,
  param_style: "none",
  levels: [],
  source: "unknown",
  note_zh: "该模型未声明可调节的推理强度，保持默认",
  note_en: "No configurable reasoning effort declared; using default",
};

const hasConfig = computed(
  () => Boolean(props.apiKey.trim() && props.endpoint.trim() && model.value.trim())
);

const hasData = computed(
  () => props.context.summaryMetrics.length > 0 || props.context.items.length > 0
);

const cached = computed(() => aiResultCache.value[props.cacheKey] ?? null);
const isStale = computed(
  () => Boolean(cached.value && cached.value.fingerprint !== props.context.fingerprint)
);

const quickPrompts = computed(() =>
  props.locale === "zh" ? props.context.quickPromptsZh : props.context.quickPromptsEn
);

const fetchedModels = computed(() => {
  const key = normalizeEndpointKey(props.endpoint);
  if (!key) return [];
  return aiModelCache.value[key]?.models ?? [];
});

const matchedCachedModel = computed(() => {
  const current = model.value.trim().toLowerCase();
  if (!current) return null;
  return fetchedModels.value.find((m) => m.id.trim().toLowerCase() === current) ?? null;
});

const thinkingCap = computed<ModelThinkingCapability>(() => {
  const ep = props.endpoint.trim();
  const mdl = model.value.trim();
  if (!mdl) return UNKNOWN_CAP;
  const probed = aiThinkingCache.value[thinkingCacheKey(ep, mdl)];
  if (probed) return probed;
  if (matchedCachedModel.value?.thinking) return matchedCachedModel.value.thinking;
  if (localSpecCap.value) return localSpecCap.value;
  return UNKNOWN_CAP;
});

const rawThinkingChoice = computed(() => {
  const key = thinkingCacheKey(props.endpoint, model.value);
  return aiThinkingChoices.value[key] ?? "auto";
});

const activeThinkingLevel = computed<string | null>(() => {
  const cap = thinkingCap.value;
  if (!cap.configurable || !cap.levels.length) return null;
  const chosen = rawThinkingChoice.value;
  return cap.levels.includes(chosen) ? chosen : null;
});

const showCurrentBusy = computed(() => busy.value && pendingCacheKey.value === props.cacheKey);

const showIdleWelcome = computed(
  () => hasConfig.value && hasData.value && !cached.value && !showCurrentBusy.value && !error.value
);

const phaseText = computed(() => {
  const sec = elapsedMs.value / 1000;
  if (sec < 1.2) return t("准备脱敏摘要…", "Preparing summary…");
  if (sec < 6) return t("模型分析中…", "Analyzing…");
  return t("整理分析结果…", "Formatting result…");
});

const thinkingPillText = computed(() => {
  if (activeThinkingLevel.value) {
    return `${t("推理", "Reasoning")}: ${levelLabel(activeThinkingLevel.value, true)}`;
  }
  return t("推理: 默认", "Reasoning: Auto");
});

const thinkingCapNote = computed(() => {
  const cap = thinkingCap.value;
  if (props.locale === "zh") {
    return cap.note_zh || "该模型未声明可调节的推理强度，不做猜测";
  }
  return cap.note_en || "No configurable reasoning effort declared";
});

function levelLabel(lvl: string, short = false): string {
  switch (lvl.toLowerCase()) {
    case "auto":
      return t("默认", "Default");
    case "off":
      return t("关闭", "Off");
    case "none":
      return short ? t("关闭", "None") : t("关闭 (none)", "None");
    case "minimal":
      return short ? t("极低", "Minimal") : t("极低 (minimal)", "Minimal");
    case "low":
      return short ? t("低", "Low") : t("低 (low)", "Low");
    case "medium":
      return short ? t("中", "Medium") : t("中 (medium)", "Medium");
    case "high":
      return short ? t("高", "High") : t("高 (high)", "High");
    case "xhigh":
      return short ? t("极高", "XHigh") : t("极高 (xhigh)", "XHigh");
    case "max":
      return short ? t("最高", "Max") : t("最高 (max)", "Max");
    case "on":
      return t("开启", "On");
    default:
      return lvl;
  }
}

function sourceLabel(src: ThinkingSupportSource): string {
  switch (src) {
    case "api_metadata":
      return t("接口声明", "API metadata");
    case "official_spec":
      return t("官方规格", "Official spec");
    case "live_probe":
      return t("接口实测", "Live probed");
    default:
      return t("未声明", "Undeclared");
  }
}

async function syncOfficialSpec() {
  const ep = props.endpoint.trim();
  const mdl = model.value.trim();
  probeError.value = "";
  const seq = ++specSeq;
  if (!mdl) {
    localSpecCap.value = null;
    return;
  }
  try {
    const cap = await invoke<ModelThinkingCapability>("get_model_thinking_capability", {
      endpoint: ep,
      model: mdl,
    });
    if (seq === specSeq) {
      localSpecCap.value = cap;
    }
  } catch {
    if (seq === specSeq) {
      localSpecCap.value = null;
    }
  }
}

watch(
  [() => props.endpoint, () => model.value],
  () => {
    void syncOfficialSpec();
  },
  { immediate: true }
);

watch(
  () => props.cacheKey,
  () => {
    error.value = "";
    question.value = "";
    presetsExpanded.value = false;
    closePopovers();
    void nextTick(resizeTextarea);
  }
);

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) {
      closePopovers();
    } else {
      void nextTick(resizeTextarea);
    }
  }
);

function resizeTextarea() {
  const el = textareaRef.value;
  if (!el) return;
  el.style.height = "auto";
  const nextH = Math.min(110, Math.max(40, el.scrollHeight));
  el.style.height = `${nextH}px`;
}

function closePopovers() {
  modelMenuOpen.value = false;
  thinkingMenuOpen.value = false;
}

function toggleModelMenu() {
  const next = !modelMenuOpen.value;
  thinkingMenuOpen.value = false;
  modelMenuOpen.value = next;
}

function toggleThinkingMenu() {
  const next = !thinkingMenuOpen.value;
  modelMenuOpen.value = false;
  probeError.value = "";
  thinkingMenuOpen.value = next;
}

function selectModel(id: string) {
  model.value = id;
  modelMenuOpen.value = false;
}

function selectThinking(lvl: string) {
  setThinkingChoice(props.endpoint, model.value, lvl);
  thinkingMenuOpen.value = false;
}

function openSettingsFromMenu() {
  closePopovers();
  emit("configure");
}

async function runThinkingProbe() {
  if (probingThinking.value) return;
  if (!hasConfig.value) {
    openSettingsFromMenu();
    return;
  }
  const ep = props.endpoint.trim();
  const mdl = model.value.trim();
  probingThinking.value = true;
  probeError.value = "";
  try {
    const cap = await invoke<ModelThinkingCapability>("probe_model_thinking", {
      request: {
        endpoint: ep,
        model: mdl,
        api_key: props.apiKey.trim(),
      },
    });
    setProbedThinkingCapability(ep, mdl, cap);
  } catch (e) {
    probeError.value = String(e);
  } finally {
    probingThinking.value = false;
  }
}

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

function onDocPointerDown(e: PointerEvent) {
  const target = e.target as Node | null;
  if (!target) return;
  if (modelMenuOpen.value && modelAnchorRef.value && !modelAnchorRef.value.contains(target)) {
    modelMenuOpen.value = false;
  }
  if (
    thinkingMenuOpen.value &&
    thinkingAnchorRef.value &&
    !thinkingAnchorRef.value.contains(target)
  ) {
    thinkingMenuOpen.value = false;
  }
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === "Escape" && props.open) {
    if (modelMenuOpen.value || thinkingMenuOpen.value) {
      e.stopPropagation();
      closePopovers();
      return;
    }
    e.stopPropagation();
    emit("close");
  }
}

function onEnterKey(e: KeyboardEvent) {
  if (e.isComposing || e.keyCode === 229) return;
  e.preventDefault();
  void runAnalysis();
}

onMounted(() => {
  window.addEventListener("keydown", onKeydown);
  document.addEventListener("pointerdown", onDocPointerDown);
});

onUnmounted(() => {
  stopClock();
  window.removeEventListener("keydown", onKeydown);
  document.removeEventListener("pointerdown", onDocPointerDown);
});

function riskLabel(risk: AiRiskLevel): string {
  switch (risk) {
    case "low":
      return t("低风险", "Low");
    case "medium":
      return t("需复核", "Review");
    case "high":
      return t("高注意", "Caution");
    default:
      return t("参考", "Info");
  }
}

function formatTime(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

async function runAnalysis(customPrompt?: string, forceFresh = false) {
  if (busy.value) return;
  if (!hasConfig.value) {
    emit("configure");
    return;
  }
  if (!hasData.value) return;

  closePopovers();
  presetsExpanded.value = false;

  const activeQuestion = (customPrompt !== undefined ? customPrompt : question.value).trim();
  const activeKey = props.cacheKey;
  const activeFingerprint = props.context.fingerprint;
  const activeModel = model.value.trim();
  const cap = thinkingCap.value;
  const chosenLevel = activeThinkingLevel.value;

  // Instant cache reuse when asking the exact same question on unchanged page data.
  const hit = cached.value;
  if (
    !forceFresh &&
    hit &&
    hit.fingerprint === activeFingerprint &&
    hit.model === activeModel &&
    (hit.thinkingLevel ?? null) === (chosenLevel ?? null) &&
    hit.question === activeQuestion
  ) {
    error.value = "";
    if (customPrompt === undefined) {
      question.value = "";
      void nextTick(resizeTextarea);
    }
    return;
  }

  const seq = ++requestSeq;

  lastAttemptedQuestion.value = activeQuestion;
  pendingQuestion.value = activeQuestion;
  pendingCacheKey.value = activeKey;
  if (customPrompt === undefined) {
    question.value = "";
    void nextTick(resizeTextarea);
  }

  busy.value = true;
  error.value = "";
  startClock();
  void nextTick(() => {
    if (stageRef.value) stageRef.value.scrollTop = 0;
  });

  try {
    const response = await invoke<WorkspaceAiResponse>("analyze_workspace_context", {
      request: {
        endpoint: props.endpoint.trim(),
        model: activeModel,
        api_key: props.apiKey.trim(),
        language: props.locale,
        scope: props.context.scope,
        summary_metrics: props.context.summaryMetrics,
        items: props.context.items,
        user_question: activeQuestion || null,
        thinking_level: chosenLevel,
        thinking_param_style: cap.configurable && chosenLevel ? cap.param_style : null,
      },
    });
    if (seq === requestSeq) {
      setAiCachedResult(activeKey, {
        fingerprint: activeFingerprint,
        model: activeModel,
        thinkingLevel: response.applied_thinking_level ?? chosenLevel,
        question: activeQuestion,
        generatedAt: Date.now(),
        response,
      });
    }
  } catch (e) {
    if (seq === requestSeq) {
      error.value = String(e);
      if (customPrompt === undefined && activeQuestion && !question.value.trim()) {
        question.value = activeQuestion;
        void nextTick(resizeTextarea);
      }
    }
  } finally {
    if (seq === requestSeq) {
      busy.value = false;
      stopClock();
    }
  }
}

function cancelAnalysis() {
  if (!busy.value) return;
  ++requestSeq;
  busy.value = false;
  stopClock();
  void invoke("cancel_ai_analysis").catch(() => {});
}

function clearResult() {
  setAiCachedResult(props.cacheKey, null);
  error.value = "";
  lastAttemptedQuestion.value = "";
  presetsExpanded.value = false;
}
</script>

<template>
  <Teleport to="body">
    <Transition name="cd-drawer">
      <div
        v-if="open"
        class="cd-ai-backdrop"
        role="presentation"
        @click.self="emit('close')"
      >
        <aside
          class="cd-ai-drawer"
          role="dialog"
          aria-modal="true"
          aria-labelledby="cd-ai-drawer-title"
        >
          <header class="cd-ai-drawer-head">
            <div class="flex items-center gap-2 min-w-0">
              <span class="hw-icon-badge hw-icon-accent">
                <Icon name="sparkles" :size="14" />
              </span>
              <h2 id="cd-ai-drawer-title" class="truncate">
                {{ t("AI 分析", "AI Analysis") }}
                <span class="cd-ai-scope-badge">
                  {{ locale === "zh" ? context.scopeTitleZh : context.scopeTitleEn }}
                </span>
              </h2>
            </div>
            <div class="flex items-center gap-1 shrink-0">
              <button
                type="button"
                class="cd-button cd-button-quiet cd-button-icon-sm"
                :title="t('模型设置', 'Model settings')"
                :aria-label="t('模型设置', 'Model settings')"
                @click="emit('configure')"
              >
                <Icon name="settings" :size="14" />
              </button>
              <button
                type="button"
                class="cd-button cd-button-quiet cd-button-icon-sm"
                :title="t('关闭', 'Close')"
                :aria-label="t('关闭', 'Close')"
                @click="emit('close')"
              >
                <Icon name="x" :size="15" />
              </button>
            </div>
          </header>

          <!-- Scrollable Agent Stage -->
          <div ref="stageRef" class="cd-ai-stage">
            <!-- Unconfigured callout -->
            <div v-if="!hasConfig" class="cd-ai-callout">
              <div class="min-w-0 flex-1">
                <strong>{{ t("尚未配置模型", "Model not configured") }}</strong>
                <p>
                  {{
                    t(
                      "填写 API 地址与密钥后即可分析当前页面。",
                      "Add an API URL and key to analyze this page."
                    )
                  }}
                </p>
              </div>
              <button
                type="button"
                class="cd-button cd-button-primary cd-button-sm shrink-0"
                @click="emit('configure')"
              >
                {{ t("去设置", "Settings") }}
              </button>
            </div>

            <!-- Empty data hint -->
            <div v-else-if="!hasData" class="cd-ai-empty-stage">
              <Icon name="layers" :size="20" />
              <span>{{ locale === "zh" ? context.emptyHintZh : context.emptyHintEn }}</span>
            </div>

            <!-- Idle Welcome + Preset Common Questions -->
            <div v-else-if="showIdleWelcome" class="cd-ai-welcome">
              <div class="cd-ai-welcome-head">
                <span class="cd-ai-welcome-icon">
                  <Icon name="sparkles" :size="18" />
                </span>
                <h3>{{ locale === "zh" ? context.scopeTitleZh : context.scopeTitleEn }}</h3>
                <p>{{ locale === "zh" ? context.scopeHintZh : context.scopeHintEn }}</p>
              </div>

              <div v-if="quickPrompts.length" class="cd-ai-presets-section">
                <div class="cd-ai-presets-label">
                  {{ t("常用问题", "Suggested questions") }}
                </div>
                <div class="cd-ai-presets-grid">
                  <button
                    v-for="p in quickPrompts"
                    :key="p"
                    type="button"
                    class="cd-ai-preset-btn"
                    :disabled="busy"
                    @click="runAnalysis(p)"
                  >
                    <span>{{ p }}</span>
                    <Icon name="chevron-right" :size="12" class="cd-ai-preset-arrow" />
                  </button>
                </div>
              </div>
            </div>

            <!-- Active / Busy / Error / Result -->
            <template v-else>
              <!-- Busy view -->
              <template v-if="showCurrentBusy">
                <div class="cd-ai-user-row">
                  <div class="cd-ai-user-bubble">
                    {{ pendingQuestion || t("综合分析当前页面", "Analyze this page") }}
                  </div>
                </div>
                <div class="cd-work-panel cd-work-panel-active cd-work-panel-compact" role="status">
                  <div class="cd-work-head">
                    <div class="cd-radar cd-radar-sm" aria-hidden="true">
                      <span class="cd-radar-ring" />
                      <span class="cd-radar-ring cd-radar-ring-delay" />
                      <span class="cd-radar-core">
                        <Icon name="sparkles" :size="12" class="cd-pulse-icon" />
                      </span>
                    </div>
                    <div class="min-w-0 flex-1">
                      <div class="cd-work-title text-[12px] truncate">{{ phaseText }}</div>
                    </div>
                    <span class="cd-work-timer cd-code">{{ (elapsedMs / 1000).toFixed(1) }}s</span>
                  </div>
                  <div class="cd-progress-track cd-progress-track-thin">
                    <div class="cd-progress-fill cd-progress-indeterminate" />
                  </div>
                </div>
              </template>

              <!-- Error banner -->
              <template v-else-if="error">
                <div v-if="!cached && lastAttemptedQuestion" class="cd-ai-user-row">
                  <div class="cd-ai-user-bubble">{{ lastAttemptedQuestion }}</div>
                </div>
                <div class="cd-ai-error-box" role="alert">
                  <p class="cd-error text-xs break-words flex-1 min-w-0">{{ error }}</p>
                  <button
                    type="button"
                    class="cd-button cd-button-outline cd-button-sm shrink-0"
                    @click="runAnalysis(lastAttemptedQuestion || undefined)"
                  >
                    {{ t("重试", "Retry") }}
                  </button>
                </div>
              </template>

              <!-- Cached structured result -->
              <section v-if="cached && !showCurrentBusy" class="cd-ai-result cd-fade-in">
                <div class="cd-ai-user-row">
                  <div class="cd-ai-user-bubble">
                    {{ cached.question || t("综合分析当前页面", "Analyze this page") }}
                  </div>
                </div>

                <div class="cd-ai-result-meta">
                  <span class="cd-code truncate cd-ai-meta-model" :title="cached.model">
                    {{ cached.model }}
                  </span>
                  <span
                    v-if="cached.response.applied_thinking_level"
                    class="cd-ai-thinking-tag"
                  >
                    {{ levelLabel(cached.response.applied_thinking_level, true) }}
                  </span>
                  <span class="cd-code shrink-0">
                    {{ formatTime(cached.generatedAt) }}
                  </span>
                  <span v-if="isStale" class="hw-val-warn text-[11px] shrink-0">
                    {{ t("数据已更新", "Stale") }}
                  </span>
                  <button
                    type="button"
                    class="ai-text-link ml-auto shrink-0"
                    @click="runAnalysis(cached.question, true)"
                  >
                    {{ t("重新分析", "Re-run") }}
                  </button>
                  <button
                    type="button"
                    class="ai-text-link shrink-0"
                    @click="clearResult"
                  >
                    {{ t("清空", "Clear") }}
                  </button>
                </div>

                <p v-if="cached.response.thinking_fallback" class="cd-ai-fallback-note">
                  <Icon name="info" :size="12" class="shrink-0 mt-0.5" />
                  <span>
                    {{
                      t(
                        "已自动调整推理参数或生成长度并完成分析。",
                        "Analysis completed after adjusting reasoning or generation limits."
                      )
                    }}
                  </span>
                </p>

                <div
                  v-if="cached.response.summary || cached.response.priority_tip"
                  class="cd-ai-summary-card"
                >
                  <p v-if="cached.response.summary" class="whitespace-pre-line">
                    {{ cached.response.summary }}
                  </p>
                  <div v-if="cached.response.priority_tip" class="cd-ai-priority">
                    <Icon name="check" :size="12" class="shrink-0 mt-0.5" />
                    <span>{{ cached.response.priority_tip }}</span>
                  </div>
                </div>

                <ul v-if="cached.response.items.length" class="cd-ai-finding-list">
                  <li
                    v-for="finding in cached.response.items"
                    :key="finding.id"
                    class="cd-ai-finding"
                    @contextmenu="
                      context.localMeta[finding.id]?.localPath &&
                        !context.localMeta[finding.id].localPath!.startsWith('android:') &&
                        openPathMenu($event, context.localMeta[finding.id].localPath!)
                    "
                  >
                    <div class="cd-ai-finding-head">
                      <span class="cd-ai-risk" :data-risk="finding.risk">
                        {{ riskLabel(finding.risk) }}
                      </span>
                      <strong class="truncate flex-1">
                        {{ context.localMeta[finding.id]?.title ?? `#${finding.id}` }}
                      </strong>
                      <span
                        v-if="context.localMeta[finding.id]?.metricText"
                        class="cd-code cd-muted text-[11px] shrink-0"
                      >
                        {{ context.localMeta[finding.id].metricText }}
                      </span>
                    </div>
                    <p class="cd-ai-finding-advice">{{ finding.advice }}</p>
                    <div
                      v-if="
                        finding.verify_step ||
                        (context.localMeta[finding.id]?.localPath &&
                          (context.scope === 'smart_cleanup' ||
                            context.scope === 'disk_analysis' ||
                            context.scope === 'migration' ||
                            context.scope === 'android_storage'))
                      "
                      class="cd-ai-finding-verify"
                    >
                      <span v-if="finding.verify_step">{{ finding.verify_step }}</span>
                      <button
                        v-if="
                          context.localMeta[finding.id]?.localPath &&
                          (context.scope === 'smart_cleanup' ||
                            context.scope === 'disk_analysis' ||
                            context.scope === 'migration' ||
                            context.scope === 'android_storage')
                        "
                        type="button"
                        class="ai-text-link shrink-0 ml-auto"
                        @click="emit('locate', context.localMeta[finding.id].localPath!)"
                      >
                        {{ context.scope === 'android_storage' ? t("定位目录", "Reveal") : t("定位", "Locate") }}
                      </button>
                    </div>
                  </li>
                </ul>
              </section>
            </template>
          </div>

          <!-- Standard AI Agent Bottom Composer -->
          <div class="cd-ai-composer-wrap">
            <!-- Collapsible follow-up preset questions above composer when result/error is shown -->
            <div
              v-if="hasConfig && hasData && (cached || error) && !showCurrentBusy && quickPrompts.length"
              class="cd-ai-followup-bar"
            >
              <button
                type="button"
                class="cd-ai-followup-toggle"
                :aria-expanded="presetsExpanded"
                @click="presetsExpanded = !presetsExpanded"
              >
                <Icon name="sparkles" :size="11" />
                <span>{{ t("常用问题", "Suggested") }} ({{ quickPrompts.length }})</span>
                <Icon
                  name="chevron-down"
                  :size="11"
                  class="cd-ai-up-chevron"
                  :class="{ 'is-open': presetsExpanded }"
                />
              </button>
              <div v-if="presetsExpanded" class="cd-ai-quick-row">
                <button
                  v-for="p in quickPrompts"
                  :key="p"
                  type="button"
                  class="cd-folder-quick-chip"
                  :disabled="busy"
                  @click="runAnalysis(p)"
                >
                  {{ p }}
                </button>
              </div>
            </div>

            <div class="cd-ai-composer" :data-disabled="!hasConfig || !hasData">
              <textarea
                ref="textareaRef"
                v-model="question"
                rows="2"
                maxlength="300"
                class="cd-ai-textarea"
                :disabled="busy || !hasConfig || !hasData"
                :placeholder="
                  !hasConfig
                    ? t('请先在模型设置中配置 API…', 'Configure API in settings first…')
                    : !hasData
                      ? locale === 'zh'
                        ? context.emptyHintZh
                        : context.emptyHintEn
                      : t('输入问题，Enter 分析，Shift+Enter 换行…', 'Ask a question… Enter to run')
                "
                :aria-label="t('AI 分析提问', 'AI analysis prompt')"
                @input="resizeTextarea"
                @keydown.enter.exact="onEnterKey"
              />

              <div class="cd-ai-composer-bar">
                <div class="cd-ai-composer-left">
                  <!-- Model selector pill -->
                  <div ref="modelAnchorRef" class="cd-ai-pop-anchor">
                    <button
                      type="button"
                      class="cd-ai-pill-btn"
                      :title="model ? `${t('切换模型', 'Switch model')}: ${model}` : t('选择模型', 'Select model')"
                      :aria-expanded="modelMenuOpen"
                      aria-haspopup="listbox"
                      @click="toggleModelMenu"
                    >
                      <span class="cd-code truncate cd-ai-pill-model">
                        {{ model.trim() || t("选择模型", "Model") }}
                      </span>
                      <Icon
                        name="chevron-down"
                        :size="11"
                        class="cd-ai-up-chevron"
                        :class="{ 'is-open': modelMenuOpen }"
                      />
                    </button>

                    <Transition name="cd-pop-up">
                      <div
                        v-if="modelMenuOpen"
                        class="cd-ai-up-popover cd-ai-up-popover-models"
                        role="listbox"
                        :aria-label="t('可用模型', 'Available models')"
                      >
                        <div class="cd-ai-up-head">
                          <span>{{ t("当前模型", "Model") }}</span>
                        </div>
                        <button
                          v-if="model.trim() && !matchedCachedModel"
                          type="button"
                          class="cd-popover-option cd-popover-model"
                          role="option"
                          aria-selected="true"
                          @click="modelMenuOpen = false"
                        >
                          <span class="cd-code truncate">{{ model.trim() }}</span>
                          <Icon name="check" :size="12" class="shrink-0" />
                        </button>
                        <template v-if="fetchedModels.length">
                          <button
                            v-for="m in fetchedModels"
                            :key="m.id"
                            type="button"
                            class="cd-popover-option cd-popover-model"
                            role="option"
                            :aria-selected="m.id.toLowerCase() === model.trim().toLowerCase()"
                            @click="selectModel(m.id)"
                          >
                            <span class="min-w-0 flex-1 truncate cd-code">{{ m.id }}</span>
                            <Icon
                              v-if="m.id.toLowerCase() === model.trim().toLowerCase()"
                              name="check"
                              :size="12"
                              class="shrink-0"
                            />
                          </button>
                        </template>
                        <div v-else class="cd-ai-up-note">
                          {{
                            t(
                              "尚未拉取模型列表，可在模型设置中获取。",
                              "No cached models yet. Fetch in Model settings."
                            )
                          }}
                        </div>
                        <div class="cd-popover-divider" />
                        <button
                          type="button"
                          class="cd-popover-option cd-popover-custom"
                          @click="openSettingsFromMenu"
                        >
                          <span class="flex items-center gap-1.5">
                            <Icon name="settings" :size="12" />
                            {{ t("模型设置…", "Model settings…") }}
                          </span>
                        </button>
                      </div>
                    </Transition>
                  </div>

                  <!-- Thinking depth selector pill (strictly zero-guessing) -->
                  <div ref="thinkingAnchorRef" class="cd-ai-pop-anchor">
                    <button
                      type="button"
                      class="cd-ai-pill-btn"
                      :data-active="Boolean(activeThinkingLevel)"
                      :title="t('推理强度（仅显示已确认等级）', 'Reasoning effort (verified levels only)')"
                      :aria-expanded="thinkingMenuOpen"
                      aria-haspopup="menu"
                      @click="toggleThinkingMenu"
                    >
                      <Icon name="sliders" :size="11" />
                      <span class="truncate">{{ thinkingPillText }}</span>
                      <Icon
                        name="chevron-down"
                        :size="11"
                        class="cd-ai-up-chevron"
                        :class="{ 'is-open': thinkingMenuOpen }"
                      />
                    </button>

                    <Transition name="cd-pop-up">
                      <div
                        v-if="thinkingMenuOpen"
                        class="cd-ai-up-popover cd-ai-up-popover-thinking"
                        role="menu"
                        :aria-label="t('推理强度', 'Reasoning effort')"
                      >
                        <div class="cd-ai-up-head">
                          <span>{{ t("推理强度", "Reasoning effort") }}</span>
                          <span class="cd-ai-source-chip" :data-source="thinkingCap.source">
                            {{ sourceLabel(thinkingCap.source) }}
                          </span>
                        </div>

                        <button
                          type="button"
                          class="cd-popover-option cd-popover-model"
                          role="menuitemradio"
                          :aria-checked="!activeThinkingLevel"
                          :aria-selected="!activeThinkingLevel"
                          @click="selectThinking('auto')"
                        >
                          <span>{{ t("默认", "Default") }}</span>
                          <Icon v-if="!activeThinkingLevel" name="check" :size="12" />
                        </button>

                        <template v-if="thinkingCap.configurable && thinkingCap.levels.length">
                          <button
                            v-for="lvl in thinkingCap.levels"
                            :key="lvl"
                            type="button"
                            class="cd-popover-option cd-popover-model"
                            role="menuitemradio"
                            :aria-checked="activeThinkingLevel === lvl"
                            :aria-selected="activeThinkingLevel === lvl"
                            @click="selectThinking(lvl)"
                          >
                            <span>{{ levelLabel(lvl) }}</span>
                            <Icon v-if="activeThinkingLevel === lvl" name="check" :size="12" />
                          </button>
                        </template>
                        <div v-else class="cd-ai-up-note">
                          {{ thinkingCapNote }}
                        </div>

                        <p v-if="probeError" class="cd-ai-up-error">{{ probeError }}</p>

                        <div class="cd-popover-divider" />
                        <button
                          v-if="hasConfig"
                          type="button"
                          class="cd-popover-option cd-popover-custom"
                          :disabled="probingThinking"
                          :title="t('查询模型元数据并校验接口支持的参数', 'Query model metadata & validate API parameter')"
                          @click="runThinkingProbe"
                        >
                          <span class="flex items-center gap-1.5">
                            <span v-if="probingThinking" class="cd-spinner" aria-hidden="true" />
                            <Icon v-else name="refresh" :size="12" />
                            {{
                              probingThinking
                                ? t("检测中…", "Probing…")
                                : thinkingCap.source === "live_probe"
                                  ? t("重新检测", "Re-probe")
                                  : t("检测", "Probe")
                            }}
                          </span>
                        </button>
                        <button
                          v-else
                          type="button"
                          class="cd-popover-option cd-popover-custom"
                          @click="openSettingsFromMenu"
                        >
                          <span class="flex items-center gap-1.5">
                            <Icon name="settings" :size="12" />
                            {{ t("先配置 API…", "Configure API…") }}
                          </span>
                        </button>
                      </div>
                    </Transition>
                  </div>
                </div>

                <button
                  v-if="busy"
                  type="button"
                  class="cd-button cd-button-outline cd-ai-send-btn shrink-0"
                  @click="cancelAnalysis"
                >
                  <Icon name="x" :size="13" />
                  <span>{{ t("停止", "Stop") }}</span>
                </button>
                <button
                  v-else
                  type="button"
                  class="cd-button cd-button-primary cd-ai-send-btn shrink-0"
                  :disabled="!hasData || !hasConfig"
                  :title="
                    !hasConfig
                      ? t('请先配置模型', 'Configure model first')
                      : !hasData
                        ? t('当前页面暂无可分析数据', 'No data to analyze yet')
                        : t('开始分析 (Enter)', 'Analyze (Enter)')
                  "
                  @click="runAnalysis()"
                >
                  <Icon name="arrow-up" :size="13" />
                  <span>{{ t("分析", "Analyze") }}</span>
                </button>
              </div>
            </div>

            <div class="cd-ai-foot-hint">
              <span class="truncate">
                {{ t("仅发送脱敏摘要 · 只读建议", "Anonymized summary only · Read-only") }}
              </span>
              <span class="shrink-0">Ctrl+Shift+A</span>
            </div>
          </div>
        </aside>
      </div>
    </Transition>
  </Teleport>
</template>
