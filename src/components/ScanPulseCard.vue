<script setup lang="ts">
import Icon, { type IconName } from "./Icon.vue";

defineProps<{
  title: string;
  detail?: string;
  elapsedMs?: number;
  percent?: number | null;
  icon?: IconName;
}>();
</script>

<template>
  <section class="cd-work-panel cd-work-panel-active" :aria-label="title">
    <div class="cd-work-head">
      <div class="cd-radar" aria-hidden="true">
        <span class="cd-radar-ring" />
        <span class="cd-radar-ring cd-radar-ring-delay" />
        <span class="cd-radar-core"><Icon :name="icon ?? 'search'" :size="15" class="cd-pulse-icon" /></span>
      </div>
      <div class="min-w-0 flex-1">
        <div class="cd-work-title" role="status">{{ title }}</div>
        <div v-if="detail" class="cd-work-sub cd-code truncate" :title="detail">{{ detail }}</div>
      </div>
      <span v-if="elapsedMs !== undefined" class="cd-work-timer cd-code">{{ (elapsedMs / 1000).toFixed(1) }}s</span>
    </div>
    <div class="cd-progress-track" role="progressbar" :aria-label="title" :aria-valuenow="percent ?? undefined">
      <div class="cd-progress-fill" :class="{ 'cd-progress-indeterminate': percent == null }"
        :style="percent != null ? { width: percent + '%' } : undefined" />
    </div>
    <slot />
  </section>
</template>
