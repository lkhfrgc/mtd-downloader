# MTD 多线程下载器

一个独立的 Windows 桌面下载器，也是一套给脚本和 AI 助手使用的 Rust 下载引擎与 CLI。它把多线程 Range 下载、可验证的断点续传、慢段拆分、任务队列和全局限速放进同一个程序。不需要 Python，不需要在浏览器里打开，也不需要本地服务器。

> v2.0 由 Rust 核心重写。旧版 Python 脚本和 Tkinter 窗口仍保留在 Git 标签 `v1.2.0-python` 中，便于对照与回滚。

## 为什么用起来不一样

- **打开就是下载器**：开始菜单或桌面图标打开独立窗口。生产版本把前端资源嵌入应用，使用系统 WebView2 显示界面；不启动浏览器，不监听端口，关闭窗口可留在托盘继续下载。
- **粘贴即可开始**：一次粘贴多个链接，默认保存到系统“下载”文件夹。分隔线以下的任务列表是主界面，高级连接、限速、校验和与请求头按需展开。
- **一个文件暂停，不影响其他任务**：等待、下载、校验、暂停、失败和完成都有独立状态与下一步操作；失败只影响自己。
- **可靠的续传**：状态由引擎写入和读取，不用界面去猜另一个进程的 `.part.json`。远端文件改变、状态损坏或无法确认身份时不会把两个版本拼在一起。
- **真正常用**：每个任务可单独设连接数与限速，队列有并发上限，全局限速在所有任务间共享；无 Range 的服务器自动退回单流；429/503 会退避重试。
- **结果可相信**：写入有界分块、检查点原子更新、完成前核验长度和 SHA-256，通过后才知道完成；最终文件只会被显式覆盖。
- **同一引擎给人和助手用**：桌面、`mtd` CLI 与 DSH 技能共享 `mtd-core`。CLI 退出码和 JSON 结果适合自动化，不需要解析进度条。

## 安装

构建产物位于 `src-tauri/target/release/bundle/nsis/`，运行其中的 `MTD 多线程下载器_2.0.0_x64-setup.exe`，按当前用户安装后从开始菜单启动。也可以直接运行：

```powershell
.\src-tauri\target\release\mtd-desktop.exe
```

系统需要 WebView2 Runtime（Windows 11 自带；Windows 10 若缺失，Tauri 安装程序会引导安装）。应用不包含浏览器、Node 或 Python 运行时。

DSH 技能安装在 `C:\Users\lzy\.dsh\skills\multithread-download`，入口见该目录下的 `SKILL.md`。技能运行时使用 `bin\mtd.exe`，不再调用 `scripts\download.py`。

## 桌面界面

| 位置 | 作用 |
|---|---|
| 顶栏 | 状态筛选、搜索、新建下载、设置；显示当前速度与活跃任务数 |
| 任务卡片 | 进度、已下载/总大小、速度、剩余时间或当前阶段；暂停/继续/重试/打开等上下文操作 |
| 新建下载 | 多行链接、保存目录、默认连接策略；高级区提供连接数、自适应、该任务限速、冲突策略、SHA-256、请求头 |
| 底栏 | 全局速度上限、同时下载任务数入口、打开下载目录、通知与托盘设置 |
| 设置 | 默认保存目录、默认连接数、自适应、并发、全局限速、默认冲突策略、关闭行为、下载完成通知、启动恢复未完成任务 |

- `Ctrl+N` 新建下载，`Ctrl+F` 搜索，`Ctrl+Enter` 提交新建对话框，`Esc` 关闭对话框。
- **暂停**保留可续传数据；**继续**会用当前网络重新建立请求。**重试**只重试失败任务。
- **移除**默认只移除列表记录，已完成文件不会删除。勾选“同时删除未完成文件”时仅清理 `.part`、`.part.json` 等下载中间文件，不清理最终文件。
- 关闭窗口默认进入托盘，托盘菜单有显示主窗口与退出。彻底退出时未完成任务的状态保留，下次启动可按设置继续。
- 成功策略中的“跳过”不会改动已有文件；默认冲突策略是自动重命名，绝不无提示覆盖最终文件。

## 命令行

构建 CLI：

```powershell
cargo build --release -p mtd-cli
$mtd = '.\target\release\mtd.exe'
& $mtd --help
```

常用示例：

```powershell
# 一个文件；-d 是目录，-o 可以是路径/文件名
& $mtd 'https://example.com/model.bin' -d 'D:\Downloads' -n 16 --adaptive --limit-rate 20M --json

# 批量；失败不挡其他任务，最多同时 3 个
& $mtd --urls-file urls.txt -d 'D:\Downloads' --jobs 3 --jobs 3 --fail-fast:$false --json

# 校验、重名处理、请求头
& $mtd $url -o 'D:\Downloads\report.pdf' --sha256 $sha --conflict rename -H 'Authorization: Bearer ...'
```

`--limit-rate` 支持 `500K`、`2M`、`1G` 等写法，0 表示不限；`-n` 范围 1–32；`--retries` 为每个分段的网络重试次数。完整参数、JSON 字段与退出码见 [CONTRACT.md](CONTRACT.md)。

关键退出码：`0` 成功或按策略跳过，`2` 参数/URL，`3` 传输或磁盘，`4` 校验失败，`5` 目标已存在，`6` 同一目标已有写入者，`130` 被 Ctrl+C 或暂停打断。`--json` 始终在标准输出给出一份可解析的结果；日志和错误提示去标准错误。

被打断后，使用同一 URL 与同一目标位置重新执行即可续传。**不要手工删除 `.part` 或 `.part.json`**；`--clean` 用于确认没有写入者后清除某个目标的中间状态（会重新下载，不是续传）。

## 完整性、隐私与边界

- 只有 HTTP(S) 直链文件。网页视频、HLS/DASH、BitTorrent、FTP 不在范围内；不会绕过登录墙、DRM 或站点下载限制。
- 下载中禁用透明内容解码，避免压缩传输改变字节偏移；每个 Range 响应都检查 `Content-Range` 和总长，并核对 ETag/Last-Modified。
- 无强验证器、断点不自洽或远端内容已改变时，不会盲目拼接：能安全重新规划就重下，否则给出清楚的错误。所有下载都计算 SHA-256（除非显式 `--no-hash`），预期值不符时不会发布为最终文件。
- 同一目标同时只有一个引擎写入者，使用操作系统文件锁句柄，不单凭 PID 文件判断。CLI 与桌面同时操作同一目标时后者会得到明确占用提示。
- 携带授权/令牌的请求头默认不写入磁盘；桌面任务可通过“记住此任务的授权”选择保存到系统凭据库。日志、JSON 与错误信息不会回显这些值。
- 遵循源站许可与访问规则；能发 HTTP 请求不等于被允许批量下载。

## 结构

```text
crates/mtd-core/       Rust 下载引擎（HTTP 探测、分段传输、状态、校验、限速、清理）
crates/mtd-cli/        mtd 命令行与批处理
src-tauri/             独立桌面应用的后端：队列、SQLite、设置、托盘、IPC
desktop/               React + TypeScript 界面（构建后嵌入应用）
docs/DESIGN.md         产品、状态机、数据流与完成标准
SKILL.md               DSH 技能入口
CONTRACT.md             CLI 契约
references/            迁移、故障排查
```

数据保存在当前用户的应用数据目录（Windows 下位于 `%LOCALAPPDATA%\local.mtd.downloader` 或相邻的漫游配置目录，具体由 Tauri/系统目录 API 决定）；下载文件本身只写入你选择的保存目录。数据库使用 SQLite，任务配置不保存明文授权头。

## 开发与验证

```powershell
cargo test --workspace
cargo check --workspace
npm run build        # TypeScript 检查与前端生产构建

# 独立安装包（需要 Tauri CLI 与 NSIS）
cargo install tauri-cli --version '^2' --locked
cargo tauri build
```

前端开发服务器 `npm run dev` 只用于开发；最终用户从不访问它。更多细节与设计取舍见 [docs/DESIGN.md](docs/DESIGN.md)。

## 许可

MIT。
