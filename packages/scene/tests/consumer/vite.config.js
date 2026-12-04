import { defineConfig } from "vite";

// Keep wasm-bindgen's import.meta.url beside its .wasm file.
export default defineConfig({
  optimizeDeps: {
    exclude: ["@semio-ai/arora-scene"],
    include: ["react", "react/jsx-runtime", "react-dom/client"],
  },
});
