<script setup lang="ts">
import { onMounted, onUnmounted, useId } from "vue";
import Icon from "./Icon.vue";

const props = withDefaults(
  defineProps<{
    open: boolean;
    title: string;
    subtitle?: string;
    locale: "zh" | "en";
    width?: string;
    closable?: boolean;
  }>(),
  {
    subtitle: "",
    width: "var(--cd-drawer-width, min(460px, 94vw))",
    closable: true,
  }
);

const emit = defineEmits<{ close: [] }>();
const titleId = useId();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

function requestClose() {
  if (!props.closable) return;
  emit("close");
}

function onKeydown(e: KeyboardEvent) {
  if (!props.open || !props.closable) return;
  if (e.key === "Escape") {
    // Let top-layer native confirm dialogs handle Escape first.
    if (document.querySelector("dialog[open]")) return;
    e.stopPropagation();
    emit("close");
  }
}

onMounted(() => {
  window.addEventListener("keydown", onKeydown);
});

onUnmounted(() => {
  window.removeEventListener("keydown", onKeydown);
});
</script>

<template>
  <Teleport to="body">
    <Transition name="cd-drawer">
      <div
        v-if="open"
        class="cd-drawer-backdrop"
        role="presentation"
        @click.self="requestClose"
      >
        <aside
          class="cd-drawer-panel"
          role="dialog"
          aria-modal="true"
          :aria-labelledby="titleId"
          :style="{ width }"
        >
          <header class="cd-approval-header cd-drawer-head">
            <div class="min-w-0 flex-1">
              <h2 :id="titleId" class="truncate">{{ title }}</h2>
              <p v-if="subtitle" class="truncate">{{ subtitle }}</p>
            </div>
            <div class="flex items-center gap-1 shrink-0">
              <slot name="header-extra" />
              <button
                type="button"
                class="cd-button cd-button-quiet cd-button-icon"
                :aria-label="t('关闭', 'Close')"
                :title="t('关闭', 'Close')"
                :disabled="!closable"
                @click="requestClose"
              >
                <Icon name="x" :size="16" />
              </button>
            </div>
          </header>

          <div class="cd-content-stack cd-approval-body cd-drawer-body">
            <slot />
          </div>

          <footer v-if="$slots.footer" class="cd-control-row cd-approval-footer">
            <slot name="footer" />
          </footer>
        </aside>
      </div>
    </Transition>
  </Teleport>
</template>
