<script lang="ts">
export const THIS_PC_VALUE = "__this_pc__";
</script>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { formatBytes } from "../format";
import { containsPath, normalizePath } from "../scanInsights";
import { openPathMenu } from "../uiFeedback";
import Icon from "./Icon.vue";
import type { QuickFolderItem, VolumeInfo } from "../types";

const THIS_PC_KEY = THIS_PC_VALUE;

const props = defineProps<{
  drive: string;
  volumes?: VolumeInfo[];
  quickFolders?: QuickFolderItem[];
  locale: "zh" | "en";
  disabled?: boolean;
  placeholder?: string;
  ariaLabel?: string;
  allowThisPc?: boolean;
  hideThisPcRoot?: boolean;
  showFreeSpace?: boolean;
  overrideDisplay?: string;
}>();

const model = defineModel<string>({ required: true });
const t = (zh: string, en: string) => (props.locale === "zh" ? zh : en);

const isThisPc = computed(() => Boolean(props.allowThisPc) && !props.overrideDisplay && model.value === THIS_PC_KEY);
const displayInput = computed({
  get: () => {
    if (props.overrideDisplay) return props.overrideDisplay;
    return isThisPc.value ? t("此电脑", "This PC") : model.value;
  },
  set: (value: string) => {
    const trimmed = value.trim();
    if (props.allowThisPc && (trimmed === "此电脑" || trimmed.toLowerCase() === "this pc")) {
      model.value = THIS_PC_KEY;
    } else {
      model.value = value;
    }
  },
});

const rootRef = ref<HTMLElement | null>(null);
const open = ref(false);
const expanded = ref<Set<string>>(new Set([THIS_PC_KEY]));
const loadingSet = ref<Set<string>>(new Set());
const childrenCache = ref<Record<string, string[]>>({});
const errorCache = ref<Record<string, boolean>>({});

interface FlatTreeNode {
  path: string;
  key: string;
  name: string;
  kind: "pc" | "drive" | "folder";
  depth: number;
  isExpanded: boolean;
  isLoading: boolean;
  isLeaf: boolean;
  isSelected: boolean;
}

const availableVolumes = computed<Array<{ root: string; label: string; freeBytes: number | null }>>(() => {
  if (props.volumes?.length) {
    return props.volumes.map((v) => ({
      root: v.root.endsWith("\\") ? v.root : `${v.root}\\`,
      label: v.label || "",
      freeBytes: Number.isFinite(v.free_bytes) ? v.free_bytes : null,
    }));
  }
  if (!props.drive) return [];
  const fallback = props.drive.endsWith("\\") ? props.drive : `${props.drive}\\`;
  return [{ root: fallback, label: "", freeBytes: null }];
});

function keyOf(p: string): string {
  return normalizePath(p);
}

function formatDriveName(root: string, label: string, freeBytes: number | null): string {
  const letter = root.replace(/[\\/]+$/, "");
  const base = label ? `${label} (${letter})` : `${t("本地磁盘", "Local Disk")} (${letter})`;
  if (props.showFreeSpace && freeBytes !== null) {
    return `${base} · ${formatBytes(freeBytes)} ${t("可用", "free")}`;
  }
  return base;
}

function displayName(p: string): string {
  const cleaned = p.trim().replace(/[\\/]+$/, "");
  if (cleaned.length === 2 && cleaned[1] === ":") return `${cleaned}\\`;
  const idx = Math.max(cleaned.lastIndexOf("\\"), cleaned.lastIndexOf("/"));
  return idx >= 0 ? cleaned.slice(idx + 1) : cleaned;
}

async function fetchChildren(dirPath: string): Promise<string[]> {
  const k = keyOf(dirPath);
  if (k in childrenCache.value) return childrenCache.value[k];
  if (loadingSet.value.has(k)) return [];
  const nextLoad = new Set(loadingSet.value);
  nextLoad.add(k);
  loadingSet.value = nextLoad;
  try {
    const list = await invoke<string[]>("list_scan_subdirectories", {
      root: dirPath.trim(),
    });
    childrenCache.value = { ...childrenCache.value, [k]: list };
    return list;
  } catch {
    childrenCache.value = { ...childrenCache.value, [k]: [] };
    errorCache.value = { ...errorCache.value, [k]: true };
    return [];
  } finally {
    const done = new Set(loadingSet.value);
    done.delete(k);
    loadingSet.value = done;
  }
}

function setExpandedKey(k: string, isExp: boolean) {
  const next = new Set(expanded.value);
  if (isExp) next.add(k);
  else next.delete(k);
  expanded.value = next;
}

async function expandPath(dirPath: string) {
  const k = keyOf(dirPath);
  if (!expanded.value.has(k)) {
    setExpandedKey(k, true);
  }
  await fetchChildren(dirPath);
}

async function toggleExpandNode(node: FlatTreeNode) {
  if (node.kind === "pc") {
    setExpandedKey(THIS_PC_KEY, !expanded.value.has(THIS_PC_KEY));
    return;
  }
  if (node.isLeaf) return;
  if (expanded.value.has(node.key)) {
    setExpandedKey(node.key, false);
  } else {
    await expandPath(node.path);
  }
}

async function ensureAncestorsExpanded(targetPath: string) {
  if (!expanded.value.has(THIS_PC_KEY)) {
    setExpandedKey(THIS_PC_KEY, true);
  }
  const clean = targetPath.trim();
  if (!clean || clean === THIS_PC_KEY) return;
  const matchedVol =
    availableVolumes.value.find((v) => containsPath(v.root, clean)) ??
    availableVolumes.value.find((v) => keyOf(v.root) === keyOf(props.drive)) ??
    availableVolumes.value[0];
  if (!matchedVol) return;

  await expandPath(matchedVol.root);
  if (!containsPath(matchedVol.root, clean)) return;
  const parts = clean.replace(/[\\/]+$/, "").split(/[\\/]/).filter(Boolean);
  if (parts.length <= 1) return;
  let acc = `${parts[0]}\\`;
  for (let i = 1; i < parts.length; i++) {
    acc = i === 1 ? `${parts[0]}\\${parts[i]}` : `${acc}\\${parts[i]}`;
    if (i < parts.length - 1) {
      await expandPath(acc);
    }
  }
}

async function openDropdown() {
  if (props.disabled) return;
  open.value = true;
  await ensureAncestorsExpanded(model.value || (props.allowThisPc ? THIS_PC_KEY : props.drive));
}

function toggleDropdown() {
  if (props.disabled) return;
  if (open.value) open.value = false;
  else void openDropdown();
}

function selectFolder(path: string) {
  model.value = path;
  open.value = false;
}

function onLabelClick(node: FlatTreeNode) {
  if (node.kind === "pc") {
    if (props.allowThisPc) selectFolder(THIS_PC_KEY);
    else void toggleExpandNode(node);
    return;
  }
  selectFolder(node.path);
}

const shortcutChips = computed(() =>
  (props.quickFolders ?? []).filter((f) =>
    availableVolumes.value.some((v) => containsPath(v.root, f.path))
  )
);

const flatNodes = computed<FlatTreeNode[]>(() => {
  const result: FlatTreeNode[] = [];
  const selectedKey = keyOf(model.value);
  const showPc = !props.hideThisPcRoot;
  const pcExpanded = !showPc || expanded.value.has(THIS_PC_KEY);

  if (showPc) {
    result.push({
      path: "",
      key: THIS_PC_KEY,
      name: t("此电脑", "This PC"),
      kind: "pc",
      depth: 0,
      isExpanded: pcExpanded,
      isLoading: false,
      isLeaf: availableVolumes.value.length === 0,
      isSelected: isThisPc.value,
    });
  }

  if (!pcExpanded) return result;

  const visited = new Set<string>();
  function visit(dirPath: string, depth: number, kind: "drive" | "folder", customName?: string) {
    const k = keyOf(dirPath);
    if (visited.has(k)) return;
    visited.add(k);
    const isExp = expanded.value.has(k);
    const isLoad = loadingSet.value.has(k);
    const cached = childrenCache.value[k];
    const isLeaf = cached !== undefined && cached.length === 0;
    result.push({
      path: dirPath,
      key: k,
      name: customName ?? displayName(dirPath),
      kind,
      depth,
      isExpanded: isExp,
      isLoading: isLoad,
      isLeaf,
      isSelected: !props.overrideDisplay && selectedKey === k,
    });
    if (isExp && cached?.length) {
      for (const child of cached) {
        visit(child, depth + 1, "folder");
      }
    }
  }

  const driveDepth = showPc ? 1 : 0;
  for (const vol of availableVolumes.value) {
    visit(vol.root, driveDepth, "drive", formatDriveName(vol.root, vol.label, vol.freeBytes));
  }
  return result;
});

watch(
  () => props.drive,
  () => {
    open.value = false;
  }
);

function onDocPointerDown(e: PointerEvent) {
  if (!open.value) return;
  const target = e.target as Node | null;
  if (rootRef.value && target && !rootRef.value.contains(target)) {
    open.value = false;
  }
}

function onDocKeydown(e: KeyboardEvent) {
  if (e.key === "Escape" && open.value) {
    open.value = false;
  }
}

onMounted(() => {
  document.addEventListener("pointerdown", onDocPointerDown);
  document.addEventListener("keydown", onDocKeydown);
});

onUnmounted(() => {
  document.removeEventListener("pointerdown", onDocPointerDown);
  document.removeEventListener("keydown", onDocKeydown);
});
</script>

<template>
  <div ref="rootRef" class="cd-folder-picker" :data-open="open" :data-disabled="disabled">
    <div class="cd-folder-picker-box">
      <Icon :name="isThisPc ? 'monitor' : 'folder'" :size="14" class="cd-folder-picker-icon" />
      <input
        v-model="displayInput"
        class="cd-folder-picker-input"
        :class="{ 'cd-code': !isThisPc && !overrideDisplay }"
        :placeholder="placeholder ?? (allowThisPc ? t('此电脑', 'This PC') : drive)"
        :disabled="disabled"
        :aria-label="ariaLabel || t('扫描目录', 'Scan folder')"
        aria-haspopup="tree"
        :aria-expanded="open"
        @focus="openDropdown"
        @keydown="$event.key === 'Enter' && (open = false)"
      />
      <button
        type="button"
        class="cd-folder-picker-toggle"
        :disabled="disabled"
        :aria-label="t('展开目录树', 'Toggle folder tree')"
        :title="t('选择目录', 'Browse folders')"
        @click="toggleDropdown"
      >
        <Icon name="chevron-down" :size="14" class="cd-pill-chevron" :class="{ 'is-open': open }" />
      </button>
    </div>

    <div
      v-if="open"
      class="cd-popover-menu cd-folder-popover"
        role="tree"
        :aria-label="t('目录树选择', 'Folder tree')"
      >
        <div v-if="shortcutChips.length" class="cd-folder-quick-bar">
          <button
            v-for="item in shortcutChips"
            :key="item.id"
            type="button"
            class="cd-folder-quick-chip"
            :data-active="keyOf(model) === keyOf(item.path)"
            :title="item.path"
            @click="selectFolder(item.path)"
          >
            {{ locale === "zh" ? item.label_zh : item.label_en }}
          </button>
        </div>

        <div class="cd-folder-tree-scroll">
          <div
            v-for="node in flatNodes"
            :key="node.key"
            role="treeitem"
            :aria-expanded="node.isLeaf ? undefined : node.isExpanded"
            :aria-selected="node.kind === 'pc' && !allowThisPc ? undefined : node.isSelected"
            class="cd-folder-tree-row"
            :data-kind="node.kind"
            :data-selected="node.isSelected"
            :style="{ paddingLeft: `${8 + node.depth * 16}px` }"
            @contextmenu="node.path && openPathMenu($event, node.path)"
          >
            <button
              type="button"
              class="cd-folder-tree-caret"
              :class="{ 'is-leaf': node.isLeaf }"
              :disabled="node.isLeaf"
              :aria-label="node.isExpanded ? t('折叠', 'Collapse') : t('展开', 'Expand')"
              @click="$event.stopPropagation(); toggleExpandNode(node)"
            >
              <span v-if="node.isLoading" class="cd-spinner cd-spinner-xs" aria-hidden="true" />
              <Icon
                v-else-if="!node.isLeaf"
                :name="node.isExpanded ? 'chevron-down' : 'chevron-right'"
                :size="12"
              />
            </button>
            <button
              type="button"
              class="cd-folder-tree-label"
              :title="node.path || node.name"
              @click="onLabelClick(node)"
              @dblclick="$event.stopPropagation(); toggleExpandNode(node)"
            >
              <Icon
                :name="node.kind === 'pc' ? 'monitor' : node.kind === 'drive' ? 'disk' : 'folder'"
                :size="13"
              />
              <span class="truncate">{{ node.name }}</span>
              <Icon v-if="node.isSelected" name="check" :size="12" class="cd-folder-tree-check" />
            </button>
          </div>
        </div>
      </div>
  </div>
</template>
