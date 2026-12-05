#!/usr/bin/env node
// 打包前检查：vendor/pdfium/win-x64/pdfium.dll 必须存在，与 fetch-pdfium.mjs 记录的哈希一致，
// 并且来自 scripts/pdfium.lock.json 当前锁定的压缩包；否则安装包无法打印、会带上被替换过的 DLL，
// 或在锁文件升级后仍带着旧版本。
// 由 tauri.windows.conf.json 的 beforeBundleCommand 调用（只在 tauri build 打包时运行）。
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
// 固定检查打包实际使用的目录（tauri.windows.conf.json 的 resources），不提供改目录的开关。
const dir = join(root, "vendor", "pdfium", "win-x64");
const dll = join(dir, "pdfium.dll");
const stamp = join(dir, "ARCHIVE.sha256");
const fail = (msg) => {
  console.error(`错误：${msg}`);
  process.exit(1);
};
if (!existsSync(dll)) fail(`找不到 ${dll}\n没有 PDFium 的安装包无法打印。请先运行 pnpm fetch:pdfium，再重新打包。`);
// 戳文件（由 fetch-pdfium.mjs 写入）：第一行是压缩包的 SHA-256，第二行是 pdfium.dll 的 SHA-256。
const [stampArchive, recorded] = existsSync(stamp) ? readFileSync(stamp, "utf8").trim().split(/\s+/) : [];
const locked = JSON.parse(readFileSync(join(root, "scripts", "pdfium.lock.json"), "utf8")).assets?.["win-x64"]?.sha256;
if (!locked || stampArchive !== locked) {
  fail(`${dll} 不是 pdfium.lock.json 锁定的版本（记录的压缩包：${stampArchive ?? "无"}，锁定：${locked ?? "无"}）。请重新运行 pnpm fetch:pdfium，再重新打包。`);
}
const actual = createHash("sha256").update(readFileSync(dll)).digest("hex");
if (recorded !== actual) {
  fail(`${dll} 的 SHA-256 与 fetch 记录不一致（记录：${recorded ?? "无"}，实际：${actual}）。请重新运行 pnpm fetch:pdfium，再重新打包。`);
}
