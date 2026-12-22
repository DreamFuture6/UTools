<div align="center">
  <img src="assets/icon.png" width="80" height="80" alt="UTools 图标">
  <h1>UTools</h1>
  <p><strong>轻量的桌面效率工具</strong> · Rust + Slint</p>
  <p>截图与贴图 · 离线文字识别 · 录屏与录音 · 跨窗口拖放 · 鼠标手势</p>
  <p>
    <a href="https://github.com/DreamFuture6/UTools/releases"><strong>下载 Windows 版</strong></a> ·
    <a href="#功能亮点">功能亮点</a> ·
    <a href="#从源码构建">从源码构建</a> ·
    <a href="https://github.com/DreamFuture6/UTools/issues">反馈问题</a>
  </p>
</div>

UTools 常驻系统托盘。框选一块屏幕，就能在原处标注、提取文字、截取长页面或录制演示。需要边看边写时，可以把参考图固定在桌面上，也可以把文件和文字暂存在拖拽区，带到另一个窗口。

Windows 版免安装，下载 `UTools.exe` 后放在可写目录中即可运行。录屏组件按需加载，OCR 模型可在首次使用时下载。

## 功能亮点

### 截图、长截图与贴图

- **精准框选**　支持多显示器，可自由框选或自动吸附窗口和界面元素。辅助线、像素放大镜和取色器方便对齐细节。
- **图片标注**　用图形、箭头、文字和序号说明重点，用马赛克或模糊遮挡敏感信息。支持添加水印，导出 PNG、无损 WebP、JPG、BMP 或单页 PDF。
- **双向长截图**　纵向拼接网页和文档，横向截取宽表格。拼接时实时预览，完成后可裁剪两端、保存或贴到桌面。
- **桌面贴图**　参考图可置顶、缩放和调整透明度。历史贴图按截图时间排列，支持放大预览、重新贴图和保存。清理历史时会保留仍在桌面上的贴图。

### 离线文字识别与二维码

从图片、视频或文档中识别文字，直接在原画面上选取需要的片段，也可以复制全部结果。OCR 在本机完成，截图不会上传。二维码识别可直接提取并复制内容。

![在原画面上选取识别出的文字](assets/ocr-result.png)

### 区域录屏与独立录音

录屏可同时采集电脑声音和麦克风，录制结束后在原选区预览、裁剪，按所需倍速和画质导出 MP4。只需要声音时，可独立录制系统音频、麦克风或两者混音，支持实时电平显示、暂停、重录和 M4A 导出。

![录屏预览、裁剪与导出工具栏](assets/record-preview-toolbar.png)

### 跨窗口拖放与自定义操作

- **拖拽区**　把分散在多个窗口中的文件和文字集中暂存，支持文件分组、排序和文字编辑。条目仅在本次运行期间保留，移除条目不会删除原文件。
- **鼠标手势**　同一手势可在不同程序中执行不同动作。支持通用动作、按程序分组和排除规则，多个指令可以组合执行。
- **全局热键与屏幕边缘操作**　可自定义窗口管理、程序启动、音量和亮度调节等动作。多屏环境下可单独调节指针所在显示器的亮度，外接显示器需支持并启用 DDC/CI。

### 外观、性能与配置迁移

支持浅色、深色和跟随系统，可调整主题色与界面大小。界面缩放不改变截图分辨率。长截图预览刷新率、拼接性能和 OCR 模型卸载策略可独立调整。

软件快捷键、全局鼠标、全局热键和软件配置可按类别导入导出，方便在多台设备间只同步需要的设置。

## 平台与本地数据

当前主要在 **Windows** 上测试，支持应用内更新。Linux（X11）和 macOS 仍在适配，智能吸附、录屏录音、全局鼠标等功能目前仅支持 Windows。

| 程序目录下的路径 | 内容 |
| --- | --- |
| `settings.json` | 软件设置和自定义动作 |
| `cache/` | 历史贴图、索引等本地缓存 |
| `assets/ocr/` | OCR 模型与字典，离线部署可使用仓库中的 [模型文件](assets/ocr) |

## 从源码构建

安装 Rust 稳定版，Windows 使用 MSVC 工具链。在项目根目录运行以下命令。

```bash
cargo run --locked
cargo test --locked
```

Windows 单文件构建产物位于 `target/release/UTools.exe`。

```powershell
cargo rustc --release --locked --bin UTools -- -C target-feature=+crt-static
```

## 致谢与许可

界面基于 [Slint](https://github.com/slint-ui/slint)，截图使用 [XCap](https://github.com/nashaofu/xcap)，文字识别使用 [qppocr](https://github.com/qinwenhui/qppocr)，手势算法参考 [$1 Recognizer](https://depts.washington.edu/acelab/proj/dollar/)。

[DreamFuture6](https://github.com/DreamFuture6) · [GNU GPL v3](LICENSE)
