#!/usr/bin/env node
// 打包前检查：vendor/pdfium/win-x64/pdfium.dll 必须存在，否则安装包无法打印。
// 由 tauri.windows.conf.json 的 beforeBundleCommand 调用（只在 tauri build 打包时运行）。
import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const dll = join(root, "vendor", "pdfium", "win-x64", "pdfium.dll");
if (!existsSync(dll)) {
  console.error(`错误：找不到 ${dll}\n没有 PDFium 的安装包无法打印。请先运行 pnpm fetch:pdfium，再重新打包。`);
  process.exit(1);
}
