// SPDX-License-Identifier: AGPL-3.0-or-later
// The web app is built into crates/aktujo-web/web/, which aktujo-web embeds into the binary. In development, `pnpm dev` serves it and passes
// /api on to a `aktujo serve` running on the usual port.
// Its source maps say what is in it (scripts/licenses.py).
import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

export default defineConfig({
  // Relative: aktujo-web writes into the page where the app is – at the top, or below a path of a server.
  base: "./",
  plugins: [svelte()],
  build: { outDir: "../crates/aktujo-web/web", emptyOutDir: true, assetsInlineLimit: 0, sourcemap: true },
  // The texts are in ../crates/aktujo-i18n/locales, shared with the terminal interface.
  server: { proxy: { "/api": "http://127.0.0.1:8071" }, fs: { allow: [".."] } },
});
