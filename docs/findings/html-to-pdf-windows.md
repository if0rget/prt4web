# Windows 上用 WebView2 把 HTML 转成 PDF：验证结论

验证日期：2026-12-05（同日按评审意见补充加固并整轮重测，以下数据来自补充后的版本）
环境：Windows 10.0.26300.10075（Windows 11），WebView2 Runtime 158.0.4370.61（PDF 里 `Producer: Skia/PDF m158`），Tauri 2.13.0，tauri-runtime-wry 2.13.0，wry 0.58.2，webview2-com 0.39.1（与 wry 用的同一版本），windows crate 0.62.2。测试用的 Agent 是 `pnpm --filter agent tauri build --debug --no-bundle` 构建的调试版，`PRT4WEB_HOME` 指向临时目录并预置 `allowed-origins.json`，通过 `/v1/preview` 驱动；测试服务器是本机 `127.0.0.1` 上的 Node 脚本，记录收到的每个请求。

## 结论

**可行。** 和 Linux 一样，每次渲染新建一个不可见窗口加载文档，加载完成后不弹任何对话框地打印成 PDF；纸张大小、方向、边距和分页都能控制。

实现方式：Tauri 窗口（标签 `render-<id>`，`visible(false)`、`skip_taskbar(true)`，没有任何 capability），经 `with_webview` 拿到 `ICoreWebView2`（webview2-com）。加固之后先撤掉 Tauri/wry 注入的全部脚本、换上空的 `window.print`，并在检查页上确认这两点，再导航到文档；`NavigationCompleted` 成功后调用 `ICoreWebView2_7::PrintToPdf`，设置对象由 `ICoreWebView2Environment6::CreatePrintSettings` 创建：纸张宽高和四边距（英寸，由 `PaperMm` 换算）、纵向（宽高已按方向交换）、`ShouldPrintBackgrounds = true`、`ShouldPrintHeaderAndFooter = false`、`ShouldPrintSelectionOnly = false`、`ScaleFactor = 1.0`。PDF 写到本次渲染的临时目录（`%TEMP%\prt4web-render-<id>\out.pdf`），读入内存后由 `RenderCleanup` 删除。所有 COM 回调都在主线程上触发，通过 tokio 的通道交给异步一侧等待，主线程上不等待任何东西。

没有用 `PrintToPdfStream`（`ICoreWebView2_16`，webview2-com 0.39.1 和 Runtime 158 都支持）：要求是输出到临时文件再读入，`PrintToPdf` 正好如此。

## 实测结果

| 项目 | 结果 |
| --- | --- |
| 不可见窗口能否出 PDF | 能，`visible(false)` 即可 |
| 是否弹出窗口或对话框 | 否（只在测试“设置窗口和渲染并存”时故意打开过设置窗口） |
| 纸张大小 100×150 mm、边距 5 mm，中文 | `pages=1 size_mm=99.8x149.9`，与 Linux 相同（整数磅取整，见下） |
| 横向（A4，`orientation: landscape`） | `297.0x209.9`，宽大于高；纵向 A4 为 `209.9x297.0` |
| 边距 | 准确：`html,body` 涂黑、`marginMm: 10` 时按 254 dpi 栅格化量得白边左 9.8 / 右 9.9 / 上 9.8 / 下 10.0 mm；`marginMm: 0` 时 0.0–0.1 mm |
| 自动分页 | 200 个段落：A4 纵向 8 页，横向 12 页 |
| `page-break-before: always` / `break-after: page` | 都生效（3 段内容各占一页，`pdftotext` 依次是“一”“二”“三”） |
| 背景色 | 打印（`ShouldPrintBackgrounds`） |
| 中文 | 正常（见下文“字体”） |
| http 图片 | 能加载（本机测试服务器收到 `<img>` 的请求，PDF 正常） |
| 单次耗时 | 首次约 1.1 s，之后 0.4–0.9 s（每次渲染结束后 WebView2 浏览器进程退出，下一次重新启动） |
| 并发 | 同时 3 个请求（各带 2 s 的慢图片）：两个约 2.8 s 完成，第三个 5.2 s，第 3 个排队，全部成功 |
| 超时 | `while(true){}`：30.0 s 后返回 500「HTML 渲染超时：30 秒内没有完成」；之后的中文文档 0.6–1.1 s 正常出 PDF |
| 死循环的进程 | 死循环期间 Agent 下有一组渲染用的 `msedgewebview2.exe`（browser、gpu、2 个 utility、crashpad、renderer）；超时后 3 s 时已全部退出（Agent 的子进程列表为空） |
| 请求中途断开（1 s 后客户端中止） | 窗口被销毁：测试服务器看到文档里 10 s 慢图片的连接在 1.0 s 时被断开；临时目录渲染中存在、之后消失；渲染进程全部退出 |
| 中文 HTML 的 PDF 体积 | **46,930 字节**（Linux 上 9.6 MB）；只有英文的页面 12,378 字节 |

## 与 Linux 的差异

- **自定义协议的地址形式**：WebView2 不支持自定义协议名，wry 把 `prtdoc://<id>/` 改写成 **`http://prtdoc.<id>/`** 交给网页视图（`WebResourceRequested` 拦截 `http://prtdoc.*`），交给协议处理函数前再改回 `prtdoc://<id>/`。所以 `DocumentStore::serve` 的校验在两个平台上完全相同，只有 `document_url` 不同。实测文档里 `location.origin` 是 `http://prtdoc.<32 位十六进制>`，每份文档一个源（第二份文档读不到第一份写的 localStorage）。注意它不是 `*.localhost`：wry 的改写只在协议名后加点，没有加 `.localhost`。
- **纸张尺寸取整**：与 Linux 一样，页面尺寸是整数磅（100 mm → 283 pt = 99.8 mm），误差不超过 0.35 mm。
- **CSS `@page`**：`@page { size: A4; margin: 0 }` **被忽略**（请求 100×150 时仍是 `99.8x149.9`，与 Linux 相同）；但 **`@page { size: landscape }` 生效**：请求 100×150 纵向，得到 `149.9x99.8`。也就是说 Chromium 不接受文档指定的具体纸张尺寸，但接受方向关键字，把我们给的纸张宽高互换。没有找到在 `ICoreWebView2PrintSettings` 里关掉它的设置；本轮不处理，调用方不要在 `@page` 里写方向（方向用请求的 `orientation`）。Linux 上没有测过 `size: landscape`。
- **字体**：没有指定字体时，这台机器上中文和英文都用了 Noto Sans SC 可变字体（`C:\Windows\Fonts\NotoSansSC-VF.ttf`，PDF 里的名字是可变字体默认实例名 `NotoSansSC-Thin`，渲染出来是正常字重）。默认字体取决于系统装了哪些字体和语言设置，需要固定字体时应在文档里写 `font-family`。
- **PDF 体积**：Chromium 的 Skia PDF 后端**会做字体子集化**（字体名带 `AAAAAA+` 前缀），中文页面只有 46.9 KB，而 Linux 上 WebKitGTK 把整个字体嵌入，是 9.6 MB。
- **渲染进程沙箱**：WebView2 的渲染进程是 Chromium 的多进程结构（browser、renderer、gpu、utility），命令行里没有 `--no-sandbox`。按 Chromium 在 Windows 上的默认行为 renderer 运行在沙箱里，但**本轮没有检查进程的完整性级别或令牌，沙箱是否真正生效没有实测**。Linux 上 WebKit 网页进程没有沙箱（见 `html-to-pdf-linux.md`）。
- **浏览数据**：Linux 上所有渲染窗口共用一个数据目录并拒绝所有 Cookie；Windows 上每次渲染用单独的 WebView2 配置（profile，名字是文档 id）并开无痕模式，渲染之间（包括同时进行的两个）不共享 Cookie、缓存和存储；WebView2 没有“拒绝所有 Cookie”的设置。
- **导航被拦下时请求仍会发出**：WebView2 上 `NavigationStarting` 里取消导航挡不住请求本身，另外用 `WebResourceRequested` 拦截文档请求，见“加固措施”和“剩余风险”第 2 条。
- **文档响应多一条 CSP `sandbox allow-scripts allow-same-origin`**（只在 Windows 上加，Linux 不变）：文档及其所有子框架里 `window.print()`、`alert` 等对话框、表单提交、弹窗都被浏览器本身禁止。

## 加固措施和实测

每一项都在加载文档之前设置；任何一项设置、类型转换或事件登记失败，本次渲染直接失败（`渲染窗口加固失败：…`），不会在没加固的窗口里加载文档。

| 要求 | 怎么做 | 实测 |
| --- | --- | --- |
| 渲染窗口隐藏、不在任务栏 | Tauri `visible(false)`、`focused(false)`、`skip_taskbar(true)` | 渲染时没有窗口出现 |
| 独立浏览数据目录 | Tauri `data_directory(<Dirs.cache>/render)`；启动后首次渲染前删除整个目录 | 渲染进程的 `--user-data-dir` 是 `<PRT4WEB_HOME>\cache\render\EBWebView`；同时打开设置窗口时，设置窗口是另一组进程（另一个 browser 进程，`--user-data-dir` 是 `%LOCALAPPDATA%\io.github.if0rget.prt4web\EBWebView`） |
| 无痕、渲染之间不共享 | Tauri `incognito(true)`（`ControllerOptions.IsInPrivateModeEnabled`）+ `profile_identifier(<id>)`（每次渲染一个 WebView2 配置）；渲染结束后用 `AppHandle::remove_profile` 删除配置目录（WebView2 的浏览器进程退出前一直占着它，所以在后台按递增间隔重试，最长 10 分钟） | 渲染 A 的图片响应 `Set-Cookie: sid=SECRET123`，渲染 B 对同一服务器的请求不带 Cookie；B 读不到 A 的 localStorage。整轮测试（二十多次渲染）后 `EBWebView` 下没有剩下 `WV2Profile_*` 目录（改为长时间重试前，固定重试 10 s 时剩下 3 个，原因是后续渲染让浏览器进程一直活着） |
| 文档只给自己的窗口 | `common::DocumentStore::serve`（与 Linux 相同） | 单元测试覆盖；文档里的 origin 符合预期 |
| CSP | 响应带 `common::DOCUMENT_CSP`，另加 `sandbox allow-scripts allow-same-origin`（只在 Windows 上） | 见下一节 |
| 关闭页面脚本对话框 | `Settings.AreDefaultScriptDialogsEnabled = false`，登记 `ScriptDialogOpening` 但不调用 `Accept`；加上沙箱后浏览器本身就不显示（没有 `allow-modals`） | `alert()` 立即返回（0–30 ms），`confirm()` 返回 `false`，`prompt()` 返回 `null`，渲染照常完成 |
| 页面脚本不能调出打印界面 | ① 撤掉注入脚本后登记自己的文档创建脚本：`Object.defineProperty(window, 'print', { value: function print() { /* prt4web */ }, writable: false, configurable: false })`，登记失败则渲染失败；检查页上读回 `String(window.print)`，不是这个函数则渲染失败。② 沙箱没有 `allow-modals`，子框架继承。WebView2 没有拦截打印界面的事件 | 先只读不调用：顶层 `String(window.print)` 是我们的函数，属性描述符 `writable:false, configurable:false`，改写和 `delete` 后不变；脚本动态插入的 about:blank `<iframe>`、页面里的 `<iframe>`、`frames[0]`、`srcdoc` 子框架里也都是我们的函数（文档创建脚本在这些子框架里也执行）。再调用：文档里 `window.print()`、`setTimeout(print, 0)`、动态 iframe 的 `contentWindow.print()`、`frames[0].print()`、`srcdoc` 里的 `print()`，3.3 s 正常出 PDF（含 1.5 s 慢图片）；调用期间和之后 Agent 及其子进程都没有新的可见窗口（只有单实例插件自己的隐藏消息窗口 `io.github.if0rget.prt4web-siw`，调用前后相同），渲染后 3 s 渲染进程全部退出 |
| 取消客户端证书请求 | `ICoreWebView2_5::ClientCertificateRequested`：`SetCancel(true)` | 没有搭建要求客户端证书的 https 服务器，**没有实测** |
| 静音 | `ICoreWebView2_8::SetIsMuted(true)`（Runtime 158 支持，失败则渲染失败；我们已经依赖更新的 `ICoreWebView2_18`，所以按必需项处理） | 窗口不可见，**没有实际听声音验证** |
| 表单不能提交 | CSP `form-action 'none'`，加上沙箱没有 `allow-forms` | 6 种表单：GET/POST 到测试服务器（`form.submit()`、`requestSubmit()`、点击提交按钮）以及 GET/POST 到 `http://ipc.localhost/server_port`（`form.submit()`）：测试服务器**一个表单请求都没收到**，PDF 里都是原表单页（`pdftotext`：“form … 提交”）。`ipc.localhost` 由 Tauri 处理，看不到它有没有收到请求，只能从 PDF 是原页面判断导航没有发生 |
| 拒绝新窗口 | Tauri `on_new_window(Deny)`（wry 在 `NewWindowRequested` 里 `SetHandled(true)`） | `window.open()` 返回 `null`，测试服务器没收到新窗口的请求 |
| 拒绝下载 | Tauri `on_download(false)`，另外自己登记 `ICoreWebView2_4::DownloadStarting`：`SetCancel(true)` | 没有单独测试下载 |
| 拒绝权限请求 | `PermissionRequested`：一律 `COREWEBVIEW2_PERMISSION_STATE_DENY` | 定位回调错误码 1（拒绝），`Notification.requestPermission()` 得到 `denied` |
| 取消 HTTP 基本认证 | `ICoreWebView2_10::BasicAuthenticationRequested`：`SetCancel(true)` | 引用一张返回 401 + `WWW-Authenticate: Basic` 的图片，0.47 s 正常出 PDF，请求里没有 `Authorization` |
| 不启动外部程序 | `ICoreWebView2_18::LaunchingExternalUriScheme`：`SetCancel(true)` | `location.href = 'mailto:…'` 后正常出 PDF、没有启动邮件程序；但这次导航先被导航拦截挡住了，**没有确认这个事件本身触发过** |
| 关闭开发者工具、右键菜单、快捷键、缩放 | `AreDevToolsEnabled`、`AreDefaultContextMenusEnabled`、`Settings3.AreBrowserAcceleratorKeysEnabled`、`IsZoomControlEnabled` 设为 `false`（另有 Tauri `devtools(false)`） | 窗口不可见、不接收输入，**没有实际观察** |
| 关闭密码保存和自动填充 | `Settings4.IsPasswordAutosaveEnabled = false`、`IsGeneralAutofillEnabled = false` | 窗口不可见、表单也提交不了，**没有实际观察这两项设置的效果** |
| 页面脚本不能给宿主发消息 | `IsWebMessageEnabled = false`、`AreHostObjectsAllowed = false`；撤掉 Tauri/wry 的全部注入脚本（见下） | 文档里 `window.chrome` 存在但 `window.chrome.webview` 是 `undefined`，`chrome.webview.postMessage(…)` 和 `window.ipc.postMessage(…)` 都抛 `TypeError`；在一次调试构建里给宿主登记过 `WebMessageReceived` 记录器，整轮测试没有收到任何消息（记录器随后删除；那一轮里 `postMessage` 已经不存在，所以这只说明没有别的途径送达，没有单独验证“`postMessage` 存在但 `IsWebMessageEnabled = false`”时消息会被丢弃） |
| 导航固定在文档上 | Tauri `on_navigation`：只允许文档地址和加载前的检查页（`NavigationStarting` 里 `SetCancel`） | `location.href = 'file:///C:/Windows/win.ini'` 和跳到测试服务器后，PDF 里仍是原文档（`pdftotext` 是 “original”） |
| 被取消的导航不发请求 | `ICoreWebView2_22::AddWebResourceRequestedFilterWithRequestSourceKinds("*", DOCUMENT, ALL)`（与 wry 相同的登记方式，运行时没有 `_22` 时渲染失败）+ `WebResourceRequested`：文档类请求只放行本文档的地址，其余以 403 答复，不发往网络。403 响应在登记时建好，建不成渲染失败；处理函数里读请求类型或地址出错时按“拦下”处理，只有 `SetResponse` 本身失败时只能记日志（这类导航同时也被导航拦截取消） | 加这一项之前：`location.href` 跳到测试服务器、点击 `<a href>`，导航被取消但服务器**收到了 GET**。加上之后同样的文档，服务器收不到这两个请求；渲染照常。**只验证了顶层导航**：子框架（静态 `<iframe src>`、脚本插入的 `<iframe>`、改写空 iframe 的 `location`）指向测试服务器时服务器也没收到请求，但它们先被 CSP `frame-src 'none'` 挡住，没有到达这个过滤器，所以过滤器的子框架路径没有被测到 |

### Tauri 注入的脚本

Tauri 给每个网页视图注入 `__TAURI_INTERNALS__`（含 `invoke`、调用密钥所在的 IPC 代码）、`isTauri`、对话框插件对 `alert`/`confirm` 的替换等，wry 注入 `window.ipc`；在 Windows 上它们都是 `AddScriptToExecuteOnDocumentCreated` 脚本，对**所有**文档（包括 `http://prtdoc.<id>/`）执行，定义成不可删除、不可改写的属性，也不能靠文档自己的脚本先占位。最初实测文档里 `typeof __TAURI_INTERNALS__` 是 `object`，`chrome.webview.postMessage` 是 `function`，Tauri 对话框插件替换了 `confirm`（返回 Promise），文档还能改写 `window.fetch` 截获 Tauri IPC 的请求地址和请求头。

做法：WebView2 给同一网页视图里登记的脚本按顺序编号（实测 `"1"`、`"2"`……，每个渲染窗口里我们登记的那段空脚本都是 `"12"`）。加固时再登记一段空脚本拿到它的编号 N，然后 `RemoveScriptToExecuteOnDocumentCreated("1"…"N")`。因为这依赖观察到的编号规则，撤掉后先导航到一个固定的检查页（`data:text/html;…,<!doctype html><title>check</title>`），用 `ExecuteScript` 检查 `__TAURI_INTERNALS__`、`__TAURI__`、`ipc`、`isTauri` 四个全局对象都不存在，才加载文档；编号不是正整数或检查不通过时渲染失败。验证这个检查有效：临时去掉撤销步骤时，检查页上看到 `"object undefined object boolean"`，渲染按预期失败（500，当时的提示是「撤掉注入脚本后页面里仍有 Tauri 接口」；现在代码里的提示是「渲染窗口加固失败：检查页上仍有 Tauri 接口或原生的 window.print（…）」）。

撤掉之后文档里：`__TAURI_INTERNALS__`、`__TAURI__`、`ipc`、`isTauri` 都是 `undefined`，`__TAURI_INTERNALS__.invoke(…)` 抛 `TypeError`；`alert`/`confirm`/`prompt` 是浏览器原生的（被上面的对话框拦截处理）。渲染窗口本来就不在任何 capability 里，即使接口还在，调用也会被拒绝；撤掉是为了让文档完全接触不到，也看不到调用密钥。

## CSP 和网络（`DOCUMENT_CSP` 与 Linux 相同，Windows 另加沙箱）

本机测试服务器（`127.0.0.1`）只收到了 `<img>`、`new Image()` 的请求：

- `fetch`（rejected `TypeError`）、异步 XHR（`error`）、同步 XHR（抛 `NetworkError`）、`sendBeacon`（返回 `true`，但请求没有发出）、WebSocket（`error`，服务器没有收到升级请求）、`EventSource`（`error`）、`<a ping>`：**服务器都没有收到**。
- `file:///C:/Windows/win.ini`：同步 XHR 抛 `NetworkError`，`fetch` rejected，`<img>` 失败，`<iframe>` 被 `frame-src 'none'` 挡住；PDF 里没有本机文件内容。
- Agent 自己的接口 `http://127.0.0.1:17521/v1/ping`：同步 XHR 抛 `NetworkError`，`fetch` rejected。`<img src=…/v1/ping>` 会发出请求（CSP 的 `img-src http:` 允许），但脚本读不到响应，接口本身也需要令牌，与 Linux 相同。
- **与 Linux 不同的一点**：Tauri 在 Windows 上把自己的协议也映射成 `http://tauri.localhost/`（前端资源）和 `http://ipc.localhost/`（IPC），它们匹配 CSP 的 `http:`。实测文档可以用 `<script src="http://tauri.localhost/index.html">`、`<link rel=stylesheet href="http://tauri.localhost/">` 加载 Agent 自己的前端资源（`load` 事件触发）。这些资源随安装包公开，不含机密；IPC 需要 `fetch` POST（被 `connect-src 'none'` 挡住），`<img src="http://ipc.localhost/…">` 失败，而且注入脚本已撤掉、`postMessage` 不可用、渲染窗口没有 capability。所以目前判断无害，但这是 Linux 上没有的暴露面。

## 剩余风险

1. **代替网页读取内网和本机上的图片、样式表**：与 Linux 相同（见 `html-to-pdf-linux.md` 的“遗留风险”）。没有测试 Chromium 的“本地网络访问”限制会不会挡住内网地址：实测从 `http://prtdoc.<id>` 加载 `http://127.0.0.1:…` 的图片是成功的。
2. **被取消的导航曾经仍把请求发出去（已用 `WebResourceRequested` 堵上）**：最初只靠 `NavigationStarting` 取消导航时，文档里 `location.href = 'http://127.0.0.1:…/hit?via=nav'` 或点击 `<a href>`，测试服务器**收到了 GET 请求**，导航随后才被取消（打印的仍是原文档）。看起来 WebView2 在 `NavigationStarting` 的处理结果回来之前就开始了请求；原因没有查清。这是一条**不受 CSP 管的通道**（导航不受 `img-src`、`connect-src` 等约束），以后收紧 `img-src` 也关不掉它。现在另外拦截文档类请求，只放行本文档的地址，其余以 403 答复、不发往网络；实测同样的文档服务器不再收到请求（顶层导航；子框架先被 `frame-src 'none'` 挡住）。这依赖 WebView2 对每个文档请求都先触发 `WebResourceRequested`（见“没有验证的事项”）。另外，对 wry 自己处理的主机（`prtdoc.*`、`tauri.*`、`ipc.*`），wry 的处理函数随后异步调用 `SetResponse`，可能盖掉我们的 403：被取消的导航指向这些地址时，请求会到达 Tauri 在进程内的处理函数（对 `ipc.localhost` 的 GET 得到 405，对 `tauri.localhost` 得到公开的前端资源，对别的文档 id 得到 404；这是按 wry 和 Tauri 的实现推断的，没有实测），但不会发往网络，导航本身也已被取消。
3. **注入脚本按编号撤掉依赖观察到的行为**：WebView2 文档没有承诺脚本编号是从 1 开始的整数。编号不是 1–1000 的整数、或撤掉后检查页上仍有 Tauri 接口时渲染失败（不会在仍有 Tauri 接口的窗口里加载文档），不会静默降级；升级 WebView2 Runtime 或 Tauri/wry 后需要重新确认。如果编号方式变了，后备方案是不经过 Tauri 窗口，自己创建并托管一个 `ICoreWebView2Controller`（自己的隐藏窗口、环境和 `WebResourceRequested` 文档分发），这样根本没有注入脚本，代价是不能再用 Tauri 的自定义协议和窗口管理。
4. **WebView2 配置目录的清理**：每次渲染留下约 0.8 MB 的 `WV2Profile_<id>` 目录，渲染结束后在后台删除；只要还有别的渲染在进行，浏览器进程就占着它。连续不断有并发渲染时，目录会一直积累到空闲或下次启动（启动后首次渲染前整体清空）。
5. **`@page { size: landscape }` 会让纸张宽高互换**（见上）。
6. **设置窗口的浏览数据不受 `PRT4WEB_HOME` 影响**：测试时打开的设置窗口用的是 `%LOCALAPPDATA%\io.github.if0rget.prt4web\EBWebView`（Tauri 的默认位置）。渲染窗口不受影响（在 `PRT4WEB_HOME\cache\render` 下）。

## 没有验证的事项

- 渲染进程的沙箱是否真的生效（只看了命令行没有 `--no-sandbox`）。
- 客户端证书请求被取消、静音（没有对应的测试环境；只确认了登记和设置调用成功）。
- 页面脚本在 `window.print` 被换掉之前就拿到原生函数的可能：文档创建脚本先于页面脚本执行，实测各种子框架里都已换掉；沙箱作为第二层，没有单独构造“只有沙箱生效”的情形来验证它挡住打印界面。
- `LaunchingExternalUriScheme`、`DownloadStarting` 处理函数本身是否触发（相关的导航先被导航拦截挡住，没有构造只会触发它们的场景）。
- 开发者工具、右键菜单、快捷键、密码保存的关闭效果（窗口不可见，没有交互）。
- `http://prtdoc.<id>` 这个主机名会不会触发 DNS 查询（请求被 `WebResourceRequested` 拦截，没有抓包确认）。
- 导航请求在取消前发出的确切原因（已用 `WebResourceRequested` 挡住，原因本身没有查）。
- WebView2 是否对**每个**文档请求都先触发 `WebResourceRequested`：拦截被取消导航的请求依赖这一点；实测顶层导航成立，WebView2 文档没有说明例外，子框架路径没有被测到（先被 `frame-src 'none'` 挡住）。
- 发布版（release）构建；只测了调试版。
- 其他 Windows 版本和 WebView2 Runtime 版本（只测了 26300 / 158.0.4370.61）。
- **最低 WebView2 Runtime 版本**：文档请求过滤必须用 `ICoreWebView2_22`（`AddWebResourceRequestedFilterWithRequestSourceKinds`），还用到 `ICoreWebView2_18`、`ICoreWebView2_8`。运行时没有这些接口时渲染失败（拒绝渲染，不会不加固就渲染）。具体从哪个 Runtime 版本起提供 `_22`，本地能查到的只有 webview2-com-sys 的绑定和 SDK 版本说明，没有确认，这里不写数字；只验证过 158.0.4370.61。
- 长时间、大量并发渲染下配置目录的积累程度。
