# MTD 多线程下载器

一个独立的 Windows 桌面下载器，也是一套给脚本和 AI 助手使用的 Rust 下载引擎与 CLI。它把多线程 Range 下载、可验证的断点续传、慢段拆分、队列、下载时段、自动分类、自动重试和全局限速放进同一个程序。不需要 Python，不需要在浏览器里打开，也不需要本地服务器。

最新 Windows 安装包见 [GitHub Releases](https://github.com/lkhfrgc-agent/mtd-downloader/releases)。

> v2.0 是 Rust 重写版，v2.1 在此基础上补齐了日常下载管理最常用的工作流。旧版 Python 脚本和 Tkinter 窗口仍保留在 Git 标签 `v1.2.0-python` 中，便于对照与回滚。

## 2.1 的主要新增

- **多个队列**：除默认队列外可新建队列；每个队列有独立的并发数、默认保存目录、暂停状态和顺序。任务可指定队列，并可在队列内按手动顺序排队。
- **按时间运行**：为队列启用星期 + 起止时间窗，时间窗外只排队不开始；支持跨午夜（例如 22:00–06:00），跨午夜部分归开始那天。应用需要正在运行（可以最小化到托盘）；内置调度器约每 15 秒检查一次，应用未运行时不会到点启动。
- **队列完成动作**：队列中最后一个未处理任务也完成时，可打开刚下载的文件或所在文件夹。失败或暂停的兄弟任务会阻止触发。
- **自动分类**：内置视频、音频、文档、压缩包、程序、图片六类；可按扩展名开关本次自动归档，也可在设置中管理分类名称、目录和扩展名。同一扩展名只能属于一个分类；命中分类时使用分类目录。
- **自动重试**：可配置最多尝试次数和首次等待；只对网络错误、超时、HTTP 408/425/429/5xx 这类可能自愈的失败，以指数退避重新排队（上限一小时）。认证失败、404/410、校验失败、磁盘错误等不会自动循环重试。
- **浏览器接管**：附带 Edge / Chrome Manifest V3 扩展。安装后可在扩展页加载 `extension` 文件夹；支持自动接管浏览器下载、右键下载链接/媒体，以及从弹窗把当前页面链接交给 MTD。原生主机 `mtd-bridge.exe` 仅通过本机带令牌的回环连接转发到桌面应用。
- **剪贴板捕获**：开启后，复制单条 HTTP(S) 链接会打开已预填的新建下载对话框；不会自动开始下载，同一个链接不会反复弹出。

## 为什么用起来不一样

- **打开就是下载器**：开始菜单或桌面图标打开独立窗口。界面资源被编译进可执行文件，由系统 WebView2 在应用自己的窗口内显示；不启动浏览器、不打开标签页、不访问 localhost 开发服务器。
- **粘贴即可开始**：一次粘贴多个链接，默认保存到系统“下载”文件夹。复杂选项收在“高级选项”里，默认值能处理大多数下载。
- **像桌面程序，而不是窄网页**：无系统标题栏的自绘窗口、Windows 11 Mica 材质、跟随系统明暗主题和 Fluent 风格的页签/列表。界面通过“队列”和“设置”两个入口收拢高级选项。
- **可靠的续传**：状态由引擎写入和读取；界面从引擎事件得到进度，不猜另一个进程的 `.part.json`。远端文件改变、状态损坏或无法确认版本时，不会把两个版本拼在一起。
- **任务属于队列**：等待、下载、暂停、校验、失败和完成都有独立状态与下一步操作；一个任务失败不会挡住其他任务。移除记录和删除已下载文件是两件事。
- **结果可相信**：有界分块写入、检查点原子更新、完成前核验长度与 SHA-256；校验和原子改名都通过后才显示完成。已有最终文件只会被显式覆盖。
- **同一引擎给人和助手用**：桌面、`mtd` CLI 与 DSH 技能共享 `mtd-core`。CLI 退出码和 JSON 结果适合自动化，不需要解析进度条。

## 界面

主窗口采用 Windows 11 Fluent 风格的紧凑布局，标题栏自绘并跟随系统明暗主题：左侧是 MTD 图标和页面名，右侧是最小化/最大化/关闭。

| 区域 | 作用 |
|---|---|
| 顶部页签 | 全部任务、进行中、已暂停、已完成、失败；带实时数量 |
| 工具栏 | 搜索、排序、队列筛选、全部暂停/全部继续、队列、设置、新建下载 |
| 任务列表 | 文件名、状态、来源主机、保存路径、进度、已下载/总大小、速度；展开一行可看完整链接和路径并复制 |
| 任务操作 | 暂停、继续、重试、打开文件、打开所在文件夹、移除；随状态只显示合适的动作 |
| 新建下载 | 多行链接、目标队列、按类型自动归档开关、保存目录、链接探测；高级区可设置连接数、自适应、本任务限速、冲突策略、请求头、SHA-256 |
| 队列管理 | 新建/删除/排序队列，设置并发数、队列默认目录、时间段与星期、队列完成动作，暂停/继续队列 |
| 设置 | 默认目录与连接数、同时任务数、全局限速、默认冲突策略、自动归档、剪贴板监听、浏览器接管、自动分类规则、自动重试、托盘、通知、启动自动续传 |

- `Ctrl+N` 新建下载，`Ctrl+F` 搜索，`Ctrl+Enter` 提交新建对话框，`Esc` 关闭对话框。
- **暂停**保留可续传数据；**继续**会重新探测资源并用已保存的检查点继续；**重试**只重试失败任务。移除正在运行的任务会先停止它。
- **移除**默认只移除列表记录。对话框里的“同时删除未完成文件”仅在任务未完成时清理 `.part` / `.part.json`，从不会删除已完成的最终文件。
- 关闭窗口默认进入托盘，托盘菜单可显示主窗口或退出。关闭到托盘时下载与队列调度继续；从托盘彻底退出后，按 `auto_resume` 设置决定下次启动是继续还是显示为已暂停。
- 默认冲突策略是自动重命名（`name (1).ext`），不会无提示覆盖最终文件。策略“跳过”不会改动已有文件；“覆盖”只有用户主动选择才生效。
- 应用设置、队列、分类与任务历史保存在 `%LOCALAPPDATA%\MultithreadDownload`（`mtd.sqlite3` 及其 WAL 文件）；下载文件只写入你选择的目录。

### 状态与重试

- `排队中` 包含等待并发名额、等待队列时间窗和等待自动重试；等待时间窗的卡片显示“等待可用的下载位”，等待重试的卡片显示“等待重试”和次数。
- 自动重试默认最多 3 次，首次等待 5 秒，之后 10、20 秒……最长 1 小时；它是管理层的任务重试。单个传输内部还有自己的网络退避，两层不会互相取消。
- 队列被暂停时，其中的排队任务会显示为已暂停并记住队列暂停原因；继续队列会重新让它们进入调度。任务本身的暂停与队列暂停彼此独立。
- 所有“现在是否允许启动”的判断使用本机时区。只有启动新任务受时间窗限制；已经开始的下载不会因为窗口到点结束而被强制切断。

### 自动分类

- 设置 →“自动分类规则”可编辑分类名、目录与扩展名列表；新任务默认自动归档，新建对话框可只对本次关闭。
- 分类在文件名确定后、正式下载前应用；匹配到分类后使用分类目录而不是队列/全局目录。未匹配的分类扩展名保持原目录。
- 自动分类只在新任务第一次准备时决定目录；同一个任务重试或续传不会重新按分类搬家。要移动已下载文件请用资源管理器。

## 浏览器接管与剪贴板

安装包会把 `mtd-bridge.exe` 和 `extension` 放到 `%LOCALAPPDATA%\Programs\MTD`，并调用 `mtd-bridge.exe register` 将原生消息主机登记到当前用户的 Chrome 与 Edge 注册表（`HKCU\Software\...\NativeMessagingHosts\com.mtd.downloader`）。卸载时注销。

1. 安装或更新 MTD 2.1，并保持桌面应用正在运行；设置里的“接收浏览器扩展交来的下载”需要开启（首次安装默认开启）。
2. 打开 `edge://extensions/` 或 `chrome://extensions/`，启用“开发人员模式”，选择“加载解压缩的扩展”，指向 `%LOCALAPPDATA%\Programs\MTD\extension`。仓库中的 `extension/` 是该文件夹的源。
3. 扩展弹窗可切换“自动接管浏览器下载”和“发送本机登录 Cookie”。自动接管默认开启：浏览器发起的 HTTP(S) 下载会被取消并转交 MTD；只有得到 MTD 确认后才放弃浏览器下载，握手失败会恢复浏览器下载。
4. 右键链接、图片或媒体，选择“使用 MTD 下载链接”或“使用 MTD 下载此媒体”。发送 Cookie 只用于需要登录的直接下载，数据仅在本机回环连接和桌面凭据库中流转。
5. 浏览器发起的下载在未命中分类时进入默认队列；扩展当前只向默认队列提交，之后可在任务列表里管理。

剪贴板监听在“设置 → 自动化与重试”中开关。它只对单条 http(s) 链接生效，会把链接填进新建下载窗口，不会绕过确认直接入队；同一条链接连续复制不会重复弹窗。应用未运行或在启动时已有的旧剪贴板内容不会触发。

## 安装与构建

`dist\MTD-Setup-2.1.0-x64.exe` 是当前用户安装包（`dist\` 不入库），GitHub Releases 也提供同一文件。它由 `packaging\windows\installer.nsi` 与 `build.ps1` 使用 NSIS 3 构建：安装到 `%LOCALAPPDATA%\Programs\MTD`，创建开始菜单与桌面快捷方式，写入当前用户的卸载项；不需要管理员权限。卸载不会删除已完成的下载文件、任务历史或设置。

- 双击 `dist` 中的安装包，或运行 `powershell -NoProfile -ExecutionPolicy Bypass -File packaging\windows\install.ps1`（加 `-Silent` 可静默安装）。安装脚本先把安装包暂存到临时目录再启动；当仓库目录继承了“禁止删除子目录”的 ACL（部分受限工作区会出现）时，直接启动 NSIS 会立即以代码 2 退出，这个脚本可避开该情况。
- 安装器与本机构建的 exe 没有商业 Authenticode 签名；Windows SmartScreen 首次运行可能显示提示。只运行你信任的本地构建产物；若选择继续，SmartScreen 的记忆按当前用户保存。
- 程序使用系统 WebView2 Runtime（Windows 11 自带；部分 Windows 10 需要先安装 Microsoft Edge WebView2 Runtime），不需要 Node、Python 或浏览器。界面资源编进可执行文件，只由应用自己的 WebView2 窗口加载，不访问 localhost。
- DSH 技能可安装在 DSH 的技能目录（例如 `%USERPROFILE%\.dsh\skills\multithread-download`），入口见该目录下的 `SKILL.md`。技能包含 `bin\mtd.exe`、`CONTRACT.md` 和参考资料，不再调用旧的 `scripts\download.py`。桌面安装包和 CLI 是两个独立产物：安装包只装桌面应用；CLI 二进制供命令行与技能使用。

从 v2.0 升级：运行 2.1 安装器即可覆盖主程序；新增的 `mtd-bridge.exe` 与 `extension` 会一起安装并注册。SQLite 数据自动迁移到新版本（新增队列/分类表与任务字段，旧任务默认回到默认队列）。2.0 的 `dist\MTD-Setup-2.0.0-x64.exe` 不再需要。

## 命令行

先构建 CLI：

```powershell
$env:CARGO_TARGET_DIR = 'C:\mtd-build'   # 使用较短的纯英文路径，避开 MSVC c1.dll / D8050 问题
cargo build --release -p mtd-cli
$mtd = "$env:CARGO_TARGET_DIR\release\mtd.exe"
& $mtd --help
```

常用示例：

```powershell
# 一个文件；-d 是目录，-o 可以是文件路径
& $mtd 'https://example.com/model.bin' -d 'D:\Downloads' -n 16 --adaptive --limit-rate 20M --json

# 批量：从文件读链接，最多同时下载 3 个，失败不阻止其余任务
& $mtd --urls-file urls.txt -d 'D:\Downloads' --jobs 3 --json

# 校验、重名处理、请求头
& $mtd $url -o 'D:\Downloads\report.pdf' --sha256 $sha --conflict rename -H 'Authorization: Bearer ...'
```

`--limit-rate` 支持 `500K`、`2M`、`1G` 等写法，0 表示不限；`-n` 范围 1–32；`--retries` 是每个分段的网络重试次数；`--fail-fast` 让批处理在首个失败后不再启动新链接（已开始的仍会完成）。完整参数、JSON 字段与退出码见 [CONTRACT.md](CONTRACT.md)。

关键退出码：`0` 成功或按策略跳过，`2` 参数/URL，`3` 传输或磁盘，`4` 校验失败，`5` 目标已存在，`6` 同一目标已有写入者，`130` 被 Ctrl+C 或暂停打断。`--json` 在标准输出给出一份可解析的结果；日志和错误提示去标准错误。

被打断后，使用同一 URL 与同一目标位置重新执行即可续传。不要手工删除 `.part` 或 `.part.json`；`--clean` 用于确认没有写入者后清除某个目标的中间状态（这是放弃已下载的部分，不是续传）。

## 完整性、隐私与边界

- 只处理 HTTP(S) 直链文件。网页视频嗅探/流媒体封装、HLS/DASH、BitTorrent、FTP、磁力链接、账号云同步、远程下载服务不在范围内；不会绕过登录墙、DRM 或站点下载限制。
- 下载中禁用透明内容解码，避免压缩传输改变字节偏移；每个 Range 响应都检查 `Content-Range` 和总长，并核对 ETag/Last-Modified。
- 无强验证器、断点不自洽或远端内容已改变时，不会盲目拼接：能安全重新规划就重下，否则给出清楚的错误。所有下载都计算 SHA-256（除非显式 `--no-hash`），预期值不符时不会发布为最终文件。
- 同一目标同时只有一个引擎写入者，使用操作系统文件锁，不单凭 PID 文件判断。CLI 与桌面同时操作同一目标时，后来者会得到明确占用提示。
- **CLI** 的请求头只用于本次进程，不写入磁盘。**桌面**为了支持重启后续传，会把带请求头的任务内容加密保存到系统凭据库（Windows Credential Manager）；SQLite 只记录 `has_headers`，任务结束或移除时清理凭据。浏览器扩展发送的 Cookie 也存入同一凭据库。日志、JSON 与错误信息不回显值。
- 浏览器接管只接受扩展通过带本机随机令牌的回环端口交来的请求；原生主机注册与卸载只修改当前用户的 Chrome/Edge 注册表项。剪贴板监听只读取文本中的链接。
- 遵循源站许可与访问规则；能发 HTTP 请求不等于被允许批量下载。

## 结构

```text
crates/mtd-core/       Rust 下载引擎（HTTP 探测、分段传输、状态、校验、限速、清理）
crates/mtd-cli/        mtd 命令行与批处理
crates/mtd-bridge/     浏览器原生消息主机（Chromium/Edge <-> 本机回环接管）
src-tauri/             独立桌面应用后端：队列、计划、重试、分类、SQLite、托盘、IPC
desktop/               React + TypeScript 界面（构建后嵌入应用）
extension/             Edge / Chrome Manifest V3 接管扩展源码
packaging/windows/     当前用户 NSIS 安装器、构建与安装脚本
docs/DESIGN.md         产品、状态机、数据流与完成标准
SKILL.md               DSH 技能入口
CONTRACT.md            CLI 契约
references/            迁移、故障排查
```

## 开发与验证

```powershell
$env:CARGO_TARGET_DIR = 'C:\mtd-build'
npm.cmd install
npm.cmd run build                         # 前端 TypeScript 检查与生产构建
cargo test --workspace --all-targets
cargo check --workspace

# 独立桌面程序、原生主机与当前用户安装包
cargo build --release -p mtd-bridge -p mtd-cli
cargo build --release -p mtd-desktop --features tauri/custom-protocol
powershell -NoProfile -ExecutionPolicy Bypass -File packaging\windows\build.ps1 `
  -AppExe "$env:CARGO_TARGET_DIR\release\mtd-desktop.exe"
```

开发时若直接调用 `cargo build --release -p mtd-desktop`，必须带 `--features tauri/custom-protocol`；不带这个特性时构建出来的是开发版窗口，会尝试连接 Vite 开发服务器（`http://localhost:1420`），终端用户不应使用这种构建。`npm.cmd run dev` 仅用于开发，打包后的程序不会访问它。Tauri 自带 bundler 会尝试从 GitHub 下载 NSIS 辅助工具，网络访问可能不稳定，因此发布安装包使用上面的 `packaging\windows` 流程。原生消息主机只有安装在 `%LOCALAPPDATA%\Programs\MTD\mtd-bridge.exe` 并由安装器执行 `register` 后才可用于浏览器；不要从仓库或构建目录直接注册一个稍后会被删除的路径。

更多设计取舍与验证边界见 [docs/DESIGN.md](docs/DESIGN.md)。

## 许可

MIT，见 [LICENSE](LICENSE)。
