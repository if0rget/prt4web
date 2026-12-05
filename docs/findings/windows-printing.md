# Windows 上用 PDFium 把 PDF 打到打印机：验证结论

验证日期：2026-12-05
环境：Windows 11 家庭版 26300（`ver`：10.0.26300.10075），rustc 1.100.1，windows crate 0.62.2，PDFium（bblanchon/pdfium-binaries，`vendor/pdfium/win-x64/VERSION`：160.0.8193.0）。
打印机：只用了 `Microsoft Print to PDF`（驱动 `Microsoft Print To PDF`，端口 `PORTPROMPT:`），通过 `DOCINFOW.lpszOutput` 输出到临时目录。**没有在任何真实打印机上打印过。**

## 结论

**可行，但只在虚拟打印机上证明过。** 用 PDFium 的 `FPDF_RenderPage`（带 `FPDF_PRINTING | FPDF_ANNOT`）把 PDF 页面直接画到打印机 DC，在 `Microsoft Print to PDF` 上：纸张、方向、页数、份数都对，黑色方块的位置误差 ≤ 0.1 mm（测量分辨率 0.1 mm），没有缩放，没有转成位图，50 次打印后 GDI 对象数不变。

两点与原计划不同，需要知道：

1. **文字被画成字形轮廓（矢量路径），不是 PDF 文字。** 输出里没有字体资源，也没有位图。见下文“文字是轮廓”。
2. **`Microsoft Print to PDF` 不接受自定义纸张。** 请求 100×150 mm 时驱动给的是 A4（210×297 mm），我们按规则 1:1 从左上角画，内容没有缩放。

## 采用的做法

1. 先解析打印机名（`spooler::resolve`）；未知打印机在这里失败，不创建任何 GDI 对象（测试里比较了 `GetGuiResources` 前后一致）。
2. 加载 PDFium，读出页数和每页尺寸。PDF 无效时返回 `Io` 错误，不产生打印任务。
3. `spooler::devmode_for`：`OpenPrinterW` → `DocumentPropertiesW` 取默认 DEVMODE → 请求 A4（210×297，任一方向，容差 0.5 mm）时设标准纸张编号 `DMPAPER_A4` 并清掉 `DM_PAPERWIDTH | DM_PAPERLENGTH`（驱动退回默认纸张时美国区域常是 Letter，所以 A4 不靠自定义尺寸）；其他尺寸设 `DMPAPER_USER`、`dmPaperWidth`=短边、`dmPaperLength`=长边（0.1 mm）；然后设 `dmOrientation`（宽 > 高为横向）、`dmCopies`（1–999，>1 时 `DMCOLLATE_TRUE`）→ `DocumentPropertiesW(DM_IN_BUFFER | DM_OUT_BUFFER)` 让驱动校正（不弹界面）。
   - 实际纸张不靠解读 `dmPaperSize/Width/Length`（各家驱动写法不同），而是用校正后的 DEVMODE 建一个信息上下文（`CreateICW`，不产生任务），读 `PHYSICALWIDTH/HEIGHT` 和 `LOGPIXELSX/Y` 换算成 mm；与请求相差超过 0.5 mm 记为 `custom_size_accepted = false`，沿用驱动的纸张，不报错。打印时用真正打印的 DC 再量一次，不同就在任务结果的 `warning` 里写明“请求的、实际用的、内容按 1:1 打印”（`placement::paper_mismatch`）。
   - 份数交给驱动的条件：校正后 `dmCopies` 等于请求，并且（文档多于一页时）驱动保留了 `DM_COLLATE` + `DMCOLLATE_TRUE`。否则把 DEVMODE 里的份数改成 1、逐份改成 `DMCOLLATE_FALSE`，交驱动重新校正并确认份数确实是 1（驱动不肯就让任务失败，不冒险打出“份数 × 份数”），由我们把整份文档重复画 `copies` 遍，保证多页多份的顺序是 1,2,1,2，绝不是 1,1,2,2（判断是纯函数 `repeat_ourselves`，有单元测试）。
4. `CreateDCW` → `StartDocW`（返回的任务号就是 `print_pdf` 的返回值）→ 每页 `StartPage` → 渲染 → `EndPage` → `EndDoc`。DC、文档、页面都是 RAII 守卫（`windows/gdi.rs`）：文档没有 `finish()` 就被丢弃时 `AbortDoc`。
   撤销：任务表打印超时时设置撤销标志（`CancelFlag`），后端在开始文档前、每页（含我们重复的每一份）开始前、`EndDoc` 前检查，已撤销就返回 `Cancelled`，文档被 `AbortDoc` 丢弃。实测（`Microsoft Print to PDF`，测试钩子在第 1 页画完后撤销）：返回 `Cancelled`，任务从队列消失，3 秒内没有输出文件。卡在系统调用里（驱动、`EndDoc`、保存对话框）时要等它返回才会检查。
5. 位置：页面矩形 = 起点 `(-PHYSICALOFFSETX, -PHYSICALOFFSETY)`，宽高 `round(pt / 72 × LOGPIXELSX/Y)`（`crate::placement`，纯函数，三个平台都跑单元测试，覆盖非零偏移和 X/Y 不同的 DPI）。不缩放到纸张，也不缩放到可打印区域；页面比纸大时超出部分被裁掉。
6. PDFium 锁只在画每一页时持有，每页重新从内存打开一次文档。理由：`StartPage` / `EndPage` / `EndDoc` 会走后台打印服务和驱动，可能很慢（实测 `EndDoc` 在 `Microsoft Print to PDF` 上 0.5–0.9 s），持锁跨越整份文档会让其他 PDFium 用户（如预览）一起等。
   代价不小：每页都要重新解析交叉引用表、页面树和该页的资源（字体、图片等）；由我们重复份数时还要再乘以份数。页数多、资源大的文档会明显变慢（没有测过大文档）。
   **待做的更好做法**：让 PDFium 文档句柄不绑定在锁守卫的生命周期上（由我们拥有、只在持锁时使用），整个任务只打开一次文档，每页只取一次锁画这一页。

### 取整误差

`FPDF_RenderPage` 只接受整数像素。起点是驱动给的整数偏移，没有误差；宽高四舍五入，误差不超过半个像素，等效于整页最多 0.5 像素的伸缩：

| 分辨率 | 半个像素 |
| --- | --- |
| 203 dpi（常见热敏机） | 0.063 mm |
| 300 dpi | 0.042 mm |
| 600 dpi（`Microsoft Print to PDF`） | 0.021 mm |

## 实测结果（`Microsoft Print to PDF`，600×600 dpi，物理偏移 0,0）

| 测试 | 结果 |
| --- | --- |
| A4 单页（中文文字 + 二维码） | 输出 1 页，210.02×297.01 mm |
| 文字 | 输出里 **0 个字体、0 张图片**；内容流只有路径和填充（`m` 174、`l` 652、`c` 292、`h` 174、`f` 23、`f*` 21、`rg` 44、`cm` 24）；整页 7500 字节。输入里是两个嵌入的 Type0 字体（Segoe UI、Microsoft YaHei UI 子集） |
| 位置：(20, 30) mm 处 40×10 mm 黑块 | 输出栅格化（10 像素/mm）后包围盒左 19.90、上 29.90、宽 40.10、高 10.10 mm（输入同法测得 20.00/30.00/40.00/10.00） |
| 横向 A4（297×210） | 输出 297.01×210.02 mm，宽 > 高；黑块 19.90/29.90/40.10/10.10 mm |
| 自定义 100×150 mm | `custom_size_accepted = false`，驱动给 A4（4961×7016 像素 = 210.0×297.0 mm）；输出 A4 页，(10,10) 处 20×20 mm 方块测得左 10.00、上 10.00、宽 20.10、高 20.10 mm，**没有缩放** |
| 三页 | 输出 3 页，各页方块分别在 y = 19.90 / 69.90 / 119.90 mm（期望 20/70/120），页序正确 |
| 两份 | 驱动保留 `dmCopies = 2`（`copies_by_driver = true`），但**没有保留逐份**（`collate_by_driver = false`）；单页文档交给驱动，输出 2 页。按规则，在这台打印机上打多页多份时会由我们自己重复整份文档 |
| 两页文档打两份（正常路径，不用钩子） | 驱动保留份数、不保留逐份，于是由我们把份数改成 1 并重新校正（校正后确认为 1），再画两遍：输出正好 4 页，方块依次在 y = 19.90 / 69.90 / 19.90 / 69.90 mm，即 a,b,a,b。**在 `Microsoft Print to PDF` 上，任何多页多份的任务都走这条路径** |
| 用钩子强制画两遍（份数为 1） | 输出 4 页，每页子路径数 1,2,1,2 |
| 未知打印机 | `PrinterNotFound`，GDI 对象数不变，无输出文件 |
| 无效 PDF | `Io("不是可用的 PDF：文件格式不对或已损坏（PDFium 错误码 3）")`，在开始任务之前失败，无输出文件 |
| StartDoc 之后失败（测试钩子在第 2 页开始前注入错误） | 返回该错误；`AbortDoc` 后任务在约 0.4 s 内从队列消失（`GetJobW` 查不到），3 s 后仍无输出文件 |
| GDI 句柄 | 预热一次后连续打印 50 次：GDI 对象 8 → 8（之后 10 遍里也都是 0 增量，50 次用时 62–71 s） |
| 单次耗时 | 解析打印机约 20–40 ms；`devmode_for` 约 140–550 ms（首次慢）；建 DC 约 70–100 ms；`StartDocW` 约 220 ms；画页约 35–55 ms；`EndDoc` 约 0.55–0.9 s。`EndDoc` 返回后输出文件已经写好 |
| 连续 10 遍完整测试 | 10/10 全部通过（每遍 10 个测试，78–88 s）；每遍的 `no_gdi_handle_leak` 前后 GDI 对象都相同（8→8 或 9→9），各次测量的位置数值完全一致 |

黑块包围盒比输入大 0.1 mm（每边 0.05 mm 左右）：输出经过 600 dpi 的 GDI 路径再被栅格化，边缘的抗锯齿像素被阈值算进去了，属于测量误差量级，远小于 1 mm 的要求。

### 文字是轮廓

PDFium 往打印机 DC 画文字时默认把字形转成路径（只有调用实验性的 `FPDF_SetPrintTextWithGDI` 并且系统里装有同名字体时才会用 GDI 文字；我们的 PDF 用的是嵌入的子集字体，系统里一般没有）。结果：

- 好处：与字体是否安装无关，打印结果与预览一致；仍是矢量，在任何分辨率下边缘都由打印机按自己的分辨率栅格化，不会像先转位图那样发虚。
- 代价：输出不能选中/搜索文字（对纸质打印无影响）；文字很多的页面，打印数据比真正的文字大。打印机自带字体、驱动的“字体替换”等功能用不上。
- 原计划的测试 `output_keeps_text_as_text`（断言有字体资源）因此改为 `output_is_vector_not_bitmap`：页面以及任意层级的 Form XObject 里都没有位图（Image XObject 和内嵌图片 `BI` 都为 0），有矢量填充，文字区域确实画出了内容；同时打印字体数量。也就是说，我们验证的是“矢量、不是整页位图”，不是“文字仍是文字”。

## 没有验证的（重要）

本机只用了 `Microsoft Print to PDF` 这一台虚拟打印机，以下全部**没有验证过**：

- **任何真实打印机。** 没有打过一张纸。
- **文字清晰度**：轮廓文字在激光机、热敏机上的实际效果，尤其是小字号（6–8 pt）中文在 203 dpi 热敏机上。
- **不可打印边距的校正**：`Microsoft Print to PDF` 的 `PHYSICALOFFSETX/Y` 都是 0，所以“起点移到 `(-PHYSICALOFFSETX, -PHYSICALOFFSETY)`”这一步在真机上是否让内容正好落在纸张物理左上角，只有纯函数单元测试，没有实物证明。被不可打印边距裁掉的内容是否符合预期也没看过。
- **自定义纸张**：热敏标签机通常接受自定义纸张（或有 100×150 等预设），但驱动是否接受 `DMPAPER_USER`、是否会自动旋转、是否有自己的“缩放到纸张”选项覆盖我们的设置，都没验证。宽大于高的尺寸（如 100×60 mm 标签）现在按“宽 60、长 100、横向”请求，而标签机驱动通常把纸定义为“宽 × 走纸长度”的纵向纸，可能因此打转 90°（审查时的推断，见待办事项“高”）。
- **驱动处理份数**：只看到 `Microsoft Print to PDF` 保留 `dmCopies`。驱动声称接受份数却实际只出一份的情况我们发现不了。“由我们重复”的路径只在 `Microsoft Print to PDF`（多页多份，因不保留逐份）上实测过，没有在真实打印机上走过。
- **把份数藏在驱动私有区的驱动**：我们只读写 DEVMODE 的公共字段 `dmCopies` / `dmCollate`。有的驱动把份数另存在 DEVMODE 末尾的私有数据里（`dmDriverExtra` 部分），改公共字段可能不生效；我们在改成 1 后会重新校正并检查公共字段，但私有区里的份数检查不到，这类驱动没有测过。
- **逐份打印（collation）**：从没观察过驱动对多页多份的实际出纸顺序。`Microsoft Print to PDF` 的两份测试是单页文档；驱动“保留了 `DMCOLLATE_TRUE` 却按 1,1,2,2 出纸”的情况我们发现不了。
- **非 ASCII 和网络打印机名**：只用过 `Microsoft Print to PDF` 这个本地 ASCII 名字走 `wide()` → `OpenPrinterW` / `DocumentPropertiesW` / `CreateICW` / `CreateDCW`。中文名的打印机（如“财务室打印机”）、共享到网络上的打印机（`\\server\打印机`，UNC 名，通过 `PRINTER_ENUM_CONNECTIONS` 列出）都没有试过。
- **脱机、缺纸、卡纸、网络打印机断开**：`StartDocW` 通常仍成功（任务进入队列），返回任务号；没有实测。
- **`print_pdf` 不带输出文件的路径**：对 `Microsoft Print to PDF` 这类端口为 `PORTPROMPT:` 的打印机会弹系统保存对话框（系统行为，不拦截）；为了不在桌面上弹窗，这条路径没有在任何打印机上跑过，只有“未知打印机被拒绝”在创建 DC 之前就返回。
- **非 600 dpi、X/Y 分辨率不同的设备**：只在纯函数测试里覆盖。
- **很大的文档**（上百页、大图）的耗时和内存。

### 留给人工的验证步骤

准备一台激光打印机和一台热敏标签打印机（203 dpi），各执行：

1. 打印 A4（激光）或 100×150 mm（热敏）测试模板：模板里在 (10, 10) mm 和 (20, 30) mm 处各画一个黑色实心矩形，四角各画一条到纸边的细线，并有 6 pt、8 pt、12 pt 的中英文文字和一个二维码、一个 Code128 条码。
2. 用尺子量黑块左上角到纸张左边、上边的距离，应在 1 mm 以内；量黑块尺寸，应在 0.5 mm 以内（不缩放）。
3. 看四角细线被裁掉多少，记录驱动报告的 `PHYSICALOFFSETX/Y`（可在测试里打印 `spooler::device_info(打印机名, &choice.devmode)`，它只建信息上下文，不会产生任务），确认裁掉的宽度与之相符。
4. 用手机扫二维码和条码；看 6 pt 中文是否可辨认。
5. 热敏机上记录 `custom_size_accepted` 和实际纸张；如果驱动不接受，记录它给出的纸张，以及内容是否仍从左上角 1:1 开始。
6. 打 3 份，确认出纸 3 张；用一份 2 页的文档打 2 份，确认出纸顺序是 1,2,1,2（记录驱动是否保留了 `DMCOLLATE_TRUE`，即 `collate_by_driver`）。
7. 脱机状态下提交一次，确认返回任务号并在恢复后出纸。
8. 把其中一台打印机改成中文名（如“测试打印机”）再打一次；再从另一台电脑以网络共享方式连接（`\\主机名\共享名`，共享名含中文）打一次，确认列表、解析、打印都正常。

## 测试怎么跑

```
scripts/win.sh cargo test -p prt-print --test windows_print_to_pdf -- --ignored --nocapture
scripts/win.sh cargo test -p prt-print --lib -- --include-ignored --nocapture
```

需要先 `pnpm fetch:pdfium`。测试只打到 `Microsoft Print to PDF`，输出到临时目录；每个测试打印前都断言解析出的打印机名正是它。测试文件内用互斥锁串行，不依赖 `--test-threads=1`。输出文件最多等 30 秒；超时时只取消我们自己的任务号（`SetJobW` + `JOB_CONTROL_DELETE`），不清空队列。

## CI 覆盖什么

GitHub Actions 的 `windows-latest` 运行机上自带 `Microsoft Print to PDF`（“列出打印机”步骤能看到；“确认 Microsoft Print to PDF 存在”步骤在它缺失时会尝试启用，仍没有则让任务失败，不会跳过）。Windows 任务因此在 CI 里真实跑：

- `windows_spooler`、`windows_print_to_pdf`（`--ignored`）和 prt-print 的两个 `#[ignore]` 库测试：真实 winspool/GDI + PDFium，只打到 `Microsoft Print to PDF`，输出到临时文件；
- 调试版 Agent + `scripts/ci-e2e.ps1`：启动 Agent，经 WebView2 把中文 HTML 和模板预览成 PDF 并检查纸张尺寸，再 `GET /v1/printers`；脚本不提交任何打印任务；
- NSIS 安装包静默安装到临时目录，检查 `pdfium.dll` 在安装目录里，再卸载。

CI 不覆盖：真实物理打印机出纸、托盘/授权弹窗/设置页、开机自启、SmartScreen。

### CI 暴露的问题：默认纸张不是 A4

运行机是美国区域，`Microsoft Print to PDF` 的默认纸张是 Letter（215.9×279.4 mm）。驱动不接受自定义纸张（见上文规则 2），退回默认纸张，于是请求 A4 时输出的是 Letter 页，`a4_template_prints_one_page_at_a4` 和 `landscape_a4_prints_landscape` 失败。开发机是中文区域，默认就是 A4，所以之前没发现。修复：请求尺寸是 A4（210×297 mm，容差 0.5 mm，不分方向）时用标准纸张编号 `DMPAPER_A4`，不依赖默认值。其他非自定义的标准纸张（Letter、A5 等）仍走自定义纸张路径，在驱动不接受时会退回默认纸张；这条已知限制仍然存在。
