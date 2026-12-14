# UTools

用 Rust 和 Slint 开发的轻量桌面工具，集成截图标注、长截图、贴图、本地文字识别、区域录屏和鼠标手势。主要面向 Windows。

![截图工具栏](assets/capture-toolbar.png)

## 快速开始

将 `UTools.exe` 放在可写目录中运行。程序常驻系统托盘，右键托盘图标可打开配置或退出。

| 快捷键 | 操作 |
| --- | --- |
| **F1** | 框选截图，随后可标注、滚动截图、贴图或录屏 |
| **F2** | 恢复最近关闭的贴图 |
| **Shift + F2** | 关闭所有贴图 |
| **F3** | 框选后直接识别文字 |

可在任意显示器上框选，选区不能跨屏。在「配置 → 快捷键」中点击按键框即可改键，按 Esc 取消编辑。

<details>
<summary>截图和贴图快捷键</summary>

| 场景 | 快捷键 | 操作 |
| --- | --- | --- |
| 截图 | Ctrl + C / Ctrl + S | 复制 / 保存 |
| 截图 | 鼠标中键 | 将选区固定到桌面 |
| 截图 | Ctrl + Z / Ctrl + Enter | 撤销标注 / 完成文字输入 |
| 取色 | C / Shift | 复制颜色值 / 切换 HEX 与 RGB |
| 贴图 | 滚轮 / Ctrl + 滚轮 | 缩放 / 调整透明度，按住 Shift 可精调 |
| 截图或贴图 | Esc | 取消截图或关闭当前贴图 |

</details>

## 本地文字识别

按 **F3** 框选，文字会在原位置显示。拖选后按 Ctrl + C 复制，或点击「复制全部」并关闭结果窗口。

![文字识别结果](assets/ocr-result.png)

识别由 [qppocr](https://github.com/qinwenhui/qppocr) 在本机完成，截图不会上传。Windows 首次使用时会询问是否下载约 30.65 MB 的模型，下载完成后继续识别当前选区，之后可离线使用。

- **管理模型**　在「配置 → 性能」下载或删除模型、调整推理线程数。自动卸载只释放内存，保留模型文件。
- **离线安装**　将 [模型目录](https://github.com/DreamFuture6/UTools/tree/dfcf9c85598d568d4257f840cfd84f5df5011b4e/assets/ocr) 复制到可执行文件旁的 `assets/ocr`，保留 `small` 子目录。

## 区域录屏 · Windows

按 **F1** 框选后点击「录制屏幕」，选择帧率和音源。电脑声音与麦克风可独立开关。停止后在原选区预览，拖动时间轴两端裁剪，选择 0.2×～4× 倍速和画质后导出 MP4。

![录屏预览与裁剪](assets/record-preview-toolbar.png)

## 鼠标手势 · Windows

按住右键划动，松开执行，默认停顿 800 毫秒取消。上划复制，下划粘贴，左划后退，右划前进。全屏窗口和排除项不触发手势。

在「配置 → 全局鼠标」中选择内置手势并绑定动作。程序只检查第一个匹配的分组，未找到已启用的对应手势时使用通用动作。「恢复默认值」只替换通用动作列表。

![通用动作](assets/mouse-actions.png)

<details>
<summary>手势指令与分组示例</summary>

点击「从窗口添加」可将正在运行的程序加入分组。排除规则可填写程序名，或用 `Code.exe|设置` 排除标题包含“设置”的特定窗口。

![从窗口添加](assets/group-picker.png)

动作可在界面中编排，也可用 JSON 编辑。指令按数组顺序执行，例如先打开网页，再启动记事本。

```json
[
  ["OpenUrl", "https://docs.slint.dev/"],
  ["Execute", "notepad.exe"]
]
```

| 指令 | 参数 |
| --- | --- |
| `SendKeys` | 组合键，如 `Ctrl+Shift+T` |
| `Window` | `Maximize`、`Minimize`、`Restore`、`Close`、`Top`、`TaskView`（Win+Tab）、`Switch`（Alt+Tab） |
| `Execute` | 程序或文件路径，可在第三个元素填写启动参数 |
| `OpenUrl` | HTTP 或 HTTPS 网址 |
| `Text` / `Delay` | 输入文字 / 等待毫秒数 |
| `Screenshot` | `Capture`、`OCR` |
| `Internal` | `Settings`、`Reopen`、`CloseAll`、`Exit` |

[手势图例](assets/mouse-gestures.png) · [动作编辑器](assets/mouse-editor.png) · [识别算法参考](https://depts.washington.edu/acelab/proj/dollar/)

</details>

## 配置与数据

设置保存在程序目录的 `settings.json`，可通过「导出 / 导入」迁移。贴图记录单独保存在 `cache/`，默认保留 100 条，可在「配置 → 截图」调整上限。降低上限会删除超出的最早记录。

[通用设置](assets/settings.png) · [截图设置](assets/capture-settings.png) · [性能设置](assets/performance.png) · [关于](assets/about.png)

## 从源码构建

安装 Rust 稳定版。Windows 使用 MSVC 工具链。

```bash
cargo run --locked
cargo test --locked
```

Windows 单文件发布，产物为 `target/release/UTools.exe`，无需随附模型目录。

```bash
cargo rustc --release --locked --bin UTools -- -C target-feature=+crt-static
```

常规测试跳过联网用例。验证模型下载和识别可运行 `cargo test --locked --bin UTools ocr::models::download_and_recognize -- --ignored`。

[DreamFuture6](https://github.com/DreamFuture6) · [GNU GPL v3](LICENSE)
