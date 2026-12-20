# SVNWorkBench

<img src="assets/svnworkbench-128.png" width="88" height="88" align="right" alt="SVNWorkBench 应用图标">

面向 Linux 的原生 Subversion 桌面工作台，使用 Rust 与 [CPUI](https://github.com/DEEIX-AI/cpui) 0.3.0（Winit + 软件渲染，支持 X11 与 Wayland）构建。界面提供四套内置明暗主题、圆角卡片布局与图标化工作流；所有 SVN 操作均调用系统 `svn` 命令行。

当前版本 **v0.9.9**：新增 Linux 文件管理器右键集成——提供 UOS / deepin（dde-file-manager）、Kylin V10 / MATE（Caja）、Kylin V10 SP1（Peony 原生插件）三套安装/卸载脚本，右键目录、文件或空白处即可用对应目录启动 SVNWorkBench。

## 功能

### 工作副本与本地改动

- 启动后自动通过 `svn info` 反查工作副本地址，并以 `svn status --xml` 刷新本地改动（自动忽略被 SVN 忽略的文件与目录）；失效的工作副本配置会自动清理回写，也支持命令行直接传入工作副本目录。
- 切换工作副本路径时立即清空旧改动列表、勾选/选区与右键菜单状态；若新路径不是 SVN 工作副本，`svn info` 探测失败后显示「当前路径不是 SVN 工作副本」提示与错误详情，不再残留上一个工作副本的改动；切回有效工作副本后自动恢复刷新。
- 最近使用的工作副本：成功探测工作副本或检出完成后自动记录到 `recent_wc_paths`（最新在前、去重、最多 10 条并持久化）；工作副本页头「最近」按钮和设置弹窗「最近使用」按钮提供下拉快速切换，当前路径带勾选标记，菜单内可清除最近记录；设置弹窗内选中后自动填入路径并清空旧 SVN 地址，保存后执行探测与刷新。
- 改动列表按状态图标 + 标签显示修改、新增、删除、替换、冲突、缺失、未版本控制、忽略等状态，并按文件类型显示图标；勾选与高亮选区完全独立，支持 Ctrl/Shift 多选、空格勾选、键盘导航与右键菜单。
- 页头「快速勾选」下拉菜单：全部勾选、全部取消、反选，以及按当前列表实际存在的状态动态勾选（例如「勾选修改（1 项）」「勾选未版本控制（1 项）」）。
- 提交输入条整合提交说明与已勾选计数；添加、提交、还原、删除、更新仅操作已勾选条目，并提供可滚动确认框、危险操作确认、空勾选/空说明拦截与提交成功结果常驻。
- 本地改动列表右键菜单新增「更新 / 添加 / 还原 / 删除」快速操作（与左侧快速操作区功能一致，仍作用于已勾选条目）；左侧快速操作按钮保留不变。
- 窗口内模态的认证与服务器证书确认弹窗：支持用户名/密码（可显示）、记住密码、记住证书信任；密码不写入日志，取消会终止等待中的任务。

### 仓库浏览器与检出/更新

- 主窗口内切换仓库浏览页：地址栏（支持 `%XX` 编码地址解码显示与最近地址下拉）、刷新、左侧懒加载目录树与右侧六列条目列表（名称/后缀/版本/作者/大小/日期）。
- 右侧列表首行为「返回上一层」：双击返回上级目录（不越过当前浏览根，位于根时置灰）；右侧空白区域可右键，提供返回上一层、查看提交记录、刷新当前目录、复制当前地址。
- 右侧列表的列标签（名称/后缀/版本/作者/大小/日期）可点击排序：首次点击升序，再次点击切换降序，活动列显示排序箭头，同值按名称升序稳定排列。
- 「最近」下拉框宽度自适应：左缘与地址输入框对齐，右缘与「最近」按钮对齐。
- 左侧目录树支持双击展开/加载子目录（同时切换右侧列表），也支持右键菜单：检出到…、导出到…、查看提交记录、刷新此节点、复制地址。
- 仓库集合根：`svn list` 识别为集合根时回退 HTTP(S) 网页索引（curl，2 MiB / 30 秒上限，复用同源缓存凭据并支持信任证书）；集合根禁止检出、导出与查看记录。
- 操作条与右键菜单：检出到…、导出到…（目标已存在时确认 `--force`）、查看内容、刷新节点、复制解码后的地址、查看提交记录。
- 检出/更新选择框：文件级勾选、文件夹/文件类型图标、20px 自绘复选框（28px 点击热区）、懒加载展开、全部勾选/全部取消/反选、排除/恢复清单、同源工作副本状态初始化勾选、异源/文件占用/非空非工作副本校验；通过逐层 `set-depth`（exclude/immediates/infinity）执行检出与增量更新。
- 查看内容：`svn cat` 原始字节 → 自动识别编码并支持手动切换、二进制提示、2 万行截断、只读等宽文本显示。

### 提交历史与差异

- 提交历史弹窗：`svn log --xml -v -l N -r HEAD:1`（条数可改 1..2000、刷新），版本列表（修订/作者/时间/说明首行，最新在前）、完整提交说明与改动文件列表；入口覆盖工作副本页「显示日志」、改动列表右键「查看提交历史」和仓库浏览器右键「查看提交记录」（含右侧空白区域菜单）。
- 从提交历史打开整版本/单文件对比后，关闭对比窗口会自动恢复提交历史弹窗，并保留原来的版本与文件选中状态。
- 提交历史「改动文件」行右键菜单：可直接选择「用 meld 对比」或「用内置窗口对比」，并可通过「对比方式」子菜单修改全局对比方式（每次询问 / 总是用 meld / 总是用内置窗口）；修改会立即写回配置，即使之前勾选过「记住我的选择」也可以随时更改。
- 内置差异视图：新增/删除行数与变更块统计、虚拟化等宽彩色差异行（`+` 绿 / `-` 红 / `@@` 蓝）、2 万行截断提示、复制全部、Esc/关闭。
- 整版本对比（`svn diff --internal-diff -c N`，始终内置）与单文件对比（按仓库地址对比，避免本地节点缺失报错）。
- meld 对比：`svn cat -r N-1@N-1` / `-r N@N` 导出两版原始内容到临时文件（缺失侧写空文件），后台启动 meld；改动列表新增/未版本控制文件走内置 `+` 行差异或「左空文件」meld；对比方式 `ask` / `meld` / `builtin` 与「记住我的选择」持久化。
- meld 窗口通过 `--label` 明确标注左右两侧：历史对比为「旧版 rN-1 · 文件名」对「新版 rN · 文件名」；工作副本为「旧版（BASE）/旧版（空）」对「新版（本地）/新版（本地缺失）」。临时对比文件名只保留文件短名（最长 48 字符），不再拼接整条路径或长标题。

### TortoiseSVN 风格工作流

- **更新到版本**：`svn update --accept postpone -r REV --depth {infinity,immediates,files,empty}`，支持 HEAD 或版本号与四种递归深度。
- **清理工作副本**：`svn cleanup [--vacuum-pristines]`，完成后自动刷新状态。
- **解决冲突**：自动收集冲突条目并列出，支持 `working / base / mine-full / theirs-full / merged` 五种处理方式。
- **切换 / 重定位**：`svn switch --accept postpone URL` 与 `svn relocate FROM TO`，成功后回写/反查地址并记入最近地址。
- **创建分支 / 标签**：仓库内 URL 复制 `svn copy --parents FROM TO -m MESSAGE`，可选创建后自动切换工作副本。
- **撤销版本改动**：提交历史中选中版本后反向合并 `svn merge --accept postpone -c -N URL`，仅修改本地工作副本并提示待提交。
- **工作副本与仓库设置**：选择/填写工作副本目录与 SVN 地址，保存后自动执行 `svn info` 反查并刷新；更改工作副本时同步刷新侧栏、顶栏摘要、配置与仓库浏览页。

### 系统文件管理器右键菜单

- 三套互相独立的文件管理器集成脚本位于 `scripts/right-menu/`：
  - **UOS / deepin（dde-file-manager）**：写入两个系统级菜单扩展（右键文件夹 `SingleDir` + 右键空白处 `EmptyArea`），支持 `%F` / `%p`；
  - **Kylin V10 / MATE（Caja）**：写入用户级脚本 `使用SVNWorkBench打开`，在 右键 → 脚本 中使用；
  - **Kylin V10 SP1（Peony / UKUI）**：现场编译 Qt5 原生菜单插件 `libsvnworkbench-peony-plugin.so`，挂载到文件/桌面视图右键菜单，不提供预编译 `.so`。
- 右键目录打开该目录；右键普通文件（Caja / Peony）打开其所在目录；右键空白处打开当前目录；启动参数即工作副本目录。
- 安装脚本自动查找已安装的 `svnworkbench`（`.deb` 安装后直接命中）、工程 `target/{release,debug}/svnworkbench` 或 `dist` 中较新的 AppImage，也支持 `SVNWB_BIN` 或第一个参数显式指定程序路径；每个系统脚本均提供配套卸载脚本。

### 界面、主题与运行日志

- 应用图标：蓝色渐变圆角底 + 白色分支工作流节点图形；内嵌 128px PNG 作为窗口/任务栏图标，`assets/svnworkbench.svg` 用于 hicolor 图标主题与 `.deb`/AppImage 打包，桌面标识统一为 `svnworkbench`。
- 四套内置主题：**晴昼**（默认浅色）、**宣纸**（暖色浅色）、**夜航**（默认暗色）、**远山**（柔和暗色）；支持 `~/.config/SVNWorkBench/themes/*.json` 自定义主题，运行时即时切换且不丢失输入、选区与勾选状态。
- 顶栏（品牌标识、仓库摘要 pill、刷新、命令面板、主题、账号管理、更多操作）＋左侧圆角侧栏卡片（仓库信息、导航、快速操作、证书信任）＋主内容圆角卡片；提交说明与提交按钮整合为底部输入条。
- 线性图标体系统一覆盖文件类型、SVN 状态、主题明暗与操作按钮；`Ctrl+K` 命令面板可筛选并执行页面导航、刷新/更新、历史、工作流、凭据管理与主题切换等命令。
- 弹窗按内容分级加宽（差异对比 920、查看内容/提交历史 880、检出/凭据 780 等），正文 15px / 小号 13px / 标题 18px，控件与列表行高同步放大，支持四套主题与窗口宽度自适应。
- 运行日志仅保留内存事件面板，不写入任何日志文件；执行 SVN 命令时自动展开、任务链完成后自动折叠，手动展开则保持展开；手动开合后以用户操作为准。
- 后台任务通过线程事件通道驱动，保持单任务执行并支持取消；统一使用 `--non-interactive`、证书/凭据装饰，并在日志中对密码打码。

## 截图

| 晴昼 · 工作副本 | 仓库浏览 | 夜航 · 暗色 |
|---|---|---|
| ![晴昼工作副本](docs/images/workspace-light.png) | ![仓库浏览](docs/images/repository-browser.png) | ![夜航](docs/images/workspace-dark.png) |

![快速勾选](docs/images/quick-check.png)

![命令面板（Ctrl+K）](docs/images/command-palette.png)

![提交历史弹窗](docs/images/history-dialog.png)

| 查看内容弹窗 | 差异对比弹窗 | 检出内容树 |
|---|---|---|
| ![查看内容](docs/images/cat-dialog.png) | ![差异对比](docs/images/diff-dialog.png) | ![检出内容](docs/images/checkout-dialog.png) |

## 运行

环境要求：Linux x86_64 或 ARM64（amd64 / arm64）、glibc ≥ 2.23、X11 或 Wayland、Rust 1.100.1（`rust-toolchain.toml` 已固定；MSRV 1.89）；运行 SVN 功能需要系统 `svn` 命令行，仓库集合根网页索引需要 `curl`，`meld` 与 `zenity` / `kdialog` 为可选图形工具（测试还需 `svnadmin`）。

```bash
cargo run -p svnwb --bin svnworkbench
cargo build -p svnwb && ./target/debug/svnworkbench
./target/debug/svnworkbench /path/to/wc
```

| 变量 | 说明 |
|---|---|
| `SVNWB_CONFIG_DIR` | 覆盖配置目录（默认 `$XDG_CONFIG_HOME/SVNWorkBench` 或 `~/.config/SVNWorkBench`） |
| `SVNWB_LEGACY_SETTINGS` | 覆盖旧配置迁移源（默认可执行文件旁 `configs/_settings.json`） |
| `SVNWB_SUBVERSION_DIR` | 覆盖 `.subversion` 根目录（凭据缓存解析用） |
| `SVNWB_SVN_BIN` | 覆盖 `svn` 可执行文件路径（默认优先应用内置 `svn`，再回退系统 `PATH`） |
| `SVNWB_THEME` | 启动时临时指定主题名（调试/演示） |
| `SVNWB_TRACE_STARTUP` | 输出首帧/首次 update 耗时打点 |

## 打包

```bash
./scripts/build-deb.sh        # → dist/svnworkbench_<version>-1_<arch>.deb
./scripts/build-appimage.sh   # → dist/SVNWorkBench-<version>-<arch>.AppImage
./scripts/build-macos.sh      # → dist/SVNWorkBench.app & dist/SVNWorkBench-macos-<arch>.zip
```

- `.deb` 依赖系统 `svn`/`subversion`、`curl`、glibc ≥ 2.23 与 X11/Wayland/fontconfig 运行库（`libgcc-s1 | libgcc1`、`libfontconfig1`、`libx11-6`、`libx11-xcb1`、`libxcursor1`、`libxi6`、`libxkbcommon0`、`libxkbcommon-x11-0`、`libxrandr2`、`libwayland-client0`）；推荐 `meld` 与 `zenity | kdialog`。安装后提供 `svnworkbench` 命令、应用菜单项（`svnworkbench.desktop`）、hicolor 图标与 `/usr/share/svnworkbench/right-menu/` 右键菜单安装/卸载脚本。
- 打包脚本同时把右键菜单脚本复制到 `dist/right-menu/`（与 `.deb` / AppImage 同目录）；AppImage 用户可把 AppImage 路径作为脚本第一个参数传入。
- AppImage 内含 `AppRun`、二进制、desktop、SVG/PNG 图标、右键菜单脚本与许可文档；不内嵌 glibc、libgcc、Subversion 或 meld，仍依赖系统 `svn`、`curl` 与可选图形工具。运行需要 `libfuse2`，无 FUSE 时可使用 `./SVNWorkBench-<version>-<arch>.AppImage --appimage-extract-and-run`。若本机没有 `appimagetool`，脚本会把 AppImageKit continuous 工具下载到 `target/tools/` 并解包执行（不依赖 FUSE）。
- 已在 Ubuntu 16.04 glibc 2.23 基线环境生成并冒烟：amd64 的 `dist/svnworkbench_0.9.9-1_amd64.deb`、`dist/SVNWorkBench-0.9.9-x86_64.AppImage`，以及 arm64 的 `dist/svnworkbench_0.9.9-1_arm64.deb`、`dist/SVNWorkBench-0.9.9-aarch64.AppImage`。
- CI 的 `package` job 在 x64 与 arm64 上分别构建 `.deb` 与 AppImage 并作为 artifact 上传。

### GitHub Release 自动构建

`.github/workflows/release.yml` 在推送 `v*` 标签或手动触发（填写已有 tag，例如 `v0.9.9`）时运行：

1. 校验 tag 与 `Cargo.toml` 的 workspace 版本一致（`v<version>`）。
2. 在 `ubuntu-24.04`（amd64）与 `ubuntu-24.04-arm`（arm64）runner 上，用原生架构的 `ubuntu:16.04` 容器调用 `scripts/release-baseline-build.sh`，以 glibc 2.23 为基线构建 `.deb` 与 AppImage；旧版 Ubuntu 16.04 根证书过期时使用 runner 提供的最新 CA 证书。
3. 自动校验：二进制最高 GLIBC 符号版本 ≤ 2.23、`--version` 输出、`.deb` 内三套右键菜单、`desktop-file-validate`、`dpkg -i` 安装与命令检查，以及 AppImage 解包运行 `--version` 与 Xvfb 无头首帧冒烟。
4. 汇总 `amd64` / `arm64` 产物，生成 `svnworkbench-right-menu-<version>.tar.gz` 与 `SHA256SUMS`，创建或更新 GitHub Release。

Release 资产：

- `svnworkbench_<version>-1_amd64.deb`
- `svnworkbench_<version>-1_arm64.deb`
- `SVNWorkBench-<version>-x86_64.AppImage`
- `SVNWorkBench-<version>-aarch64.AppImage`
- `svnworkbench-right-menu-<version>.tar.gz`（完整 `right-menu/` 脚本树）
- `SHA256SUMS`

说明：同一份 amd64 / arm64 产物以 glibc 2.23 为下限构建，可直接用于 Kylin V10（glibc 2.23、libxcb 1.11）与 UOS 20（glibc 2.28、libxcb 1.13）；目标机仍需外部 `svn`、`curl` 与可选 `meld` / `zenity` / `kdialog`。

## 配置与自定义主题

配置保存在 `~/.config/SVNWorkBench/_settings.json`（尊重 `XDG_CONFIG_HOME`）：

```json
{
  "svn_url": "",
  "dst": "",
  "excludes": [],
  "trust_server_cert": false,
  "diff_tool": "ask",
  "theme": "晴昼",
  "recent_repo_urls": [],
  "recent_wc_paths": [],
  "migrated": true
}
```

自定义主题放进 `~/.config/SVNWorkBench/themes/*.json`（运行示例见 `examples/themes/`）：

```bash
mkdir -p ~/.config/SVNWorkBench/themes
cp examples/themes/*.json ~/.config/SVNWorkBench/themes/
```

内置主题：`晴昼`（默认浅色）、`宣纸`（暖色浅色）、`夜航`（默认暗色）、`远山`（柔和暗色）。配置中历史主题名在加载时会自动归一。

规则：8 个颜色键必填且为 `#RRGGBB`；`name` 不与内置主题重名、最长 32 字符；单文件 ≤ 64 KiB；明暗由 `panel` 亮度推断，派生结果遵循统一的卡片/选中/状态色层次。

## 测试与检查

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
```

当前共 **181 项自动化测试**，覆盖核心逻辑、配置读写、SVN 命令参数与真实 `svn` 集成，以及无窗口 UI 和真实仓库工作流。真实 SVN 测试在缺少 `svn`/`svnadmin` 时会打印跳过；CI 已安装 `subversion`。

## 目录结构

```text
.
├── crates/
│   ├── svnwb-core/     纯逻辑：主题/JSON 主题、状态模型、改动列表状态机、XML/编码/URL/凭据/还原计划
│   ├── svnwb-config/   _settings.json、旧配置迁移、原子写入
│   ├── svnwb-svn/      SvnOp 参数与校验、Runner 执行/重试/日志、单任务 Hub、事件/结果类型
│   ├── svnwb-app/      CPUI 应用：内置主题/图标体系、侧栏+卡片外壳、工作副本/仓库/历史/差异/命令面板/弹窗
│   └── svnwb/          可执行入口（二进制名 svnworkbench）
├── assets/             SVG/PNG 应用图标与 desktop 元数据
├── scripts/            .deb / AppImage 打包脚本与 right-menu/ 文件管理器右键集成
├── dist/               打包脚本输出（.deb / .AppImage，已被 .gitignore 忽略）
├── docs/images/        当前界面截图
├── examples/themes/    JSON 自定义主题示例
├── vendor/cpui/        本地补丁的 CPUI 0.3.0（Dialog/DropdownMenu 宽度与标题字号，见 PATCHES.md）
├── vendor/cpui-render/ 本地补丁的 cpui-render 0.3.0（Wayland memfd 改用 SYS_memfd_create 兼容 glibc 2.23）
├── vendor/x11rb/       本地补丁的 x11rb 0.13.2（旧版 libxcb 缺少 FD 传递符号时回退 xcb_send_fd + xcb_send_request64）
├── NOTICE              MIT + 第三方许可声明
└── .github/workflows/  CI（测试、X11/Wayland 冒烟、打包）与 Release（glibc 2.23 基线发布）
```

## 许可证

MIT，见 [`LICENSE`](LICENSE)。界面依赖 CPUI（Apache-2.0），发行时随附第三方许可与 NOTICE。
