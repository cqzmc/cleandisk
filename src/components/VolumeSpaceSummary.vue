<script setup lang="ts">
import { formatBytes, formatSignedBytes } from "../format";
import type { PlanExecutionResult } from "../types";

const props = defineProps<{ result: PlanExecutionResult; locale: "zh" | "en" }>();
const t = (zh: string, en: string) => props.locale === "zh" ? zh : en;
</script>

<template>
  <div v-if="!result.dry_run && result.volume_space?.length" class="cd-inline-note">
    <strong>{{ t("可用空间变化", "Free-space delta") }}</strong>
    <div v-for="volume in result.volume_space" :key="volume.root" class="cd-code">
      {{ volume.root }}
      <template v-if="volume.before !== null && volume.after !== null">
        {{ formatSignedBytes(volume.after - volume.before) }}
        <small class="cd-muted">{{ formatBytes(volume.before) }} → {{ formatBytes(volume.after) }}</small>
      </template>
      <template v-else>{{ t("未测得", "Unavailable") }}</template>
    </div>
    <small class="cd-muted">{{ t("含其他进程读写波动", "Includes concurrent I/O") }}</small>
  </div>
</template>
