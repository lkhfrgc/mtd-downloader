# MTD 多线程下载器

一个独立的 Windows 桌面下载器，也是一套给脚本和 AI 助手使用的 Rust 下载引擎与 CLI。它把多线程 Range 下载、可验证的断点续传、慢段拆分、任务队列和全局限速放进同一个程序。不需要 Python，不需要在浏览器里打开，也不需要本地服务器。

> v2.0 是 Rust 重写版。旧版 Python 脚本和 Tkinter 窗口仍保留在 Git 标签 `v1.2.0-python` 中，便于对照与回滚。

## 为什么用起来不一样

- **打开就是下载器**：开始菜单或桌面图标打开独立窗口。界面资源被编译进可执行文件，由系统 WebView2 在应用自己的窗口内显示；不启动浏览器、不打开标签页、不监听 HTTP 端口，运行时不依赖 Node 或 Python。
- **粘贴即可开始**：一次粘贴多个链接，默认保存到系统“下载”文件夹。复杂选项收在“高级选项”里，默认值能处理大多数下载。
- **任务属于队列**：等待、下载、暂停、校验、失败和完成都有独立状态与下一步操作；一个任务失败不会挡住其他任务。移除记录和删除已下载文件是两件事。
- **可靠的续传**：状态由引擎写入和读取；界面从引擎事件得到进度，不猜另一个进程的 `.part.json`。远端文件改变、状态损坏或无法确认版本时，不会把两个版本拼在一起。
- **真正常用**：每个任务可单独设连接数与限速，队列有并发上限，全局限速在所有任务间共享；无 Range 的服务器自动退回单流；429/503 会退避重试。
- **结果可相信**：有界分块写入、检查点原子更新、完成前核验长度与 SHA-256；校验和原子改名都通过后才显示完成。已有最终文件只会被显式覆盖。
- **同一引擎给人和助手用**：桌面、`mtd` CLI 与 DSH 技能共享 `mtd-core`。CLI 退出码和 JSON 结果适合自动化，不需要解析进度条。

## 界面

主窗口采用 Windows 11 Fluent 风格的紧凑布局，标题栏自绘并跟随系统明暗主题：左侧是 MTD 图标和页面名，右侧是最小化/最大化/关闭。没有浏览器地址栏或标签页。

| 区域 | 作用 |
|---|---|
| 顶部页签 | 全部任务、下载中、已暂停、已完成、失败；带实时数量 |
| 工具栏 | 搜索、排序、全部暂停/全部继续、设置、新建下载、当前合计速度 |
| 任务列表 | 文件名、状态、来源主机、保存路径、进度、已下载/总大小、速度、剩余时间；展开一行可看完整链接和路径并复制 |
| 任务操作 | 暂停、继续、重试、打开文件、打开所在文件夹、移除；随状态只显示合适的动作 |
| 新建下载 | 多行链接、保存目录、链接探测；高级区可设置连接数、自适应、本任务限速、冲突策略、请求头、SHA-256 |
| 设置 | 默认保存目录、默认连接数、新任务默认自适应、同时下载数（1–16）、全局限速、默认冲突策略、关闭到托盘、完成通知、启动时自动继续未完成任务 |
| 状态栏 | 任务/下载中数量、合计速度、全局限速、打开下载文件夹 |

- `Ctrl+N` 新建下载，`Ctrl+F` 搜索，`Ctrl+Enter` 提交新建对话框，`Esc` 关闭对话框。
- **暂停**保留可续传数据；**继续**会重新探测资源并用已保存的检查点继续；**重试**只重试失败任务。移除正在运行的任务会先停止它。
- **移除**默认只移除列表记录。对话框里的“同时删除未完成文件”仅在任务未完成时清理 `.part` / `.part.json`，从不会删除已完成的最终文件。
- 关闭窗口默认进入托盘，托盘菜单可显示主窗口或退出。关闭到托盘时下载不会中断；从托盘彻底退出时，检查点保留，下次启动按 `auto_resume` 设置决定是自动继续还是显示为已暂停。
- 默认冲突策略是自动重命名（`name (1).ext`），不会无提示覆盖最终文件。策略“跳过”不会改动已有文件；“覆盖”只有用户主动选择才生效。
- 应用会自动记住设置与任务历史。它们存放在 `%LOCALAPPDATA%\MultithreadDownload`（`mtd.sqlite3` 及其 WAL 文件）；下载文件只写入你选择的目录。

## 安装与构建

`dist\MTD-Setup-2.0.0-x64.exe` 是本机生成的当前用户安装包（`dist\` 不入库）。它由 `packaging\windows\installer.nsi` 与 `build.ps1` 使用 NSIS 3 构建：安装到 `%LOCALAPPDATA%\Programs\MTD`，创建开始菜单与桌面快捷方式，写入当前用户的卸载项；不需要管理员权限。卸载不会删除已完成的下载文件、任务历史或设置。

- 双击 `dist` 中的安装包，或运行 `powershell -NoProfile -ExecutionPolicy Bypass -File packaging\windows\install.ps1`（加 `-Silent` 可静默安装）。安装脚本先把安装包暂存到临时目录再启动；当仓库目录继承了“禁止删除子目录”的 ACL（例如本机的 DSH 工作区）时，直接启动 NSIS 会立即以代码 2 退出，这个脚本可避开该情况。
- 程序使用系统 WebView2 Runtime（Windows 11 自带；部分 Windows 10 需要先安装 Microsoft Edge WebView2 Runtime），不需要 Node、Python 或浏览器。界面资源编进可执行文件，只由应用自己的 WebView2 窗口加载，不访问 localhost。
- DSH 技能安装在 `C:\Users\lzy\.dsh\skills\multithread-download`，入口见该目录下的 `SKILL.md`。技能包含 `bin\mtd.exe`、`CONTRACT.md` 和参考资料，不再调用旧的 `scripts\download.py`。桌面安装包和 CLI 是两个独立产物：安装包只装桌面应用；CLI 二进制供命令行与技能使用。

## 命令行

先构建 CLI：

```powershell
$env:CARGO_TARGET_DIR = 'D:\Progect\mtd-build'   # 工作区路径含中文时避开 MSVC c1.dll / D8050 问题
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

- 只处理 HTTP(S) 直链文件。网页视频、HLS/DASH、BitTorrent、FTP 不在范围内；不会绕过登录墙、DRM 或站点下载限制。
- 下载中禁用透明内容解码，避免压缩传输改变字节偏移；每个 Range 响应都检查 `Content-Range` 和总长，并核对 ETag/Last-Modified。
- 无强验证器、断点不自洽或远端内容已改变时，不会盲目拼接：能安全重新规划就重下，否则给出清楚的错误。所有下载都计算 SHA-256（除非显式 `--no-hash`），预期值不符时不会发布为最终文件。
- 同一目标同时只有一个引擎写入者，使用操作系统文件锁，不单凭 PID 文件判断。CLI 与桌面同时操作同一目标时，后来者会得到明确占用提示。
- **CLI** 的请求头只用于本次进程，不写入磁盘。**桌面**为了支持重启后续传，会把带请求头的任务内容加密保存到系统凭据库（Windows Credential Manager）；SQLite 只记录 `has_headers`，任务结束或移除时清理凭据。日志、JSON 与错误信息不回显请求头的值。
- 遵循源站许可与访问规则；能发 HTTP 请求不等于被允许批量下载。

## 结构

```text
crates/mtd-core/       Rust 下载引擎（HTTP 探测、分段传输、状态、校验、限速、清理）
crates/mtd-cli/        mtd 命令行与批处理
src-tauri/             独立桌面应用的后端：队列、SQLite、设置、托盘、IPC
desktop/               React + TypeScript 界面（构建后嵌入应用）
docs/DESIGN.md         产品、状态机、数据流与完成标准
SKILL.md               DSH 技能入口
CONTRACT.md            CLI 契约
references/            迁移、故障排查
```

## 开发与验证

```powershell
$env:CARGO_TARGET_DIR = 'D:\Progect\mtd-build'
npm.cmd install
npm.cmd run build                         # 前端 TypeScript 检查与生产构建
cargo test --workspace --all-targets
cargo check --workspace

# 独立桌面程序与当前用户安装包
cargo build --release -p mtd-desktop --features tauri/custom-protocol
powershell -NoProfile -ExecutionPolicy Bypass -File packaging\windows\build.ps1 `
  -AppExe "$env:CARGO_TARGET_DIR\release\mtd-desktop.exe"
```

开发时若直接调用 `cargo build --release -p mtd-desktop`，必须带 `--features tauri/custom-protocol`；不带这个特性时构建出来的是开发版窗口，会尝试连接 Vite 开发服务器（`http://localhost:1420`），终端用户不应使用这种构建。`npm.cmd run dev` 仅用于开发，打包后的程序不会访问它。Tauri 自带 bundler 也会尝试从 GitHub 下载 NSIS 辅助工具，本机访问不稳定，因此发布安装包使用上面的 `packaging\windows` 流程。

更多设计取舍与验证边界见 [docs/DESIGN.md](docs/DESIGN.md)。

## 许可

MIT。
