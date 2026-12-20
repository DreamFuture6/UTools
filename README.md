<div align="center">
  <img src="assets/icon.png" width="80" height="80" alt="UTools 图标">
  <h1>UTools</h1>
  <p><strong>轻量简约的桌面效率工具</strong> · Rust + Slint</p>
  <p>截图标注 · 滚动长截图 · 桌面贴图 · 离线 OCR · 录音 · 区域录屏 · 拖拽区 · 右键手势</p>
  <p>
    <a href="https://github.com/DreamFuture6/UTools/releases"><strong>下载 Windows 版</strong></a> ·
    <a href="#快速上手">快速上手</a> ·
    <a href="#使用指南">使用指南</a> ·
    <a href="#从源码构建">从源码构建</a> ·
    <a href="https://github.com/DreamFuture6/UTools/issues">反馈问题</a>
  </p>
</div>

![截图工具栏，包含标注、文字识别、长截图、录屏、贴图、复制和保存](assets/capture-toolbar.png)

UTools 常驻系统托盘。按 <kbd>F1</kbd> 框选屏幕区域，在原处标注、提取文字、贴图、录音或录屏。按 <kbd>F4</kbd> 唤出[拖拽区](#拖拽区)，跨窗口暂存和传递文件与文字。Windows 版只需一个可执行文件，录屏组件按需加载，OCR 模型默认在每次识别后释放内存。

> [!NOTE]
> **当前版本仅在 Windows 上测试过。** 跨平台适配仍在进行，Linux（X11）和 macOS 已有部分实现，欢迎从源码构建并反馈。智能吸附、录音、区域录屏、全局鼠标手势、自定义全局热键、边缘滚动、触发角、OCR 模型自动下载和应用内更新目前仅适用于 Windows。

## 快速上手

从 [GitHub Releases](https://github.com/DreamFuture6/UTools/releases) 的 **Assets** 下载 `UTools.exe`，放到可写目录中直接运行。启动后默认不打开主窗口，右键托盘图标即可打开「配置」或退出。

| 默认快捷键 | 操作 |
| --- | --- |
| <kbd>F1</kbd> | 框选截图，按 `Ctrl+C` 复制，或按鼠标中键固定到桌面 |
| <kbd>F2</kbd> | 恢复最近关闭的贴图，连续按可依次找回更早的贴图 |
| <kbd>Shift</kbd> + <kbd>F2</kbd> | 关闭所有贴图，保留历史记录 |
| <kbd>F3</kbd> | 框选文字，松开鼠标即开始识别 |
| <kbd>F4</kbd> | 在鼠标位置打开拖拽区，再按一次关闭 |

可在任意显示器上框选，单个选区不能跨屏。要修改快捷键，在「配置 → 快捷键」中点击按键框并输入新组合，按 `Esc` 可取消编辑。

## 使用指南

### 截图、长截图与贴图

- **智能吸附**　按 F1 后单击选中窗口，拖动可自由框选。在「配置 → 截图 → 智能吸附」中可改为选中元素或关闭吸附。
- **识别二维码**　框选完整二维码，点击「识别二维码」，识别成功后内容会自动复制到剪贴板。
- **标注截图**　用矩形、椭圆、箭头、画笔、文字和序列号标记重点，也可以添加水印、马赛克或模糊效果。截图、长截图和贴图均可保存为 PNG、无损 WebP、JPG、BMP 或单页 PDF。
- **截取长页面**　框选可滚动的内容，点击「长截图」，选择垂直或水平方向后手动滚动。侧边预览实时更新，可裁剪两端后复制、保存或贴图。若预览边框变橙，试着滚回已捕获的区域重新匹配。
- **对照参考图**　将选区固定到桌面，拖到合适的位置，用滚轮缩放。右键菜单中的「关闭」保留记录，「销毁」同时删除记录。

<details>
<summary>截图、取色和贴图的常用操作</summary>

| 场景 | 默认操作 | 效果 |
| --- | --- | --- |
| 框选 | 按住 `Alt` | 指针以原速度的 1/5 移动，便于对齐像素 |
| 取色 | `Shift` / `C` | 切换 HEX 与 RGB / 复制当前颜色值 |
| 标注 | `Ctrl+Z` / `Ctrl+Enter` | 撤销标注 / 完成文字输入 |
| 截图 | `Ctrl+C` / `Ctrl+S` | 复制 / 另存为 |
| 贴图 | 滚轮 / `Ctrl` + 滚轮 | 缩放 / 调整透明度，按住 `Shift` 可精调 |
| 贴图 | 右键 | 复制、保存、关闭或销毁 |
| 截图或贴图 | `Esc` | 取消截图或关闭当前贴图 |

</details>

### 离线文字识别

按 <kbd>F3</kbd> 框选图片、视频或文档中的文字。识别层默认透明，可以直接在原画面上拖选字符，也可以从空白处框选多行，再按 `Ctrl+C` 复制。工具栏可切换文字显示，点击「复制全部」会在复制成功后关闭窗口。

识别由 [qppocr](https://github.com/qinwenhui/qppocr) 在本机完成，截图不会上传。Windows 首次使用时会询问是否下载约 30.65 MB 的模型。下载后会继续识别当前选区，以后可离线使用。

<details>
<summary>手动安装模型与调整性能</summary>

离线部署或在 Linux、macOS 上尝试 OCR 时，将仓库中的 [assets/ocr](assets/ocr) 复制到**可执行文件所在目录**，保留下列结构。使用 `cargo run` 调试时，目标目录为 `target/debug/assets/ocr/`。

```text
assets/ocr/
├── cls.onnx
├── dict.txt
└── small/
    ├── det.onnx
    └── rec.onnx
```

「配置 → 性能」中的「OCR 模型自动卸载」只释放内存，保留模型文件。频繁识别时可关闭此选项，加快下次识别。推理线程数可设为 1～6，默认 4，重启后生效。

</details>

### 录音

按 <kbd>F1</kbd> 框选后点击录屏按钮左侧的「录音」。在置顶窗口中选择电脑音频、麦克风或两者混录。录音时可查看时长和电平，支持暂停、继续和重录。结束后保存为 M4A（AAC），取消保存后仍可再次保存。

### 区域录屏

按 <kbd>F1</kbd> 框选后点击「录制屏幕」。可选 5、16、24、30 或 60 FPS，电脑音频和麦克风可分别开启。录制结束后在原选区预览，拖动时间轴两端即可裁剪。导出 MP4 时可调整倍速（0.2×～4.0×）和画质（六档）。

![录屏预览工具栏，可调整裁剪范围、播放倍速和导出画质](assets/record-preview-toolbar.png)

### 拖拽区

在 Windows 上，按 <kbd>F4</kbd> 把文件或选中的文字拖入网格。切换到目标窗口后，再把条目拖到支持拖放的输入框、聊天窗口或上传区域。也可以在「配置 → 其它功能 → 拖拽区」开启「快速唤起」，拖动文件时快速来回晃动鼠标即可打开。

| 操作 | 效果 |
| --- | --- |
| 同时拖入多个文件，或把文件叠放到另一文件上 | 合并为文件组，悬停可预览前 10 个文件名 |
| 双击条目 | 编辑文字、打开文件或查看组内文件 |
| 拖到空格或条目两侧 | 移动或调整顺序。重复拖入同一条目时，已有条目移到新位置 |
| 拖到底部移除区 | 移除单个条目。长按移除区 1 秒，进度填满后清空全部，提前松开可取消 |

拖拽区只在内存中保存文字和文件路径。**关闭窗口后保留，退出 UTools 后清空**。移除条目不会删除原文件。网格默认 3 × 3，行列数可分别设为 2～10，缩小网格时超出容量的条目会被移除。

> [!NOTE]
> 请以普通权限启动 UTools，以便从资源管理器等普通窗口拖入文件。需要在管理员窗口中使用手势和热键时，可同时开启「配置 → 通用 → 增强权限兼容」。

### 右键手势与自定义功能

按住右键划动，松开执行。默认上划复制、下划粘贴、左划后退、右划前进，停顿 800 毫秒取消。全屏时或在贴图、拖拽区上不会触发手势。

在「配置 → 全局鼠标」中，可为 28 种内置手势绑定通用动作，也可以给一组程序单独设置动作。例如，只在浏览器中用某个手势复制网址，在其他程序中保留它原来的用途。

在「配置 → 快捷键 → 全局热键」中可为动作绑定组合键。在「配置 → 其它功能」中可设置屏幕边缘滚轮、中键及四角触发的动作。

多屏使用时，「亮度加」和「亮度减」只调节触发位置所在的显示器。例如，将亮度指令绑定到屏幕边缘滚轮，即可在各屏边缘分别调节。外接显示器需支持并开启 DDC/CI。

<details>
<summary>为浏览器添加「复制网址」手势</summary>

1. 打开「特定动作 → 新建分组」，填写分组名称，通过「从窗口添加」选择浏览器并保存。
2. 点击「添加动作」，选择空闲手势，名称填入「复制网址」。
3. 切到「代码」，粘贴下方指令并保存。也可以在「UI」中逐条添加指令。

```json
[
  ["SendKeys", "Ctrl+L"],
  ["Delay", 100],
  ["SendKeys", "Ctrl+C"],
  ["SendKeys", "Esc"]
]
```

手势以按下右键时所在的窗口为准。UTools 先检查「排除程序」，再查找第一个包含该程序的分组。如果该组没有启用对应手势，就使用通用动作。排除规则可写程序名 `Code.exe`，也可用 `Code.exe|设置` 只排除标题含“设置”的窗口。

[手势图例](assets/mouse-gestures.png) · [从窗口添加](assets/group-picker.png) · [通用动作](assets/mouse-actions.png)

</details>

<details>
<summary>手势指令速查与窗口限制</summary>

每个动作包含一条或多条指令，按数组顺序执行。每条指令的第一个元素是指令名，后面是参数。

| 指令 | 参数 |
| --- | --- |
| `SendKeys` | 按键或组合键，如 `Ctrl+Shift+T` |
| `Text` / `Delay` | 输入文字 / 等待毫秒数 |
| `Execute` | 程序或文件路径，第三个元素可填启动参数 |
| `OpenUrl` | HTTP 或 HTTPS 网址 |
| `Window` | `Maximize`、`Minimize`、`Restore`、`Close`、`Pin`（置顶）、`Top`（切换置顶）、`TaskView`、`Switch` |
| `Internal` | `Capture`、`OCR`、`Reopen`、`CloseAll`、`Settings`、`Exit` |
| `System` | `VolumeUp`、`VolumeDown`、`Mute`、`BrightnessUp`、`BrightnessDown`、`Lock`、`Sleep`、`Shutdown`、`Restart` |

直接调整窗口的指令会跳过桌面、任务栏、托盘和开始菜单等系统界面。普通文件夹窗口仍可操作。任务视图（`Win+Tab`）与切换窗口（`Alt+Tab`）不受这项限制。

Windows 下开启「增强权限兼容」后，系统会请求授权，同一个 UTools.exe 会启动一个只负责输入的辅助进程。主程序、拖拽区和通过手势打开的程序仍以普通权限运行。取消授权或辅助进程退出后，手势和热键会恢复普通权限。关闭开关或退出 UTools 时，辅助进程随之退出。

</details>

## 配置与数据

右键托盘图标打开「配置」，可选择浅色、深色或跟随系统，调整主题色、辅助线、像素放大镜和开机自启。长截图提供低、中、高三档性能设置，档位越高，采集越频繁。三档均保留原始分辨率。

<p align="center">
  <img src="assets/settings.png" width="48%" alt="外观模式、主题颜色与开机自启">
  <img src="assets/performance.png" width="48%" alt="长截图性能、OCR 模型和推理线程设置">
</p>

| 程序目录下的路径 | 用途 |
| --- | --- |
| `settings.json` | 偏好设置、快捷键和手势。可通过「导出 / 导入」迁移，不包含贴图和模型 |
| `cache/` | 贴图与索引。默认保留最近关闭的 100 张，可在「配置 → 截图」中调整为 10～200 张。调低上限会删除超出的最早记录 |
| `assets/ocr/` | 本地 OCR 模型与字典 |

Windows 版启动时会检查 GitHub 发布版本（含预发布版），发现新版本时通过系统通知提醒。在「配置 → 关于」点击「立即更新」并确认后，可在该页查看下载进度。更新完成后程序会自动重启并发送系统通知。

本文以当前源码为准，已发布版本的功能可能有所不同。

## 从源码构建

安装 Rust 稳定版，Windows 使用 MSVC 工具链。Linux 当前使用 X11，暂不支持原生 Wayland。克隆仓库后，在项目根目录运行以下命令。

```bash
cargo run --locked
cargo test --locked
```

在 Windows 上构建单文件版本，产物为 `target/release/UTools.exe`。程序内嵌界面资源，OCR 模型按需下载。

```powershell
cargo rustc --release --locked --bin UTools -- -C target-feature=+crt-static
```

常规测试跳过联网用例。要验证 Windows 上的模型下载和识别，可运行 `cargo test --locked --bin UTools ocr::models::download_and_recognize -- --ignored`。

欢迎通过 [Issues](https://github.com/DreamFuture6/UTools/issues) 反馈问题。请附上系统版本、UTools 版本和复现步骤。涉及多屏时，请注明显示器排列与缩放比例。

## 致谢与许可

界面基于 [Slint](https://github.com/slint-ui/slint)，截图使用 [XCap](https://github.com/nashaofu/xcap)，文字识别使用 [qppocr](https://github.com/qinwenhui/qppocr)，手势算法参考 [$1 Recognizer](https://depts.washington.edu/acelab/proj/dollar/)。

[DreamFuture6](https://github.com/DreamFuture6) · [GNU GPL v3](LICENSE)
