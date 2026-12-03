# prt4web

开源的 Web 打印方案：网页通过 JS SDK 调用本机常驻的打印服务，实现静默打印、精确套打、模板设计和小票标签打印。定位类似 Lodop / C-Lodop，支持 Windows、macOS 和 Linux。

> **项目状态：开发中。** M1-a（Linux 链路：SDK、托盘 Agent、模板与 HTML 渲染成 PDF、CUPS 打印）已实现，可运行；Windows 与 macOS 的打印链路尚未实现。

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

- **Agent**：基于 Tauri 2 的桌面程序，在本机提供打印服务。所有内容先渲染成 PDF，预览和打印用的是同一份文件。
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

目前在 Linux 上可完整运行。

**系统依赖（Ubuntu / Debian）**

```bash
# Tauri 2 / WebKitGTK 依赖
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev \
  libayatana-appindicator3-dev librsvg2-dev libssl-dev libxdo-dev curl wget file
# 打印：CUPS 与虚拟 PDF 打印机（用于验证真实出纸）
sudo apt install cups cups-pdf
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

**运行示例页**

```bash
pnpm example   # 构建 SDK，并在 http://localhost:5500 提供仓库根目录
```

然后打开 <http://localhost:5500/examples/basic/>，详见 [examples/basic/README.md](examples/basic/README.md)。

**测试**

```bash
cargo test --workspace            # Rust
pnpm --filter @prt4web/sdk test   # SDK
```

## 文档

- [技术选型方案](docs/tech-selection.md)
- [里程碑计划](docs/milestones.md)
- [浏览器连通性验证](docs/findings/browser-connectivity.md)

## 许可

[Apache-2.0](LICENSE)

本项目与 Lodop 及其开发方没有关联。
