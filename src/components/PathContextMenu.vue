<script setup lang="ts">
import { computed, onMounted, onUnmounted } from "vue";
import Icon from "./Icon.vue";
import { closePathMenu, copyPath, pathMenu, revealInExplorer } from "../uiFeedback";

const props = defineProps<{
  locale: "zh" | "en";
  inDialog?: boolean;
}>();

const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);
const visible = computed(
  () => pathMenu.value !== null && Boolean(pathMenu.value.inDialog) === Boolean(props.inDialog)
);

function onKeydown(e: KeyboardEvent) {
  if (e.key === "Escape" && visible.value) {
    e.stopPropagation();
    closePathMenu();
  }
}

function onDismiss() {
  if (visible.value) closePathMenu();
}

onMounted(() => {
  window.addEventListener("keydown", onKeydown, true);
  window.addEventListener("blur", onDismiss);
  window.addEventListener("resize", onDismiss);
});

onUnmounted(() => {
  window.removeEventListener("keydown", onKeydown, true);
  window.removeEventListener("blur", onDismiss);
  window.removeEventListener("resize", onDismiss);
});

async function handleOpenPrimary() {
  const m = pathMenu.value;
  if (!m) return;
  closePathMenu();
  await revealInExplorer(m.path, props.locale, m.selectDir);
}

async function handleOpenSecondary() {
  const m = pathMenu.value;
  if (!m?.secondaryPath) return;
  closePathMenu();
  await revealInExplorer(m.secondaryPath, props.locale);
}

async function handleCopy() {
  const m = pathMenu.value;
  if (!m) return;
  closePathMenu();
  await copyPath(m.path, props.locale);
}

async function handleExtra(run: () => void | Promise<void>) {
  closePathMenu();
  await run();
}
</script>

<template>
  <Teleport v-if="!inDialog" to="body">
    <div
      v-if="visible && pathMenu"
      class="cd-process-menu-layer cd-context-layer"
      @click.self="closePathMenu"
      @contextmenu.prevent="closePathMenu"
    >
      <div
        class="cd-menu-panel cd-context-menu"
        role="menu"
        :style="{ left: pathMenu.x + 'px', top: pathMenu.y + 'px' }"
      >
        <button type="button" role="menuitem" class="cd-nav-item" @click="handleOpenPrimary">
          <Icon name="folder" :size="14" />
          <span>{{ t("文件位置", "File location") }}</span>
        </button>
        <button
          v-if="pathMenu.secondaryPath"
          type="button"
          role="menuitem"
          class="cd-nav-item"
          @click="handleOpenSecondary"
        >
          <Icon name="link" :size="14" />
          <span>
            {{
              locale === "zh"
                ? (pathMenu.secondaryLabelZh ?? "目标位置")
                : (pathMenu.secondaryLabelEn ?? "Target location")
            }}
          </span>
        </button>
        <button
          v-for="act in pathMenu.extra ?? []"
          :key="act.id"
          type="button"
          role="menuitem"
          class="cd-nav-item"
          @click="handleExtra(act.run)"
        >
          <Icon :name="act.icon" :size="14" />
          <span>{{ locale === "zh" ? act.labelZh : act.labelEn }}</span>
        </button>
        <div class="cd-context-sep" aria-hidden="true" />
        <button type="button" role="menuitem" class="cd-nav-item" @click="handleCopy">
          <Icon name="copy" :size="14" />
          <span>{{ t("复制路径", "Copy path") }}</span>
        </button>
      </div>
    </div>
  </Teleport>
  <div
    v-else-if="visible && pathMenu"
    class="cd-process-menu-layer cd-context-layer"
    @click.self="closePathMenu"
    @contextmenu.prevent="closePathMenu"
  >
    <div
      class="cd-menu-panel cd-context-menu"
      role="menu"
      :style="{ left: pathMenu.x + 'px', top: pathMenu.y + 'px' }"
    >
      <button type="button" role="menuitem" class="cd-nav-item" @click="handleOpenPrimary">
        <Icon name="folder" :size="14" />
        <span>{{ t("文件位置", "File location") }}</span>
      </button>
      <div class="cd-context-sep" aria-hidden="true" />
      <button type="button" role="menuitem" class="cd-nav-item" @click="handleCopy">
        <Icon name="copy" :size="14" />
        <span>{{ t("复制路径", "Copy path") }}</span>
      </button>
    </div>
  </div>
</template>
