# 多线程下载器（桌面 UI）

双击桌面上的 **多线程下载器** 快捷方式即可启动。它调用已安装的
`multithread-download` 技能里的 `scripts/download.py`，提供点击式操作。

## 功能

- 一次粘贴/输入多个链接，按顺序下载；失败继续，逐个显示状态
- 保存目录选择、连接数（1–32）、自适应拆分、总限速、覆盖已有文件
- 可选 SHA-256 校验（仅单链接）、自定义请求头（Cookie/Referer 等）
- 实时进度：通过目标目录里的 `*.part.json` 读取，不额外发请求
- 取消/关闭后已下载部分保留；重新开始同一链接会自动续传
- 双击任务行打开文件；一键打开下载目录；运行日志

## 参数说明

| 选项 | 说明 |
|---|---|
| 连接数 | 同时连接数；普通模式立即开这么多段 |
| 自适应 | 从一半连接起步，按各分段实时速率拆分慢段，上限为连接数；慢网络可关闭 |
| 总限速 | 所有分段/任务共享的进程级限速，例如 2M、500K；选“不限速”不限制 |
| SHA-256 | 64 位十六进制；仅单个链接时生效，校验失败不会生成最终文件 |
| 请求头 | 每行 `名称: 值`，例如 `Cookie: session=...`；也可放 Referer/Authorization |

## 续传

下载中断（取消、关闭窗口、网络失败）后，保持链接和保存目录不变，重新点击
**开始下载** 即可从断点继续；不要手动删除 `<文件>.part` 和 `<文件>.part.json`。
若要彻底重来，勾选“覆盖已有文件”。

## 依赖与文件位置

- Python 3.8+（本机 `D:\ToCode\SDK\miniconda3\pythonw.exe`）
- 已安装技能：`C:\Users\lzy\.dsh\skills\multithread-download`
- UI 源码（开发）：`D:\Progect\插件开发\多线程下载\ui\downloader_gui.py`
- UI 运行副本：`C:\Users\lzy\.dsh\skills\multithread-download\ui\downloader_gui.py`
- 设置：`%APPDATA%\MultithreadDownloadUI\settings.json`
- 界面日志：`%APPDATA%\MultithreadDownloadUI\ui.log`

更新 UI 后，把开发目录的 `downloader_gui.py` 复制到技能 `ui\` 目录即可；
快捷方式无需重建。若快捷方式丢失，运行 `ui\create_shortcut.ps1` 重新创建。

## 自检

```powershell
python "D:\Progect\插件开发\多线程下载\ui\downloader_gui.py" --self-test
python "D:\Progect\插件开发\多线程下载\ui\downloader_gui.py" --integration-test
```

`--integration-test` 会启动本地 HTTP 服务、真实走一遍“开始下载 → 进度 →
完成”的链路并校验文件大小。
