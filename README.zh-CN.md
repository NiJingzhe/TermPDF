# TermPDF

> [English README](README.md)

TermPDF 是一个终端 PDF 阅读器，使用 Rust、ratatui、PDFium 和 Kitty 图形协议构建。

它专注于在兼容 Kitty 图形协议的终端里提供面向阅读的导航体验，通过图像方式渲染 PDF，而不是对文本重新排版。

## 更新日志

### 0.6.0

- 新增可选 Unix control socket，为编辑器和其他外部工具提供独立于具体编辑器的 PDF 导航与点击、光标事件接口。
- 新增 `goto` 和 `highlight` 命令，支持 generation 校验、受限客户端管理和视觉反馈参数。
- 新增结构化 control event、reload 恢复、协议文档和回归测试。
- 新增 `skills/termpdf/` agent skill，包含操作规则和 control socket 参考。

### 0.5.2

- 修复 Kitty 图形探测回复的读取逻辑，避免终端错误文本泄漏为 TUI 键盘输入；显式渲染覆盖选项会跳过探测。
- 在终端 resize 和 PDF reload 后失效分层 Kitty 图片缓存，并在 reload 替换期间保留旧画面，避免闪屏。
- 规范化旋转页面和非零 page-box origin 下的文本、链接、图片及目标坐标，覆盖跨页链接和可选坐标。
- 让 Follow 模式的链接提示不再互为前缀，超过 26 个可见链接时多字符提示仍可访问。

### 0.5.1

- 新增启动时 Kitty 图形协议运行时探测（`a=q`），在超时或无响应时回退到环境变量白名单。
- 新增按页面尺寸与暗黑模式索引的 `PageBitmapCache`、`DocumentLayout` 缓存、`O(log N)` 页码与搜索匹配定位、整数 Alpha 混合、空闲相邻页预渲染，以及基于 `render_nonce` 与有效输入事件的按需重绘门控，避免滚动和无效事件触发重复的 PDFium 光栅化与整帧重建。
- 新增 `LayeredRendererState` 分层 Kitty 渲染管线：整页以 `f=24` RGB 仅上传一次，滚动时仅发送几十字节的 `a=p` 裁剪定位指令；翻页与开关大纲面板时通过 `d=i` 保留终端内已上传的页面缓存；光标、选区、搜索高亮与 Follow 标签通过高 z-index 紧致包围盒 RGBA 遮罩独立刷新。
- 将 Linux Release 构建切换为 `manylinux_2_28`（`glibc >= 2.28`），并补充 Linux（`x86_64`、`arm64`）Homebrew tap 安装支持。

### 0.5.0

- 新增受限的 `:` 命令模式，可在已打开的 TUI 内跳转到稳定的页面、文本行、glyph、链接和图片 ref。
- 状态栏新增当前稳定 ref；可使用 `:ref` 明确显示，并使用 `:copy-ref` 复制到剪贴板。
- 新增持久化字符串 named marks，支持 `:mark`、`:jump`、`:marks` 和 `:delmark`；标记按 PDF canonical path 和内容 SHA-256 隔离。
- 新增 Vim 风格 jump list，记录显式页面、搜索、链接、ref 和 mark 跳转；使用 `Ctrl-o` / `Ctrl-i` 浏览，并提供 `Alt-i` 前进 fallback。
- 保留现有单字符 `m<char>` / `` `<char> `` 会话标记。

### 0.4.2

- 新增 `termpdf completions zsh` 和 `termpdf completions fish`，可将 shell 补全脚本输出到 stdout。
- 为 PDF 文件、layout 目录、输出目录和 PDFium 库路径新增补全提示。

### 0.4.1

- 基于整页 glyph 归属和视觉行几何重建 PDF 文本抽取，提高字符完整性、文本行 bbox 准确性和内联标注位置。
- 新增保守的双栏阅读顺序：要求重复行证据，并支持在栏区之间插入整页宽标题和短居中标题。
- layout pack 新增 `text.txt`，每个文本行输出一条适合 Agent 和人类阅读的 `p1.t1<TAB>内容` 记录。
- 新增生成式 PDF 回归，覆盖双栏顺序、跨栏标题、表格误判、glyph containment 和 fallback annotation。

### 0.4.0

- 新增递归 PDF 图片抽取，包括嵌套在 Form XObject 中的图片，并在 layout pack 中输出处理后的 PNG assets。
- 新增普通模式图片聚焦：使用 `Tab` / `Shift-Tab` 切换图片，按 `y` 以 PNG 复制当前图片；打开文档时不会预先解码全部图片。
- layout schema 升级为 `termpdf.layout.v2`，新增 `images.jsonl`、稳定图片 refs、变换矩阵与像素尺寸 metadata、SHA-256 和 `assets/*.png`；`termpdf grep` 仍兼容 v1 pack。

### 0.3.1

- 新增普通模式下的可见 block 光标，支持 Vim 风格文本光标移动（`h`、`j`、`k`、`l`、`w`、`b`、`^`、`$`）及 count 支持。
- 新增 visual 字符选择（`v`）、visual 行选择（`V`）、visual block 选择（`Ctrl-v`）和剪贴板复制（`y`），以纯文本复制到系统剪贴板，使用平台剪贴板命令（`pbcopy`、`wl-copy`、`xclip`、`xsel`、`clip`）。
- 重做状态栏：左侧带颜色的 mode indicator（NORMAL / VISUAL / V-LINE / V-BLOCK），用竖线分隔符与上下文相关的 keybinding chips 区分。
- 普通模式显示 `/ search`、`f links`、`m mark`、`F5 present`、`q quit`；visual 模式显示 `y copy`。
- 改进 PDF 行聚类算法，使用 glyph 中心线和垂直重叠判断同一行，并增加二阶段合并，将小型内联标注（上标、下标、脚注标记）合并回源顺序相邻的正文行，避免产生多余的单 glyph 行。
- `termpdf grep` 默认改为正则表达式搜索；使用 `--literal` 进行普通文本匹配。

### 0.2.0

- 新增通过 Kitty 图形透传实现的 tmux 支持。在 `~/.tmux.conf` 中启用 `set -g allow-passthrough on` 即可使用。
- 新增鼠标和触控板导航，支持滚动、横向滚动、按住 `Ctrl` 滚轮缩放，以及演示模式导航。

## 功能

- 基于 PDFium 的 PDF 渲染
- 使用 Kitty 图形协议渲染页面图像
- 跨多页文档的平滑滚动
- Vim 风格导航和页码跳转
- 带图像级高亮的搜索
- 使用图像级标签覆盖层打开链接
- 使用会话标记和持久化 named marks 快速导航
- 在 TUI 内跳转并复制稳定 ref
- Vim 风格前后 jump history
- 演示模式
- 深色模式切换
- 监听模式，支持 PDF 实时重载
- 面向 Agent 和 LLM 的 layout pack 抽取，并提供稳定 refs
- Vim 风格 visual 选择，并以纯文本复制到剪贴板
- 递归抽取 PDF 图片，并输出处理后的 PNG assets
- 聚焦图片并以 PNG 复制到剪贴板
- zsh 和 fish shell 补全

## 安装

### Arch Linux AUR

```bash
yay -S tpdf
```

### macOS / Linux（Homebrew）

支持 macOS（`arm64`）与 Linux（`x86_64`、`arm64`）。

Homebrew tap：

```bash
brew tap NiJingzhe/termpdf
brew install termpdf
```

也可以直接安装：

```bash
brew install NiJingzhe/termpdf/termpdf
```

### Shell 补全

使用 `termpdf completions <zsh|fish>` 生成补全脚本。

zsh：

```bash
mkdir -p ~/.zfunc
termpdf completions zsh > ~/.zfunc/_termpdf
```

在 `~/.zshrc` 的 `compinit` 之前添加 `fpath=(~/.zfunc $fpath)`，然后重启 shell。

fish：

```fish
mkdir -p ~/.config/fish/completions
termpdf completions fish > ~/.config/fish/completions/termpdf.fish
```

## 手动安装

### 运行时要求

- 支持的发布平台：
  - `aarch64-apple-darwin`
  - `x86_64-unknown-linux-gnu`
  - `aarch64-unknown-linux-gnu`
- 支持 Kitty 图形协议的终端；kitty、ghostty、WezTerm、foot 会被自动识别。当自动识别失败时（例如通过 SSH 连接、`TERM_PROGRAM` 不会被转发），用 `--force-kitty` 强制启用图像渲染；用 `--text-only` 强制走纯文本模式
- 当外层终端支持 Kitty 图形协议，并且在 `~/.tmux.conf` 中启用 `set -g allow-passthrough on` 时支持 tmux；TermPDF 会自动把 Kitty 图像命令包裹在 tmux 透传序列中
- `termpdf` 和匹配的打包版 `libpdfium` 需要放在同一目录，除非你通过 `PDFIUM_LIB_PATH` 或 `--pdfium-lib` 显式指定另一个 PDFium 构建

### 从发布压缩包安装

从 GitHub Releases 页面下载适合你平台的压缩包，然后解压：

```bash
tar -xzf termpdf-0.6.0-x86_64-unknown-linux-gnu.tar.gz
cd termpdf-0.6.0-x86_64-unknown-linux-gnu
./termpdf path/to/file.pdf
```

每个发布压缩包包含：

- `termpdf`
- 匹配的打包版 `libpdfium`
- `LICENSE`
- `README.md`

如果你手动把文件安装到系统目录，请把 `termpdf` 和 `libpdfium.so` 或 `libpdfium.dylib` 保持在同一目录。

### 从源码构建

构建依赖：

- 带 `cargo` 的 Rust stable 工具链
- 使用打包版 PDFium 变体时需要 `gh`，或 `curl` 和 `tar`（`TERMPDF_PDFIUM_VARIANT=SYSTEM` 不需要）
- 一个受支持的 PDFium 打包变体，或另一个兼容的 PDFium 动态库

通过环境变量设置 PDFium 变体并构建：

```bash
TERMPDF_PDFIUM_VARIANT=linux-x64-glibc cargo build --release
./target/release/termpdf path/to/file.pdf
```

`TERMPDF_PDFIUM_VARIANT` 支持的源码构建取值：

- `macos-arm64`
- `linux-x64-glibc`
- `linux-arm64-glibc`
- `SYSTEM`

使用打包变体时，TermPDF 会自动从 `bblanchon/pdfium-binaries` 下载匹配的 PDFium 压缩包到 `.cache/pdfium/`，解压后把匹配的 `libpdfium` 复制到 `target/<profile>/` 中的二进制旁边。

当设置为 `SYSTEM` 时，构建脚本会跳过 PDFium 下载和复制，并在运行时使用系统 PDFium（或通过 `PDFIUM_LIB_PATH` / `--pdfium-lib` 提供的路径）。

### 打包说明

二进制会优先在自身旁边查找打包的 PDFium 库。手动打包、发行版打包或 AUR 打包时，请把真实可执行文件和匹配的 PDFium 库安装到同一目录。

一个可用的 Linux 布局如下：

```bash
/usr/lib/termpdf/termpdf
/usr/lib/termpdf/libpdfium.so
/usr/bin/termpdf
```

其中 `/usr/bin/termpdf` 是一个很小的包装脚本：

```bash
#!/usr/bin/env bash
exec /usr/lib/termpdf/termpdf "$@"
```

对于 `x86_64` 上的 AUR source package，构建步骤应等价于：

```bash
TERMPDF_PDFIUM_VARIANT=linux-x64-glibc cargo build --release
```

对于 `x86_64` 上的 AUR binary package，请解压发布 tarball，并把其中打包好的 `termpdf` 和 `libpdfium.so` 一起安装，不要把它们拆分到不同目录。

## 使用

源码构建时，将 `TERMPDF_PDFIUM_VARIANT` 设置为与你机器匹配的打包变体，或设置为 `SYSTEM` 以使用系统 PDFium。

```bash
TERMPDF_PDFIUM_VARIANT=linux-x64-glibc cargo run -- path/to/file.pdf
```

监听模式：

```bash
TERMPDF_PDFIUM_VARIANT=linux-x64-glibc cargo run -- path/to/file.pdf -w
```

如果 PDFium 不在系统库路径中，TermPDF 会尝试使用 `.cache/pdfium/` 下已下载的缓存。你也可以显式指定 PDFium 构建路径：

```bash
cargo run -- path/to/file.pdf --pdfium-lib /path/to/pdfium
```

## Layout Pack 抽取

TermPDF 可以为 Agent、LLM、搜索流水线和其他 CLI 工具抽取稳定的 layout pack：

```bash
termpdf extract path/to/file.pdf --out path/to/file.layout
```

如果省略 `--out`，TermPDF 会在源 PDF 旁边写入 `.layout` 后缀目录：

```bash
termpdf extract paper.pdf
# 写入 paper.layout/
```

使用 `--overwrite` 替换已有的 TermPDF layout pack：

```bash
termpdf extract paper.pdf --overwrite
```

每个 layout pack 包含：

- `manifest.json`：schema、TermPDF 版本、源 PDF hash、坐标系统和文件映射
- `pages.jsonl`：每页一条记录
- `blocks.jsonl`：文本行和链接记录
- `text.txt`：按阅读顺序输出的纯文本，每行使用 `p1.t1<TAB>内容` 标记
- `glyphs.jsonl`：每个可见字符一条精确 glyph 记录
- `images.jsonl`：图片 bbox、变换矩阵、源像素尺寸、PNG 路径和 SHA-256
- `refs.jsonl`：用于快速查询的全局引用注册表
- `assets/`：可由文件系统和图片工具直接打开的处理后 PNG 文件

图片抽取会递归遍历 Form XObject，因此可复用 PDF form 内嵌套的图片也会被包含。`extract` 会解码并处理 PNG assets；viewer 只保留轻量 metadata，在复制当前图片时才按需解码。

稳定 refs 使用一基编号和类型命名空间：

```text
p1           第 1 页
p1.t1        第 1 页第 1 条文本行
p1.t1.c1     第 1 页第 1 条文本行的第 1 个字符
p1.link1     第 1 页第 1 个链接
p1.image1    第 1 页第 1 张图片（`assets/p1.image1.png`）
```

`text.txt` 是更适合人类和 Agent 阅读的纯文本视图。每个 PDF 文本行对应一行输出，开头是稳定的页码/文本行 ref，之后用一个 tab 分隔内容：

```text
p1.t1\tSyzSpec: Specification Generation for Linux Kernel Fuzzing via
p1.t2\tUnder-Constrained Symbolic Execution
```

layout schema 为 `termpdf.layout.v2`。bbox 使用 PDF points，原点在左下角，与 PDFium 抽取和 TermPDF 渲染投影保持一致。`termpdf grep` 也支持旧版 `termpdf.layout.v1` pack。

使用 `grep` 搜索 layout pack 并返回稳定 refs：

```bash
termpdf grep "method" paper.layout
termpdf grep "method" paper.layout --refs-only
termpdf grep "method|approach" paper.layout --json
termpdf grep "literal.dot" paper.layout --literal
```

默认情况下，`grep` 会把 pattern 当作正则表达式，并输出 `ref<TAB>text`。使用 `--ignore-case` 进行大小写不敏感搜索；使用 `--literal` 时，pattern 会按普通文本解释。

## 构建环境

`TERMPDF_PDFIUM_VARIANT` 用来选择 Cargo 应该下载哪一个 PDFium 动态库，并把它复制到构建出的二进制旁边。

支持的取值：

- `macos-arm64`
- `linux-x64-glibc`
- `linux-arm64-glibc`
- `SYSTEM`（跳过下载和复制；使用系统 PDFium）

示例：

```bash
TERMPDF_PDFIUM_VARIANT=linux-x64-glibc cargo build --release
```

`TERMPDF_PDFIUM_VARIANT` 是开发、打包和 CI 的推荐方式，因为它让构建配置显式，并且只作用于当前命令。

## 打包版 PDFium 变体

当前构建支持自动下载这些 PDFium：

- `macos-arm64`
- `linux-x64-glibc`
- `linux-arm64-glibc`

当 `TERMPDF_PDFIUM_VARIANT` 设置为上述某个打包变体时，`build.rs` 会按需下载匹配的 PDFium 压缩包，缓存到 `.cache/pdfium/`，并把匹配的 `libpdfium` 复制到 `target/<profile>/`，这样 `cargo run` 和最终可执行文件都可以从二进制目录加载打包的动态库。

当 `TERMPDF_PDFIUM_VARIANT=SYSTEM` 时，`build.rs` 会跳过打包流程，并依赖运行时的系统 PDFium 解析。

旧的基于 Cargo feature 的打包选择仍然可用，但开发时推荐使用上面的环境变量。

如需从上游刷新 vendored PDFium 压缩包，运行：

```bash
./scripts/fetch_pdfium.sh linux-x64-glibc
```

## 发布

打标签发布会为当前支持的打包目标构建产物：

- `aarch64-apple-darwin`
- `x86_64-unknown-linux-gnu`
- `aarch64-unknown-linux-gnu`

每个发布压缩包包含：

- `termpdf`
- 匹配的打包版 `libpdfium`
- `LICENSE`
- `README.md`

## 快捷键

- `h` / `j` / `k` / `l`：移动文本光标
- `w` / `b` / `^` / `$`：按词或行边界移动光标
- `H` / `J` / `K` / `L`：平移视口
- `Ctrl-u` / `Ctrl-d`：向上/向下半页
- `Ctrl-b` / `Ctrl-f`：向前/向后一整页
- `gg`、`{count}gg`、`G`：跳转到页面
- `t`：开关大纲面板（PDF 书签目录）；`j` / `k` 移动，`Enter` 跳转到条目所在页并关闭面板
- `/`、`n`、`N`、`Esc`：搜索、浏览结果、隐藏高亮
- `f` / `F`：打开可见链接
- `v`：普通 visual 字符选择
- `V`：visual 行选择
- `Ctrl-v`：visual block 选择
- `Tab` / `Shift-Tab`：聚焦下一张/上一张抽取出的 PDF 图片
- `y`：把当前聚焦图片以 PNG 复制，或把当前 visual 选择以纯文本复制
- `m<char>` / `` `<char> ``：设置标记并跳转到标记
- `:`：进入 ref 和 named mark 命令模式
- `Ctrl-o` / `Ctrl-i`：向后/向前跳转；终端无法区分 `Ctrl-i` 与 `Tab` 时使用 `Alt-i` 前进
- `F5`：演示模式
- `=` / `-` / `0`：放大、缩小、重置缩放
- `i`：切换深色模式
- `q`：退出

## TUI 命令

- `:goto <ref>` / `:ref <ref>`：跳转到稳定 ref
- `:ref`：显示当前稳定 ref
- `:copy-ref`：以纯文本复制当前稳定 ref
- `:mark <name>`：使用字符串名称持久化当前 ref、页内相对视口位置和缩放比例
- `:jump <name>`：跳转到 named mark
- `:marks`：列出当前 PDF 内容的 named marks
- `:delmark <name>`：删除 named mark

支持的 ref 使用从 1 开始的编号：`p1`、`p1.t2`、`p1.t2.c3`、`p1.link1` 和 `p1.image1`。ref 跳转只用于已经打开的阅读器，不提供 TUI `--ref` 启动参数。

named marks 按 PDF canonical path 和内容 SHA-256 建立 key，因此同一路径文件被替换后不会加载旧内容的标记。标记名称最多 64 bytes，只能包含 ASCII 字母、数字、`.`、`_` 和 `-`。

macOS 的持久化标记位于 `~/Library/Application Support/termpdf/marks.json`。Linux 使用 `$XDG_STATE_HOME/termpdf/marks.json`；未设置 `XDG_STATE_HOME` 时使用 `~/.local/state/termpdf/marks.json`。

## 状态

本项目正在积极开发中。
