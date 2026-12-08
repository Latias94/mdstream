import { defineConfig } from "vite";

export default defineConfig({
  optimizeDeps: { exclude: ["@mdstream/core"] },
  build: { assetsInlineLimit: 0 },
});
