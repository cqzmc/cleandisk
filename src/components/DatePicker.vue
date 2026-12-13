<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import Icon from "./Icon.vue";

const props = withDefaults(
  defineProps<{
    locale: "zh" | "en";
    placeholder?: string;
    ariaLabel?: string;
    disabled?: boolean;
    highlightedDates?: Set<string>;
    availableMonths?: string[];
  }>(),
  {
    placeholder: "",
    ariaLabel: "",
    disabled: false,
  }
);

const model = defineModel<string>({ required: true });
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const rootRef = ref<HTMLElement | null>(null);
const open = ref(false);
const mode = ref<"days" | "months">("days");
const monthOnly = computed(() => props.availableMonths !== undefined);

function parseIso(raw: string): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(raw.trim());
  if (!m) return null;
  const y = Number(m[1]);
  const mo = Number(m[2]) - 1;
  const d = Number(m[3]);
  const dt = new Date(y, mo, d);
  if (dt.getFullYear() !== y || dt.getMonth() !== mo || dt.getDate() !== d) return null;
  return dt;
}

function toIso(y: number, m0: number, d: number): string {
  return `${y}-${String(m0 + 1).padStart(2, "0")}-${String(d).padStart(2, "0")}`;
}

const today = new Date();
const todayIso = toIso(today.getFullYear(), today.getMonth(), today.getDate());

function selectedDate(): Date | null {
  return parseIso(monthOnly.value ? `${model.value}-01` : model.value);
}

const initialDate = selectedDate() ?? today;
const viewYear = ref(initialDate.getFullYear());
const viewMonth = ref(initialDate.getMonth()); // 0..11

watch(
  () => model.value,
  () => {
    const parsed = selectedDate();
    if (parsed) {
      viewYear.value = parsed.getFullYear();
      viewMonth.value = parsed.getMonth();
    }
  }
);

const weekdays = computed(() =>
  props.locale === "zh"
    ? ["一", "二", "三", "四", "五", "六", "日"]
    : ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
);

const monthLabels = computed(() =>
  props.locale === "zh"
    ? ["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"]
    : ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
);

const headerLabel = computed(() =>
  props.locale === "zh"
    ? `${viewYear.value}年 ${viewMonth.value + 1}月`
    : `${monthLabels.value[viewMonth.value]} ${viewYear.value}`
);

const displayLabel = computed(() => {
  if (monthOnly.value && model.value === "unknown") return t("未知", "Unknown");
  const parsed = selectedDate();
  if (!parsed) return "";
  return model.value;
});

interface DayCell {
  iso: string;
  day: number;
  inMonth: boolean;
  isToday: boolean;
  isSelected: boolean;
  hasEvent: boolean;
}

const calendarCells = computed<DayCell[]>(() => {
  const y = viewYear.value;
  const m = viewMonth.value;
  const firstDay = new Date(y, m, 1);
  // Monday-first offset: Mon=0 .. Sun=6
  const startOffset = (firstDay.getDay() + 6) % 7;
  const daysInMonth = new Date(y, m + 1, 0).getDate();
  const prevMonthDays = new Date(y, m, 0).getDate();
  const cells: DayCell[] = [];
  const selected = model.value.trim();

  for (let i = startOffset - 1; i >= 0; i--) {
    const d = prevMonthDays - i;
    const prevDate = new Date(y, m - 1, d);
    const iso = toIso(prevDate.getFullYear(), prevDate.getMonth(), d);
    cells.push({
      iso,
      day: d,
      inMonth: false,
      isToday: iso === todayIso,
      isSelected: iso === selected,
      hasEvent: Boolean(props.highlightedDates?.has(iso)),
    });
  }

  for (let d = 1; d <= daysInMonth; d++) {
    const iso = toIso(y, m, d);
    cells.push({
      iso,
      day: d,
      inMonth: true,
      isToday: iso === todayIso,
      isSelected: iso === selected,
      hasEvent: Boolean(props.highlightedDates?.has(iso)),
    });
  }

  const remainder = cells.length % 7 === 0 ? 0 : 7 - (cells.length % 7);
  for (let d = 1; d <= remainder; d++) {
    const nextDate = new Date(y, m + 1, d);
    const iso = toIso(nextDate.getFullYear(), nextDate.getMonth(), d);
    cells.push({
      iso,
      day: d,
      inMonth: false,
      isToday: iso === todayIso,
      isSelected: iso === selected,
      hasEvent: Boolean(props.highlightedDates?.has(iso)),
    });
  }

  return cells;
});

function toggleOpen() {
  if (props.disabled) return;
  open.value = !open.value;
  if (open.value) {
    mode.value = monthOnly.value ? "months" : "days";
    const latest = props.availableMonths?.[0];
    const parsed = selectedDate() ?? (latest ? parseIso(`${latest}-01`) : null);
    if (parsed) {
      viewYear.value = parsed.getFullYear();
      viewMonth.value = parsed.getMonth();
    }
  }
}

function stepPrev() {
  if (mode.value === "months") {
    viewYear.value -= 1;
    return;
  }
  if (viewMonth.value === 0) {
    viewMonth.value = 11;
    viewYear.value -= 1;
  } else {
    viewMonth.value -= 1;
  }
}

function stepNext() {
  if (mode.value === "months") {
    viewYear.value += 1;
    return;
  }
  if (viewMonth.value === 11) {
    viewMonth.value = 0;
    viewYear.value += 1;
  } else {
    viewMonth.value += 1;
  }
}

function chooseMonth(monthIdx: number) {
  viewMonth.value = monthIdx;
  if (monthOnly.value) {
    model.value = monthIso(monthIdx);
    open.value = false;
    return;
  }
  mode.value = "days";
}

function monthIso(monthIdx: number) {
  return toIso(viewYear.value, monthIdx, 1).slice(0, 7);
}

function chooseUndated() {
  model.value = "unknown";
  open.value = false;
}

function selectDay(iso: string) {
  model.value = iso;
  open.value = false;
}

function pickToday() {
  viewYear.value = today.getFullYear();
  viewMonth.value = today.getMonth();
  model.value = todayIso;
  open.value = false;
}

function clearDate() {
  model.value = "";
  open.value = false;
}

function onDocPointerDown(e: PointerEvent) {
  if (!open.value) return;
  const target = e.target as Node | null;
  if (rootRef.value && target && !rootRef.value.contains(target)) {
    open.value = false;
  }
}

function onDocKeydown(e: KeyboardEvent) {
  if (e.key === "Escape" && open.value) {
    e.stopPropagation();
    open.value = false;
  }
}

onMounted(() => {
  document.addEventListener("pointerdown", onDocPointerDown);
  document.addEventListener("keydown", onDocKeydown, true);
});

onUnmounted(() => {
  document.removeEventListener("pointerdown", onDocPointerDown);
  document.removeEventListener("keydown", onDocKeydown, true);
});
</script>

<template>
  <div ref="rootRef" class="cd-datepicker" :data-open="open" :data-has-value="!!displayLabel">
    <button
      type="button"
      class="cd-datepicker-trigger"
      :disabled="disabled"
      :aria-label="ariaLabel || t('选择日期', 'Choose date')"
      aria-haspopup="dialog"
      :aria-expanded="open"
      @click="toggleOpen"
    >
      <Icon name="calendar" :size="13" class="cd-datepicker-icon" />
      <span class="cd-datepicker-value" :class="displayLabel ? 'cd-code' : 'cd-muted'">
        {{ displayLabel || placeholder || t("全部日期", "Any date") }}
      </span>
      <span
        v-if="displayLabel && !disabled"
        role="button"
        tabindex="-1"
        class="cd-datepicker-clear"
        :title="t('清除日期', 'Clear date')"
        :aria-label="t('清除日期', 'Clear date')"
        @click.stop="clearDate"
      >
        <Icon name="x" :size="11" />
      </span>
      <Icon
        v-else
        name="chevron-down"
        :size="12"
        class="cd-pill-chevron"
        :class="{ 'is-open': open }"
      />
    </button>

    <Transition name="cd-pop">
      <div
        v-if="open"
        class="cd-popover-menu cd-datepicker-popover"
        role="dialog"
        :aria-label="ariaLabel || t('选择日期', 'Choose date')"
      >
        <div class="cd-dp-header">
          <button
            type="button"
            class="cd-dp-nav-btn"
            :aria-label="mode === 'months' ? t('上一年', 'Previous year') : t('上个月', 'Previous month')"
            @click="stepPrev"
          >
            <Icon name="chevron-left" :size="14" />
          </button>
          <button
            type="button"
            class="cd-dp-title-btn"
            v-if="!monthOnly"
            :title="mode === 'days' ? t('切换月份', 'Switch month') : t('返回日历', 'Back to days')"
            @click="mode = mode === 'days' ? 'months' : 'days'"
          >
            <span>{{ mode === "months" ? `${viewYear}${props.locale === "zh" ? "年" : ""}` : headerLabel }}</span>
            <Icon name="chevron-down" :size="11" class="cd-pill-chevron" :class="{ 'is-open': mode === 'months' }" />
          </button>
          <span v-else class="cd-dp-title-btn">{{ viewYear }}{{ locale === 'zh' ? '年' : '' }}</span>
          <button
            type="button"
            class="cd-dp-nav-btn"
            :aria-label="mode === 'months' ? t('下一年', 'Next year') : t('下个月', 'Next month')"
            @click="stepNext"
          >
            <Icon name="chevron-right" :size="14" />
          </button>
        </div>

        <div v-if="mode === 'months'" class="cd-dp-months">
          <button
            v-for="(label, idx) in monthLabels"
            :key="label"
            type="button"
            class="cd-dp-month-btn"
            :data-selected="monthOnly ? model === monthIso(idx) : idx === viewMonth"
            :disabled="availableMonths ? !availableMonths.includes(monthIso(idx)) : false"
            @click="chooseMonth(idx)"
          >
            {{ label }}
          </button>
        </div>

        <template v-else>
          <div class="cd-dp-weekdays" aria-hidden="true">
            <span v-for="w in weekdays" :key="w">{{ w }}</span>
          </div>
          <div class="cd-dp-grid">
            <button
              v-for="cell in calendarCells"
              :key="cell.iso"
              type="button"
              class="cd-dp-day"
              :data-outside="!cell.inMonth"
              :data-today="cell.isToday"
              :data-selected="cell.isSelected"
              :aria-pressed="cell.isSelected"
              :title="cell.iso"
              @click="selectDay(cell.iso)"
            >
              <span>{{ cell.day }}</span>
              <span v-if="cell.hasEvent" class="cd-dp-event-dot" aria-hidden="true" />
            </button>
          </div>
        </template>

        <div class="cd-dp-footer">
          <button
            type="button"
            class="cd-button cd-button-quiet cd-button-xs"
            :disabled="!model"
            @click="clearDate"
          >
            {{ t("清除", "Clear") }}
          </button>
          <button v-if="monthOnly" type="button" class="cd-button cd-button-outline cd-button-xs" @click="chooseUndated">
            {{ t('未知', 'Unknown') }}
          </button>
          <button v-else
            type="button"
            class="cd-button cd-button-outline cd-button-xs"
            @click="pickToday"
          >
            {{ t("今天", "Today") }}
          </button>
        </div>
      </div>
    </Transition>
  </div>
</template>

<style scoped>
.cd-dp-month-btn:disabled { opacity: .42; cursor: default; }
</style>
