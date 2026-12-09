<script setup lang="ts">
import Icon from "./Icon.vue";
import { dismissToast, pauseToast, resumeToast, toasts } from "../uiFeedback";

const props = defineProps<{ locale: "zh" | "en" }>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
</script>

<template>
  <Teleport to="body">
    <div class="cd-toast-stack" aria-live="polite" aria-atomic="false">
      <TransitionGroup name="cd-toast">
        <div
          v-for="item in toasts"
          :key="item.id"
          class="cd-toast-item"
          :data-kind="item.kind"
          :role="item.kind === 'error' ? 'alert' : 'status'"
          @mouseenter="pauseToast(item.id)"
          @mouseleave="resumeToast(item.id, item.kind === 'error' ? 3000 : 1800)"
        >
          <span class="cd-toast-icon" aria-hidden="true">
            <Icon
              :name="item.kind === 'ok' ? 'check' : item.kind === 'error' ? 'alert' : 'sparkles'"
              :size="14"
            />
          </span>
          <span class="cd-toast-text">{{ item.text }}</span>
          <button
            type="button"
            class="cd-toast-close"
            :aria-label="t('关闭提示', 'Dismiss')"
            @click="dismissToast(item.id)"
          >
            <Icon name="x" :size="13" />
          </button>
        </div>
      </TransitionGroup>
    </div>
  </Teleport>
</template>
