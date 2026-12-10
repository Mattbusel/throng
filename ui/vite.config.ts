import { defineConfig } from "vite";

// `npm run dev` proxies the API to a `throng serve --port 7899` for UI work
// without rebuilding the exe; open http://localhost:5173/?token=<token>.
export default defineConfig({
  clearScreen: false,
  base: "./",
  build: { target: "es2022", outDir: "dist", emptyOutDir: true, chunkSizeWarningLimit: 900 },
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      "/api": "http://127.0.0.1:7899",
      "/ws": { target: "ws://127.0.0.1:7899", ws: true },
    },
  },
});
