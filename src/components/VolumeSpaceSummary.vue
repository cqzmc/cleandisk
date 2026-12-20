<script setup lang="ts">
import { computed } from "vue";
import { formatBytes, formatSignedBytes } from "../format";
import type { PlanExecutionResult } from "../types";

const props = defineProps<{ result: PlanExecutionResult; locale: "zh" | "en" }>();
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const noImmediateReclaim = computed(
  () => props.result.track_mode === "recycle_bin" || props.result.track_mode === "same_volume"
);
</script>

<template>
  <div v-if="!result.dry_run && result.volume_space?.length" class="cd-inline-note flex-col items-start gap-1">
    <div class="flex flex-wrap items-center justify-between gap-2 w-full">
      <strong>{{ t("可用空间变化（观测值）", "Observed free-space change") }}</strong>
      <small v-if="noImmediateReclaim" class="cd-muted">
        {{
          result.track_mode === "recycle_bin"
            ? t("移入回收站不会立即释放空间，清空回收站后释放", "Recycle Bin frees space only when emptied")
            : t("同盘隔离不会立即释放空间，在恢复中心清空后释放", "Same-drive vault frees space only when purged")
        }}
      </small>
    </div>
    <div v-for="volume in result.volume_space" :key="volume.root" class="cd-code">
      {{ volume.root }}
      <template v-if="volume.before !== null && volume.after !== null">
        <strong
          :style="{
            color:
              volume.after > volume.before
                ? 'var(--cd-ok-ink)'
                : volume.after < volume.before
                  ? 'var(--cd-warn-ink)'
                  : 'var(--cd-ink)',
          }"
        >
          {{ formatSignedBytes(volume.after - volume.before) }}
        </strong>
        <small class="cd-muted ml-1.5">{{ formatBytes(volume.before) }} → {{ formatBytes(volume.after) }}</small>
      </template>
      <template v-else>{{ t("未测得", "Unavailable") }}</template>
    </div>
    <small class="cd-muted">
      {{ t("直接取自系统磁盘可用容量差值（可能受其他进程同时读写波动影响）", "Measured directly from OS free space (may reflect concurrent I/O)") }}
    </small>
  </div>
</template>
