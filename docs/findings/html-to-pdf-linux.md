# Linux 上用 WebKitGTK 把 HTML 转成 PDF：验证结论

验证日期：2026-12-04
环境：Ubuntu（WSL2 + WSLg），WebKitGTK（webkit2gtk-4.1）2.52.6，GTK 3.24.52，Tauri 2.13.0，wry 0.58.2，webkit2gtk crate 3.1.0。

## 结论

**可行。** 在 Agent 自己的 WebKitGTK 网页视图里，可以不弹任何对话框、不显示任何窗口地把 HTML 打印成 PDF，纸张大小、方向、边距和分页都能控制。

实现方式：每次渲染新建一个不可见窗口（`visible(false)`），从自定义协议 `prtdoc://<id>/` 加载文档；加载完成后用 `webkit2gtk::PrintOperation` 配合 GTK 的 `PageSetup` / `PrintSettings`（打印机 `Print to File`、格式 `pdf`、输出到临时文件）调用 `print()`（不是 `run_dialog()`），等 `finished` / `failed` 信号后读出 PDF。

## 实测结果

| 项目 | 结果 |
| --- | --- |
| 不可见窗口能否出 PDF | 能。`visible(false)` 的窗口直接可用，不需要移到屏幕外或设透明度 |
| 是否弹出窗口或对话框 | 否 |
| 纸张大小 100×150 mm | `size_mm=99.8x149.9`（见下文“纸张尺寸取整”） |
| 横向 | 宽高互换后作为纸张大小，得到 `149.9x99.8` |
| A4（210×297） | `209.9x297.0` |
| 边距 | 准确：边距 25 mm 时正文起点比边距 0 时右移、下移 70.87 pt = 25.0 mm |
| 自动分页 | 200 个段落：纵向 17 页，横向 26 页 |
| `break-after: page` / `page-break-after: always` | 生效（3 段内容各占一页） |
| 背景色 | 默认会打印（WebKit 的 `print-backgrounds` 默认开启） |
| 中文 | 正常，使用系统字体 |
| http 图片和样式表 | 能加载（文档所在的 `prtdoc` 被注册为安全上下文，但 http 图片和样式表没有被混合内容规则拦下） |
| 单次耗时 | 首次约 0.9 s（启动网页进程），之后 0.15–0.7 s |
| 并发 | 同时 3 个请求时只有 2 个在渲染，第 3 个排队，全部成功 |
| 超时 | 文档里 `while(true){}`：30 秒后返回 500「HTML 渲染超时：30 秒内没有完成」，卡死的网页进程被结束，之后的请求照常成功 |

## 需要知道的限制

- **纸张尺寸取整**：WebKit 输出的 PDF 页面尺寸是整数磅（pt）。100 mm = 283.46 pt 会变成 283 pt（99.8 mm），误差不超过 1 pt（0.35 mm）。对标签打印影响可以忽略，但不是精确到 0.1 mm。
- **CSS `@page` 的 `size` 和 `margin` 不起作用**：纸张和边距以请求里的 `page` 为准（实测 `@page { size: A4; margin: 0 }` 被忽略）。要无边距请传 `marginMm: 0`。
- **`body` 默认有 8px 外边距**：即使 `marginMm: 0`，正文也会离纸边约 2.1 mm；需要贴边时在文档里写 `body { margin: 0 }`。
- **打印时机是页面 `load` 事件**：图片、样式表、字体等在 `load` 之前加载完的内容都会出现在 PDF 里；`load` 之后才由脚本（例如 `setTimeout`、异步请求）生成的内容不保证出现。需要脚本生成内容（条码库等）时应在 `load` 之前同步完成。
- **字体**：用系统已安装的字体；中文需要系统有 CJK 字体（例如 Noto CJK），否则会显示为方块。也可以在文档里用 `@font-face` 从 http/https 加载。
- **不能用的东西**：`file:` 地址的图片、样式和页面（被拦截）；`<iframe>`（被拦截）；`window.open`、`alert` / `confirm` / `prompt`、`window.print()`（不弹出，`confirm` 返回 false）；跨源请求仍受 CORS 限制。

## 遇到的问题和绕过办法

1. **incognito 窗口从第二个起找不到 `prtdoc` 协议。** 最初给渲染窗口开了 `incognito(true)`，想让每个文档用独立的临时浏览数据。第一次渲染正常，之后都打印出 WebKit 的「The URL can't be shown」错误页。原因：tauri-runtime-wry 在 Linux 上按数据目录记录“已登记的自定义协议”，同一数据目录只登记一次；而 wry 给每个 incognito 窗口新建一个临时浏览上下文，于是从第二个窗口起新上下文里没有 `prtdoc`。
   绕过：不用 incognito，所有渲染窗口共用一个专用数据目录（应用缓存目录下的 `render-webview`，每次启动后首次渲染前清空）；每份文档用自己的源 `prtdoc://<id>/`（id 为 128 位随机数），文档之间读不到彼此的 localStorage、Cookie 等（实测第二份文档读不到第一份写入的 localStorage）。
   同时增加了 `load-failed` 处理：文档加载失败时直接报错，不会把错误页当成结果打印出来。
2. **Tauri 会往所有网页注入 `__TAURI_INTERNALS__` 和 `ipc` 消息通道**，包括渲染窗口（实测最初 `typeof __TAURI_INTERNALS__` 为 `object`）。渲染窗口不在任何 capability 里，调用本来就会被拒绝；为了让文档完全接触不到，加载文档前清空该网页视图的注入脚本并注销 `ipc` 通道。之后 `typeof window.__TAURI__ + typeof window.__TAURI_INTERNALS__` 为 `undefinedundefined`，`window.webkit.messageHandlers.ipc` 也是 `undefined`，文档拿不到调用密钥。
3. **页面脚本可能弹出界面。** 不可见窗口里的 `alert()`、`window.print()` 默认仍会弹出 GTK 对话框；通过 `script-dialog`、`print`、`permission-request`、`run-file-chooser` 信号全部吞掉或拒绝。这些拦截在加载文档之前装好（窗口先加载 `about:blank`）。
4. **死循环的网页进程。** 超时或请求被取消时，先结束该窗口的网页进程再销毁窗口；实测取消后网页进程、临时目录和内存里的文档都立即消失。

## 安全措施汇总

- 渲染窗口标签是 `render-<id>`，没有任何 capability 匹配它；注入脚本和 `ipc` 通道被撤掉。
- `prtdoc` 协议只把文档交给为它创建的窗口，只认 `prtdoc://<id>/` 这一个地址；设置、授权窗口和其他渲染窗口拿不到。
- 文档响应带 CSP：脚本、样式、图片、字体只允许 http/https/data/blob 和内联；不允许 `file:`、`tauri:`、`ipc:` 等，禁止 iframe 和插件。实测 `file:` 的图片、iframe、XHR 和 `tauri://`、`ipc://` 请求均失败，PDF 里没有本机文件内容。
- 顶层页面不能导航离开自己的文档（实测 `location.href = "file:///etc/hostname"` 被拦下，打印的仍是原文档）；新窗口被拒绝，下载被拒绝。
- 临时 PDF 放在权限为 0700 的独立临时目录里，渲染结束（含超时、取消）后删除。
