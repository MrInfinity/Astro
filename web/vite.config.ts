import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// `npm run dev` proxies the API to a locally running `astrod` (default port 7600).
const target = "http://127.0.0.1:7600";

export default defineConfig({
  plugins: [react()],
  server: {
    host: true,
    proxy: {
      "/api/v1/events": { target, ws: true },
      "/api": { target },
    },
  },
  build: { outDir: "dist", sourcemap: true },
});
