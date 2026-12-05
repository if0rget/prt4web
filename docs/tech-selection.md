# prt4web 技术选型方案

> 状态：草案（2026-12-03）。方案基于对 Lodop/C-Lodop 及同类产品的了解写成，尚未做原型验证；标注"待实测"的条目需要在 M1 阶段确认。

## 1. 项目定位

prt4web 是一个开源的 Web 打印方案，对标 [Lodop / C-Lodop](https://www.lodop.net)：网页通过 JS SDK 调用本机常驻的打印服务，实现浏览器自身做不到的打印能力。

**目标能力**

- 静默打印（不弹系统对话框）、指定打印机、纸张与份数控制
- 打印预览、可视化模板设计
- 打印项：文本、图片、表格、条码/二维码、HTML
- 热敏机与标签机的原始指令直通（ESC/POS、ZPL、TSPL）
- 局域网共享打印

**约束**

- 开源，协议 Apache-2.0，不做商业授权和水印
- 支持 Windows 10+、macOS、Linux；不支持 Windows 7
- 不做浏览器插件（NPAPI/ActiveX 已淘汰）

**与现有开源方案的差异**

| 方案 | 形态 | 问题 |
|---|---|---|
| electron-hiprint | Electron | 体积大 |
| QZ Tray | Java，LGPL | 依赖 JRE，签名功能收费 |
| prt4web | Tauri 原生 Agent | 体积小，预览与打印同一份 PDF，协议宽松 |

## 2. 总体架构

```
网页 ── JS SDK (TS) ──HTTP/WebSocket──> 本地 Agent (Tauri，托盘常驻)
  │                                        ├─ 模板引擎：JSON 模板 + 数据 → 排版
  └─ Web 设计器 / 预览组件                    ├─ 渲染：全部输出为 PDF（唯一中间格式）
                                           ├─ HTML 渲染：系统 WebView → PDF
                                           ├─ 出纸：Win 走 PDFium→打印机 DC；mac/Linux 走 CUPS
                                           └─ RAW 直通：ESC/POS、ZPL、TSPL
```

两个核心决策：

1. **PDF 作为唯一中间格式**。预览和打印用同一份 PDF，所见即所得有保证。macOS/Linux 的 CUPS 原生接收 PDF，只有 Windows 需要 PDFium。
2. **设计器和预览组件用 Web 技术实现**。同一套代码既能嵌入业务页面，也能在 Agent 的 Tauri 窗口里显示。

## 3. 选型

| 模块 | 选型 | 说明 |
|---|---|---|
| 应用外壳 | Tauri 2 | 托盘常驻，启动时不显示窗口，macOS 上隐藏 Dock 图标 |
| Tauri 插件 | autostart、single-instance、updater | 开机自启、单实例、签名自更新 |
| 本地服务 | axum | 跑在 Tauri 的 tokio 运行时里，HTTP 加 WebSocket，只绑定 127.0.0.1 |
| Agent 界面 | Vue 3 + Vite + TypeScript | 设置页、来源授权弹窗、任务日志、预览窗口 |
| 原生打印项渲染 | Skia（skia-safe，含 SkParagraph） | 中文排版、断行、字体回退成熟；备选 krilla + parley |
| HTML 转 PDF | 隐藏的 Tauri WebView 窗口，按平台调原生接口 | 见第 4 节 |
| Windows 出纸 | PDFium 渲染到打印机 DC | 与 Chrome 相同路径，保持矢量输出；文字以字形轮廓（矢量路径）送到打印机，不是打印机字体（见 [windows-printing.md](./findings/windows-printing.md)） |
| macOS/Linux 出纸 | CUPS/IPP 直接提交 PDF | 系统原生支持 |
| 打印机枚举 | Windows 用 `windows` crate；macOS/Linux 走 CUPS/IPP | |
| RAW 直通 | Windows 用 RAW 数据类型；macOS/Linux 用 CUPS raw 队列 | |
| 条码/二维码 | Zint | BSD-3，码制全，含 GS1 和汉信码 |
| JS SDK | TypeScript，零依赖，UMD + ESM | 兼顾 jQuery 老系统和 Vue/React |
| 设计器 | TypeScript + Web Component，DOM/SVG 画布，单位 mm | 不依赖框架 |
| 模板格式 | 自定义 JSON Schema，带版本号 | 核心契约，SDK、设计器、Agent 都围绕它 |
| 打包 | Tauri bundler | NSIS/MSI、dmg、deb/rpm/AppImage |
| 分发 | GitHub Releases、npm、winget，Gitee 镜像 | |
| 仓库结构 | 单仓库：cargo workspace + pnpm workspace | Agent、SDK、设计器、文档站 |

**依赖协议**：Skia、PDFium 为 BSD 类；Zint 库本体为 BSD-3（其 GUI 是 GPL，不使用）；axum、tokio 为 MIT；WebView2 运行时是系统组件，不随包分发。均可与 Apache-2.0 共存。

## 4. HTML 转 PDF（首要验证点）

Tauri 没有跨平台的"打印成 PDF"接口，自带的 `print()` 只会弹系统对话框。需要通过 `with_webview` 拿到各平台原生句柄分别实现：

| 平台 | 接口 |
|---|---|
| Windows | WebView2 的 `PrintToPdf` |
| macOS | WKWebView 的 `printOperationWithPrintInfo`，输出目标设为 PDF 文件 |
| Linux | WebKitGTK 的 `WebKitPrintOperation`，打印设置里指定输出为 PDF 文件 |

需要在 M1 第一周用原型确认：分页、页边距、纸张尺寸都能控制。

三个平台是三种内核，同一份 HTML 的分页和字体会有出入。文档中要明确：要求严格一致的单据用原生打印项，HTML 打印项不保证跨平台像素级一致。

## 5. API 策略

- 主 API 为现代风格：Promise、模板加数据。
- 另提供 Lodop 风格的兼容层（`ADD_PRINT_TEXT`、`PREVIEW` 等），作为独立的可选包发布，降低存量系统的迁移成本。只兼容接口语义，不使用对方的代码、名称和商标。

## 6. 安全

协议和端口公开，任何网页都知道如何调用，因此以下三项必须在第一个版本就具备：

- 来源白名单
- 陌生来源首次调用时弹窗让用户确认
- 令牌校验

## 7. 风险与待实测项

| 风险 | 说明 |
|---|---|
| 浏览器访问本机服务的限制 | Chrome 在推行 Local Network Access 权限提示，公网 HTTPS 页面访问 localhost 会弹授权；具体版本和 WebSocket 覆盖范围待实测 |
| Safari 混合内容 | HTTPS 页面访问 `http://127.0.0.1` 可能被拦截，待实测；被拦截则需给本地服务配 TLS 证书 |
| 局域网共享打印 | HTTPS 页面访问内网 IP 需要证书方案 |
| Linux 依赖 | Tauri 2 依赖 webkit2gtk-4.1，老发行版和部分信创系统可能没有；托盘依赖 appindicator 库 |
| 信创平台构建 | LoongArch 上 Tauri、Skia 能否构建待实测；Skia 受阻时换 krilla + parley |
| macOS 分发 | 必须签名加公证，需要 Apple 开发者账号（每年 99 美元） |
| Windows 签名 | 申请 SignPath Foundation 的开源免费签名；拿不到则安装时有 SmartScreen 警告 |
| WebView2 缺失 | 老版本 Win10 可能没装，安装包需带引导安装器 |

## 8. 里程碑

任务清单和验收标准见 [里程碑计划](./milestones.md)。

1. **M1 打通链路**：Tauri 骨架（托盘、本地服务、授权弹窗）、三平台 HTML 转 PDF 原型、文本/图片/条码打印项、静默打印。
2. **M2 设计器**：Web 设计器、表格与分页、模板 JSON 定稿、预览窗口。
3. **M3 直通与兼容**：RAW 指令直通、Lodop 风格兼容层、自更新。
4. **M4 生态**：信创适配、局域网共享打印、文档站。
