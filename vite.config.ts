import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

export default defineConfig({
  plugins: [vue()],
  // The desktop UI uses script setup exclusively.
  define: {
    __VUE_OPTIONS_API__: false,
    __VUE_PROD_DEVTOOLS__: false,
    __VUE_PROD_HYDRATION_MISMATCH_DETAILS__: false,
  },
  esbuild: {
    legalComments: "none",
  },
  clearScreen: false,
  server: {
    port: 14777,
    strictPort: true,
    watch: {
      ignored: [
        "**/target/**",
        "**/src-tauri/**",
        "**/crates/**",
        "**/rules/**",
        "**/.git/**",
      ],
    },
  },
  build: {
    target: "esnext",
    minify: "esbuild",
    modulePreload: false,
    rollupOptions: {
      output: {
        onlyExplicitManualChunks: true,
        manualChunks(id) {
          // Keep secondary desktop tools in one lazy chunk outside the initial cleanup screen.
          if (
            id.includes("plugin-vue:export-helper") ||
            id.endsWith("oneDriveRelease.ts") ||
            id.endsWith("checkedCleanup.ts") ||
            /\/(ApprovalDrawer|RightDrawer|VolumeSpaceSummary|OrphansImPanel|SystemPanel|HardwarePanel|RelocatePanel|VaultRecyclePanel|SettingsWorkspace|MaintenanceSettings|AppUninstallPanel|FolderTreePicker|DatePicker|InlineCleanPanel|DiskAnalysis|TreeMapCanvas|DuplicatesPanel|AndroidStoragePanel|AndroidCompareModal|AndroidBackups|LocalPreview|ScanPulseCard|VhdxCompactPanel|SpecialCleanupPanel|SpecialCleanupDialog|AiCleanupReview)\.vue/.test(
              id
            )
          ) {
            return "workspace-tools";
          }
        },
      },
    },
  },
});
