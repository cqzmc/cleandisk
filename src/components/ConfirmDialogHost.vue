<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import Icon, { type IconName } from "./Icon.vue";
import { confirmState, resolveConfirm } from "../uiFeedback";

const props = defineProps<{
  locale: "zh" | "en";
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const dialogEl = ref<HTMLDialogElement | null>(null);
const cancelBtn = ref<HTMLButtonElement | null>(null);
const confirmBtn = ref<HTMLButtonElement | null>(null);

const iconName = computed<IconName>(() => {
  const cur = confirmState.value;
  if (!cur) return "info";
  if (cur.icon) return cur.icon;
  if (cur.tone === "danger" || cur.tone === "warn") return "alert";
  return "shield";
});

const confirmButtonClass = computed(() =>
  confirmState.value?.tone === "danger" ? "cd-button cd-button-danger" : "cd-button cd-button-primary"
);

function onBackdropClick(e: MouseEvent) {
  if (e.target === dialogEl.value) {
    resolveConfirm(false);
  }
}

function onCancel() {
  resolveConfirm(false);
}

watch(
  () => confirmState.value?.id,
  async (id) => {
    const el = dialogEl.value;
    if (id) {
      await nextTick();
      const target = dialogEl.value;
      if (target && !target.open) {
        target.showModal();
      }
      await nextTick();
      if (confirmState.value?.tone === "danger" || confirmState.value?.tone === "warn") {
        cancelBtn.value?.focus();
      } else {
        confirmBtn.value?.focus();
      }
    } else if (el?.open) {
      el.close();
    }
  }
);
</script>

<template>
  <dialog
    ref="dialogEl"
    class="cd-dialog cd-confirm-dialog"
    :data-tone="confirmState?.tone ?? 'primary'"
    aria-labelledby="cd-confirm-title"
    aria-describedby="cd-confirm-message"
    @cancel="$event.preventDefault(); onCancel()"
    @click="onBackdropClick"
  >
    <div v-if="confirmState" class="cd-confirm-card">
      <div class="cd-confirm-header">
        <span class="cd-confirm-badge" :data-tone="confirmState.tone ?? 'primary'" aria-hidden="true">
          <Icon :name="iconName" :size="16" />
        </span>
        <h2 id="cd-confirm-title" class="cd-confirm-title">{{ confirmState.title }}</h2>
        <button
          type="button"
          class="cd-button cd-button-quiet cd-button-icon cd-confirm-close"
          :aria-label="t('关闭', 'Close')"
          @click="resolveConfirm(false)"
        >
          <Icon name="x" :size="15" />
        </button>
      </div>

      <div class="cd-confirm-body">
        <p id="cd-confirm-message" class="cd-confirm-message">{{ confirmState.message }}</p>

        <div v-if="confirmState.detail" class="cd-confirm-detail cd-code" :title="confirmState.detail">
          {{ confirmState.detail }}
        </div>

        <div
          v-if="confirmState.warning"
          class="cd-confirm-warning"
          :data-tone="confirmState.tone === 'danger' ? 'danger' : 'warn'"
          role="note"
        >
          <Icon name="alert" :size="14" />
          <span>{{ confirmState.warning }}</span>
        </div>
      </div>

      <div class="cd-confirm-footer">
        <button
          ref="cancelBtn"
          type="button"
          class="cd-button cd-button-outline"
          @click="resolveConfirm(false)"
        >
          {{ confirmState.cancelText ?? t("取消", "Cancel") }}
        </button>
        <button
          ref="confirmBtn"
          type="button"
          :class="confirmButtonClass"
          @click="resolveConfirm(true)"
        >
          {{ confirmState.confirmText ?? t("确认", "Confirm") }}
        </button>
      </div>
    </div>
  </dialog>
</template>
