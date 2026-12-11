<script setup lang="ts" generic="T extends string | number">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import Icon from "./Icon.vue";

export interface AppSelectOption<V extends string | number = string | number> {
  value: V;
  label: string;
  disabled?: boolean;
  dotRisk?: string;
}

export interface AppSelectGroup<V extends string | number = string | number> {
  label: string;
  options: AppSelectOption<V>[];
}

const props = withDefaults(
  defineProps<{
    options?: AppSelectOption<T>[];
    groups?: AppSelectGroup<T>[];
    size?: "default" | "compact" | "soft";
    disabled?: boolean;
    placeholder?: string;
    ariaLabel?: string;
    ariaLabelledby?: string;
    title?: string;
    fullWidth?: boolean;
  }>(),
  {
    options: () => [],
    groups: () => [],
    size: "default",
    disabled: false,
    placeholder: "",
    ariaLabel: "",
    ariaLabelledby: "",
    title: "",
    fullWidth: false,
  }
);

const model = defineModel<T>({ required: true });

const triggerRef = ref<HTMLButtonElement | null>(null);
const menuRef = ref<HTMLElement | null>(null);
const open = ref(false);
const activeIndex = ref(-1);
const menuStyle = ref<Record<string, string>>({});

const normalizedGroups = computed<AppSelectGroup<T>[]>(() => {
  const result: AppSelectGroup<T>[] = [];
  if (props.options.length) {
    result.push({ label: "", options: props.options });
  }
  for (const g of props.groups) {
    if (g.options.length) {
      result.push(g);
    }
  }
  return result;
});

const flatOptions = computed<AppSelectOption<T>[]>(() =>
  normalizedGroups.value.flatMap((g) => g.options)
);

const selectedOption = computed(
  () => flatOptions.value.find((o) => o.value === model.value) ?? null
);

function updatePosition() {
  const el = triggerRef.value;
  if (!el) return;
  const rect = el.getBoundingClientRect();
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const minW = Math.max(rect.width, 136);
  const estHeight = Math.min(280, Math.max(88, flatOptions.value.length * 34 + normalizedGroups.value.length * 22 + 12));
  const spaceBelow = vh - rect.bottom - 8;
  const openUp = spaceBelow < estHeight && rect.top > spaceBelow;

  const left = Math.min(Math.max(8, rect.left), Math.max(8, vw - minW - 8));
  const style: Record<string, string> = {
    position: "fixed",
    left: `${left}px`,
    minWidth: `${minW}px`,
    maxWidth: `${Math.min(360, vw - 16)}px`,
  };
  if (openUp) {
    style.bottom = `${vh - rect.top + 5}px`;
    style.maxHeight = `${Math.min(280, Math.max(110, rect.top - 14))}px`;
  } else {
    style.top = `${rect.bottom + 5}px`;
    style.maxHeight = `${Math.min(280, Math.max(110, spaceBelow))}px`;
  }
  menuStyle.value = style;
}

async function openMenu() {
  if (props.disabled) return;
  open.value = true;
  activeIndex.value = flatOptions.value.findIndex((o) => o.value === model.value);
  await nextTick();
  updatePosition();
}

function closeMenu() {
  open.value = false;
  activeIndex.value = -1;
}

function toggleMenu() {
  if (open.value) closeMenu();
  else void openMenu();
}

function selectOption(opt: AppSelectOption<T>) {
  if (opt.disabled) return;
  model.value = opt.value;
  closeMenu();
  triggerRef.value?.focus();
}

function moveActive(delta: number) {
  const list = flatOptions.value;
  if (!list.length) return;
  let idx = activeIndex.value;
  for (let i = 0; i < list.length; i++) {
    idx = (idx + delta + list.length) % list.length;
    if (!list[idx].disabled) {
      activeIndex.value = idx;
      return;
    }
  }
}

function onTriggerKeydown(e: KeyboardEvent) {
  if (props.disabled) return;
  if (e.key === "ArrowDown") {
    e.preventDefault();
    if (!open.value) void openMenu();
    else moveActive(1);
  } else if (e.key === "ArrowUp") {
    e.preventDefault();
    if (!open.value) void openMenu();
    else moveActive(-1);
  } else if (e.key === "Enter" || e.key === " ") {
    e.preventDefault();
    if (!open.value) {
      void openMenu();
    } else if (activeIndex.value >= 0 && flatOptions.value[activeIndex.value]) {
      selectOption(flatOptions.value[activeIndex.value]);
    } else {
      closeMenu();
    }
  } else if (e.key === "Escape" && open.value) {
    e.preventDefault();
    e.stopPropagation();
    closeMenu();
  }
}

function onDocPointerDown(e: PointerEvent) {
  if (!open.value) return;
  const target = e.target as Node | null;
  if (!target) return;
  if (triggerRef.value?.contains(target) || menuRef.value?.contains(target)) return;
  closeMenu();
}

function onViewportChange(e: Event) {
  if (!open.value) return;
  if (e.type === "scroll" && menuRef.value && e.target instanceof Node && menuRef.value.contains(e.target)) {
    return;
  }
  updatePosition();
}

function onDocKeydown(e: KeyboardEvent) {
  if (e.key === "Escape" && open.value) {
    e.stopPropagation();
    closeMenu();
    triggerRef.value?.focus();
  }
}

watch(
  () => props.disabled,
  (isDisabled) => {
    if (isDisabled && open.value) closeMenu();
  }
);

onMounted(() => {
  document.addEventListener("pointerdown", onDocPointerDown);
  document.addEventListener("keydown", onDocKeydown, true);
  window.addEventListener("resize", onViewportChange);
  window.addEventListener("scroll", onViewportChange, true);
});

onUnmounted(() => {
  document.removeEventListener("pointerdown", onDocPointerDown);
  document.removeEventListener("keydown", onDocKeydown, true);
  window.removeEventListener("resize", onViewportChange);
  window.removeEventListener("scroll", onViewportChange, true);
});
</script>

<template>
  <div class="cd-select-wrap" :class="{ 'is-full': fullWidth }">
    <button
      ref="triggerRef"
      type="button"
      class="cd-select-trigger"
      :data-size="size"
      :data-open="open"
      :disabled="disabled"
      :title="title || selectedOption?.label || placeholder"
      :aria-label="ariaLabel || undefined"
      :aria-labelledby="ariaLabelledby || undefined"
      aria-haspopup="listbox"
      :aria-expanded="open"
      @click="toggleMenu"
      @keydown="onTriggerKeydown"
    >
      <span class="cd-select-label truncate">
        <span
          v-if="selectedOption?.dotRisk"
          class="cd-risk-dot"
          :data-risk="selectedOption.dotRisk"
          aria-hidden="true"
        />
        <span class="truncate">{{ selectedOption?.label ?? placeholder }}</span>
      </span>
      <Icon
        name="chevron-down"
        :size="13"
        class="cd-pill-chevron shrink-0"
        :class="{ 'is-open': open }"
      />
    </button>

    <Teleport to="body">
      <Transition name="cd-pop">
        <div
          v-if="open"
          ref="menuRef"
          class="cd-popover-menu cd-select-popover"
          role="listbox"
          :style="menuStyle"
          :aria-label="ariaLabel || undefined"
        >
          <template v-for="(group, gIdx) in normalizedGroups" :key="group.label || gIdx">
            <div v-if="group.label" class="cd-select-group-label">{{ group.label }}</div>
            <button
              v-for="opt in group.options"
              :key="String(opt.value)"
              type="button"
              role="option"
              class="cd-select-option"
              :disabled="opt.disabled"
              :aria-selected="opt.value === model"
              :data-highlighted="flatOptions[activeIndex]?.value === opt.value"
              @mouseenter="activeIndex = flatOptions.findIndex((o) => o.value === opt.value)"
              @click="selectOption(opt)"
            >
              <span class="cd-select-option-text truncate">
                <span
                  v-if="opt.dotRisk"
                  class="cd-risk-dot"
                  :data-risk="opt.dotRisk"
                  aria-hidden="true"
                />
                <span class="truncate">{{ opt.label }}</span>
              </span>
              <Icon v-if="opt.value === model" name="check" :size="13" class="cd-select-check shrink-0" />
            </button>
          </template>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>
