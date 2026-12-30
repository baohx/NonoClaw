import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  optimizeDeps: { esbuildOptions: { target: "es2022" } },
  server: {
    proxy: {
      "/api/auth": {
        target: "http://127.0.0.1:8765",
        changeOrigin: false,
      },
      "/ws": {
        target: "ws://127.0.0.1:8765",
        changeOrigin: false,
        ws: true,
      },
    },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    // Mermaid and ECharts are intentionally lazy-loaded optional renderers.
    // Their standalone chunks are large by design and are excluded from the
    // initial application shell.
    chunkSizeWarningLimit: 1200,
    target: "es2022",
    rollupOptions: {
      output: {
        manualChunks: {
          react: ["react", "react-dom"],
          math: ["rehype-katex"],
          highlight: ["rehype-highlight"],
          markdown: ["react-markdown", "remark-gfm", "remark-math"],
          mermaid: ["mermaid"],
          echarts: ["echarts"],
        },
      },
    },
  },
});
