# prt4web

开源的 Web 打印方案：网页通过 JS SDK 调用本机常驻的打印服务，实现静默打印、精确套打、模板设计和小票标签打印。定位类似 Lodop / C-Lodop，支持 Windows、macOS 和 Linux。

> **项目状态：开发中。** M1-a（Linux 链路）和 M1-b（Windows 链路：WebView2 渲染 HTML、PDFium + GDI 打到打印机、NSIS 安装包）已实现，但**没有用任何真实物理打印机出过纸**。验证程度分三档：
>
> - **CI 里验证**：Linux（Ubuntu）用 cups-pdf 虚拟打印机走通模板 PDF 到 CUPS 出文件，并在 `zh_CN.UTF-8` 下把中文 HTML 渲染成 PDF。Windows（`windows-latest`）对 `Microsoft Print to PDF` 的出纸测试、Agent 的 HTML 和模板预览端到端（调试版，以及静默安装后安装目录里的发布版 exe）、安装包里带有 `pdfium.dll`、卸载后文件被删除。macOS 任务只编译和跑测试，没有 macOS 的打印链路。
> - **只在一台 Windows 11 开发机上验证**：在 `Microsoft Print to PDF` 上位置误差不超过 0.1 mm、份数与逐份、WebView2 渲染的纸张尺寸和页边距、安装包静默安装与卸载、缺少 `pdfium.dll` 时打印任务以 `failed` 结束而 Agent 不崩溃。
> - **没有验证**：任何真实打印机（含文字清晰度、不可打印边距、驱动对自定义纸张的处理，以及宽大于高的标签（如 100×60 mm）在标签机上会不会转了 90°）、托盘、授权弹窗、设置页、开机自启、安装包的 SmartScreen 提示。
>
> 在 Windows 上，**还没有一次通过 Agent 的 `POST /v1/print` 成功打印过**：只有出纸后端的测试打到了 `Microsoft Print to PDF`，经 HTTP 的打印只走过失败路径（缺少 `pdfium.dll` 时任务以 `failed` 结束）。
>
> Windows 上驱动不接受自定义纸张时，只有 A4 会改用标准纸张编号，其他标准纸张（Letter、A5 等）退回驱动的默认纸张，内容仍按 1:1 不缩放；这时任务结果的 `warning` 会写明请求的和实际用的纸张。详见[待办事项](docs/backlog.md)和 [Windows 打印验证结论](docs/findings/windows-printing.md)。

## 为什么需要它

浏览器自带的 `window.print()` 做不到这些事：

- 不弹对话框直接打印，指定打印机、纸张和份数
- 按毫米精确定位，套打快递面单、票据
- 给热敏小票机、标签机发送原始指令（ESC/POS、ZPL、TSPL）
- 预览结果与实际出纸一致

## 工作方式

```
网页 ── JS SDK ──HTTP/WebSocket──> 本地 Agent（托盘常驻）──> 打印机
```

- **Agent**：基于 Tauri 2 的桌面程序，在本机提供打印服务。所有内容先渲染成 PDF：预览和打印走同一条渲染流程、用同样的内容生成 PDF（每次请求各渲染一次，不是同一个文件）。
- **JS SDK**：TypeScript 编写，零依赖，在网页里调用。
- **设计器**：Web Component 形式的可视化模板设计器，可嵌入任意页面。

## 计划中的功能

- 静默打印、打印预览
- 打印项：文本、图片、表格、条码/二维码、HTML
- 可视化模板设计，模板加数据生成多页单据
- 热敏机与标签机原始指令直通
- Lodop 风格 API 兼容层，方便老系统迁移
- 局域网共享打印

## 路线图

| 里程碑 | 主题 | 版本 |
|---|---|---|
| M1 | 打通链路：SDK、Agent、基础打印项、静默打印 | v0.1 |
| M2 | 设计器：模板引擎、表格分页、预览 | v0.2 |
| M3 | 直通与兼容：RAW 指令、Lodop 风格兼容层、自更新 | v0.3 |
| M4 | 生态：信创适配、局域网共享打印、文档站 | v1.0 |

## 本地开发

下面先写 Linux 上的开发步骤，Windows 的构建和检查在后面几节。已验证的范围见上方“项目状态”，真实打印机尚未验证。

**系统依赖（Ubuntu / Debian）**

```bash
# Tauri 2 / WebKitGTK 依赖
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev \
  libayatana-appindicator3-dev librsvg2-dev libssl-dev libxdo-dev curl wget file
# 中文字体（模板和 HTML 里的中文、以及测试都需要）
sudo apt install fonts-noto-cjk
# 打印：CUPS 与虚拟 PDF 打印机（用于验证真实出纸）
sudo apt install cups printer-driver-cups-pdf   # 旧版本里包名是 cups-pdf
```

另需 Rust（stable）、Node.js 和 pnpm。

**安装依赖**

```bash
pnpm install
```

**启动 Agent**（托盘程序，本地服务在 `127.0.0.1:17521`）

```bash
pnpm --filter agent tauri dev
# 或构建后直接运行：
pnpm --filter agent tauri build --debug --no-bundle && target/debug/prt4web-agent
```

**隔离数据目录**：设置环境变量 `PRT4WEB_HOME`（必须是绝对路径，否则 Agent 弹出错误并拒绝启动），Agent 的配置、缓存、数据就分别放在其下的 `config`、`cache`、`data`，不碰系统里的真实配置；端到端测试用它。注意单实例限制仍是全局的：`PRT4WEB_HOME` 不同的两个 Agent 仍算同一个实例，后启动的会退出并唤起先启动的那个。

**运行示例页**

```bash
pnpm example   # 构建 SDK，并在 http://localhost:5500 提供仓库根目录
```

然后打开 <http://localhost:5500/examples/basic/>，详见 [examples/basic/README.md](examples/basic/README.md)。

**测试**

```bash
cargo test --workspace            # Rust（需要中文字体 fonts-noto-cjk）
pnpm --filter @prt4web/sdk test   # SDK
```

Windows 上的对应检查（CI 的 Windows 任务里也会跑）：

```powershell
# 只打到 Microsoft Print to PDF，输出到临时文件；脚本不提交任何打印任务
cargo test -p prt-print --test windows_print_to_pdf -- --ignored --nocapture
pnpm --filter agent tauri build --debug --no-bundle; scripts\ci-e2e.ps1
```

CI 在 Windows 上覆盖 `Microsoft Print to PDF` 的出纸测试、Agent 的 HTML/模板预览端到端和安装包里的 `pdfium.dll`；**不覆盖真实物理打印机出纸**，也不覆盖托盘、授权弹窗、设置页、开机自启和 SmartScreen。

需要真实环境的两项检查（CI 的 Ubuntu 任务里也会跑）：

```bash
# 真实 CUPS：需要 cupsd、cups-pdf，且 PDF 是默认打印机（sudo lpadmin -d PDF）
cargo test -p prt-print -- --ignored --nocapture
# 端到端：启动 Agent，用 /v1/preview 把中文 HTML 渲染成 PDF 并检查纸张尺寸
# （Agent 是单实例的，运行前先退出已经在跑的 Agent）
pnpm --filter agent tauri build --debug --no-bundle && scripts/ci-e2e.sh
```

**在 WSL 里构建 Windows 版本**

在 Windows 11 + WSL2 上开发时，`scripts/win.sh` 会把仓库同步到 `C:\dev\prt4web`，再在那里用 Windows 工具链执行命令：

```bash
scripts/win.sh cargo test --workspace            # 同步后在 Windows 上跑测试
scripts/win.sh pnpm install --frozen-lockfile
scripts/win.sh --no-sync cargo test -p prt-core  # 跳过同步（刚同步过时更快）
```

- 需要先在 Windows 上装好 Rust（MSVC）、Visual Studio Build Tools（C++）、Node.js 和 pnpm，并在 WSL 里装 `rsync`。
- 同步目录可用环境变量 `PRT4WEB_WIN_DIR` 修改（WSL 路径，默认 `/mnt/c/dev/prt4web`）；`target/`、`node_modules/` 等不会同步，也不会被删除。
- 参数里不能有 `& | < > ^ % " !` 和换行（cmd.exe 会曲解它们），否则脚本直接拒绝并以退出码 2 退出；空格可以用。
- 命令的退出码即脚本的退出码；不在 WSL 里（没有 `cmd.exe`）、同步失败等脚本自身的错误同样是 2。
- 涉及真实打印的测试只能打到 `Microsoft Print to PDF` 并指定输出文件，不要对默认打印机出纸。

**构建 Windows 安装包**（在 Windows 上，或 `scripts/win.sh`）

```bash
pnpm install --frozen-lockfile
pnpm fetch:pdfium                              # 下载并校验 PDFium，放到 vendor/pdfium/win-x64/
pnpm --filter agent tauri build --bundles nsis # 产出 target/release/bundle/nsis/*-setup.exe
```

- `pdfium.dll` 只会从 `prt4web-agent.exe` 所在目录加载。安装包按当前用户安装（不需要管理员），把 `pdfium.dll` 与 PDFium 许可文件装在 exe 旁边；`cargo build`、`cargo test`、`tauri dev` 会把 DLL 复制到输出目录。
- 没有运行 `pnpm fetch:pdfium` 时，普通 `cargo build` 只给出警告；`tauri build` 打包前的检查会失败并提示先取 PDFium（没有 PDFium 的安装包无法打印）。
- WebView2 缺失时，安装包会下载微软的引导安装器。安装包没有代码签名，Windows SmartScreen 会提示。

## 文档

- [技术选型方案](docs/tech-selection.md)
- [里程碑计划](docs/milestones.md)
- [待办事项](docs/backlog.md)
- [用 HTTPS 访问 prt4web](docs/https.md)
- 验证结论（[docs/findings/](docs/findings/)）：
  - [浏览器连通性验证](docs/findings/browser-connectivity.md)
  - [Linux 上用 WebKitGTK 把 HTML 转成 PDF](docs/findings/html-to-pdf-linux.md)
  - [Windows 上用 PDFium 把 PDF 打到打印机](docs/findings/windows-printing.md)
  - [Windows 上用 WebView2 把 HTML 转成 PDF](docs/findings/html-to-pdf-windows.md)

## 许可

[Apache-2.0](LICENSE)

本项目与 Lodop 及其开发方没有关联。
