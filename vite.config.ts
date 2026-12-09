import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";
import tailwindcss from "@tailwindcss/vite";

export default defineConfig({
  plugins: [vue(), tailwindcss()],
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
  },
});
