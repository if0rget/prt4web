import { defineConfig } from "tsup";

export default defineConfig([
  {
    entry: ["src/index.ts"],
    format: ["esm", "cjs"],
    dts: true,
    target: "es2020",
    clean: true,
  },
  {
    entry: { index: "src/index.ts" },
    format: ["iife"],
    globalName: "prt4web",
    target: "es2020",
    minify: true,
  },
]);
