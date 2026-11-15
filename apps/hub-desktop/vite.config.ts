import { defineConfig } from "vite";

// Tauri expects a fixed dev port and serves the built `dist/` in release.
export default defineConfig({
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  build: {
    outDir: "dist",
    target: "es2022",
    sourcemap: false,
    // Two trusted Hub pages: the launcher window and the portal popup.
    rollupOptions: { input: { main: "index.html", portal: "portal.html" } },
  },
});
