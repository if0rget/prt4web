# 基础示例

单个 HTML 文件，直接引用 SDK 的 IIFE 产物（全局 `prt4web`），不需要构建工具，也不依赖任何外部资源。

包含：连接状态与 Agent 版本（未检测到 Agent 时显示下载链接）、打印机下拉框、模板任务（100×150 mm，中文、图片、二维码、Code128、外框）、HTML 任务（A4，带表格），每个任务有“预览”和“打印”按钮，并显示任务状态变化。

## 运行

1. 启动 Agent（见根目录 README 的“本地开发”）。
2. 在仓库根目录执行 `pnpm example`（先构建 SDK，再在 `http://localhost:5500` 提供仓库根目录）。
3. 打开 <http://localhost:5500/examples/basic/>。首次访问时 Agent 会弹出授权窗口，点“允许”。

## 真实出纸验证（需要 CUPS）

> 下面的步骤还没有在开发机上实际走过一遍。CI 只覆盖了后端部分：把模板渲染成 PDF、通过 `lpstat` / `lp` 交给 cups-pdf、在输出目录里拿到 PDF（见 `crates/prt-print/tests/cups_pdf.rs`）；没有经过示例页、SDK 和 Agent。

没有打印机时，“打印机”下拉框为空，点“打印”会得到失败任务和中文错误提示。要验证真实出纸：

```bash
sudo apt install cups printer-driver-cups-pdf   # 旧版本里包名是 cups-pdf
```

然后重启 Agent，刷新示例页：

1. 打印机列表里应出现 `PDF`（cups-pdf 虚拟打印机）。
2. 选中 `PDF`，点模板任务的“打印”，状态应依次显示 `rendering → printing → done`。
3. `~/PDF/` 下出现新的 PDF 文件，用下面的命令检查：应为 1 页、约 100×150 mm。cups-pdf 会用 Ghostscript 重新生成 PDF，不一定精确到 0.1 mm；CI 的集成测试断言的是与 100×150 mm 相差不超过 1 mm，并已通过（CI 日志里打印了实测尺寸）：

```bash
cargo run -q -p pdfinfo -- ~/PDF/<文件名>.pdf
```
