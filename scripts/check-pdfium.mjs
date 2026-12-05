#!/usr/bin/env node
// 打包前检查：vendor/pdfium/win-x64/pdfium.dll 必须存在，且与 fetch-pdfium.mjs 记录的哈希一致，
// 否则安装包无法打印，或会带上被替换过的 DLL。
// 由 tauri.windows.conf.json 的 beforeBundleCommand 调用（只在 tauri build 打包时运行）。
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const dir = process.env.PRT4WEB_PDFIUM_VENDOR_DIR ?? join(root, "vendor", "pdfium", "win-x64");
const dll = join(dir, "pdfium.dll");
const stamp = join(dir, "ARCHIVE.sha256");
const fail = (msg) => {
  console.error(`错误：${msg}`);
  process.exit(1);
};
if (!existsSync(dll)) fail(`找不到 ${dll}\n没有 PDFium 的安装包无法打印。请先运行 pnpm fetch:pdfium，再重新打包。`);
// 戳文件第二行是 pdfium.dll 的 SHA-256（由 fetch-pdfium.mjs 写入）。
const recorded = existsSync(stamp) ? readFileSync(stamp, "utf8").trim().split(/\s+/)[1] : undefined;
const actual = createHash("sha256").update(readFileSync(dll)).digest("hex");
if (recorded !== actual) {
  fail(`${dll} 的 SHA-256 与 fetch 记录不一致（记录：${recorded ?? "无"}，实际：${actual}）。请重新运行 pnpm fetch:pdfium，再重新打包。`);
}
