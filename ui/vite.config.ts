import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

export default defineConfig({
  plugins: [svelte()],
  clearScreen: false,
  // design/ui-kit (one source of truth for tokens, components, icons) lives outside this folder.
  server: { port: 1420, strictPort: true, fs: { allow: [".."] } },
  build: { target: "es2022" },
  define: { __APP_VERSION__: JSON.stringify(process.env.npm_package_version) },
});
