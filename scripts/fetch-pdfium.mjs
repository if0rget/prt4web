#!/usr/bin/env node
// 按 scripts/pdfium.lock.json 下载并校验 PDFium 预编译包（bblanchon/pdfium-binaries），
// 解出 vendor/pdfium/<平台>/pdfium.dll 与许可文件。已经取过且版本一致时什么都不做。
// 用法：node scripts/fetch-pdfium.mjs [平台，默认 win-x64]
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import {
  existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync, cpSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const platform = process.argv[2] ?? "win-x64";
const lock = JSON.parse(readFileSync(join(root, "scripts", "pdfium.lock.json"), "utf8"));
const asset = lock.assets?.[platform];
if (!asset?.url || !/^[0-9a-f]{64}$/.test(asset.sha256 ?? "")) {
  console.error(`pdfium.lock.json 里没有可用的 ${platform} 条目（需要 url 和 64 位小写 sha256）`);
  process.exit(2);
}

const base = join(root, "vendor", "pdfium");
const dest = join(base, platform);
const stamp = join(dest, "ARCHIVE.sha256");
const dll = join(dest, "pdfium.dll");
const tmpName = `.tmp-${process.pid}`;
const archiveName = `${tmpName}.tgz`;
const extractName = `${tmpName}-x`;

if (existsSync(dll) && existsSync(stamp) && readFileSync(stamp, "utf8").trim() === asset.sha256) {
  console.log(`PDFium ${lock.version} (${platform}) 已存在，跳过`);
  process.exit(0);
}

mkdirSync(base, { recursive: true });
const cleanup = () => {
  rmSync(join(base, archiveName), { force: true });
  rmSync(join(base, extractName), { recursive: true, force: true });
};

try {
  console.log(`下载 ${asset.url}`);
  const res = await fetch(asset.url, { redirect: "follow" });
  if (!res.ok) throw new Error(`下载失败：HTTP ${res.status}`);
  const data = Buffer.from(await res.arrayBuffer());
  const actual = createHash("sha256").update(data).digest("hex");
  if (actual !== asset.sha256) {
    throw new Error(`SHA-256 不符：期望 ${asset.sha256}，实际 ${actual}。已删除下载物。`);
  }
  writeFileSync(join(base, archiveName), data);

  // 用系统 tar（Windows 10+ 自带 bsdtar，Linux/macOS 自带），参数数组、不经 shell。
  // 在 vendor/pdfium 下用相对路径调用，避免 Windows 盘符冒号被 GNU tar 当成远程主机。
  mkdirSync(join(base, extractName));
  const tar = process.platform === "win32"
    ? join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe")
    : "tar";
  const r = spawnSync(
    tar,
    ["-xzf", archiveName, "-C", extractName, "bin/pdfium.dll", "LICENSE", "VERSION", "licenses"],
    { cwd: base, stdio: "inherit" },
  );
  if (r.status !== 0) throw new Error(`解压失败（tar 退出码 ${r.status ?? r.error}）`);
  const out = join(base, extractName);
  if (!existsSync(join(out, "bin", "pdfium.dll"))) throw new Error("压缩包里没有 bin/pdfium.dll");

  rmSync(dest, { recursive: true, force: true });
  mkdirSync(dest, { recursive: true });
  renameSync(join(out, "bin", "pdfium.dll"), dll);
  renameSync(join(out, "LICENSE"), join(dest, "LICENSE"));
  renameSync(join(out, "VERSION"), join(dest, "VERSION"));
  cpSync(join(out, "licenses"), join(dest, "licenses"), { recursive: true });
  writeFileSync(stamp, asset.sha256 + "\n");
  console.log(`PDFium ${lock.version} (${platform}) 已就绪：${dll}`);
} catch (e) {
  console.error(String(e.message ?? e));
  process.exitCode = 1;
} finally {
  cleanup();
}
