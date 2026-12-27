# Macast 1.1

**让 Windows 电脑接收手机投屏，也能把正在播放的媒体链接投到电视。**

Macast 是一款常驻系统托盘的 DLNA 工具。手机和电脑连上同一个局域网后，就可以在支持 DLNA 的视频或音乐应用里选择这台电脑播放。想换到大屏时，打开控制台，选择电视或投影仪即可。

[快速开始](#快速开始) · [投到电视](#投到电视) · [FloePlayer](#floeplayer) · [常见问题](#常见问题) · [源码构建](#源码构建)

![Macast 1.1 中文控制台，显示设备名称、本机播放控制和 FloePlayer 链接面板](docs/console.png)

## 快速开始

1. 在本仓库的 **Releases** 页面下载 Windows x64 便携包 `Macast-1.1-win64.zip`。
2. 完整解压，保留 `mpv` 和 `Floe` 文件夹，双击 `Macast.exe`。便携包已包含 MPV 和 Floe 读取器所需的运行库。
3. 在浏览器打开的控制台中查看设备名称。需要改名时，进入 **设置 → 设备名称**，修改后保存。
4. 手机和电脑连接同一局域网。在手机应用里点击投屏图标，选择刚才的设备名称。

关闭控制台网页后，Macast 会继续在后台接收投屏。左键单击托盘图标重新打开控制台，右键菜单可以复制 Floe 链接、打开投屏页或退出程序。

> Macast 通过 DLNA 传递媒体地址，由接收端加载播放。手机应用需要支持 DLNA 投放，整个手机桌面的实时镜像不在支持范围内。

## 播放与控制

| 使用场景 | 操作 |
| --- | --- |
| 手机投到电脑 | 在手机应用的投屏列表中选择电脑 |
| 在电脑打开媒体链接 | 进入 **投屏**，粘贴 HTTP 或 HTTPS 地址，选择 **本机** |
| 控制本机 MPV | 在 **控制台** 暂停、继续、停止、拖动进度条、调节音量或静音 |
| 切换播放器 | 在 **设置** 里选择 MPV、FloePlayer 或 PotPlayer，也可以填写播放器 EXE 的完整路径 |
| 登录时启动 | 在 **设置 → Windows 集成** 中开启，也可在此添加或移除开始菜单快捷方式 |

自动选择时依次查找 MPV、FloePlayer、PotPlayer。MPV 支持双向播放控制和进度回传。FloePlayer、PotPlayer 需要另行安装，主要用于打开媒体链接。

## 投到电视

1. 打开 **投屏**，粘贴链接，或选择 **使用 Floe 链接**、**当前媒体**。
2. 点击 **搜索设备**，在播放设备下拉框中选中支持 DLNA 的电视、盒子或投影仪。
3. 点击 **开始播放**。投放后可在同一页面继续、暂停或停止播放。

电视会自行请求媒体地址。仅电脑可访问的本地路径、依赖登录凭据的链接或已过期的临时地址，可能无法在电视上播放。

## FloePlayer

在 FloePlayer 中开始播放后，控制台会显示当前媒体的标题、链接和可用的格式、时长、大小信息。可以复制链接、查看原始播放路径，或将链接带到投屏页。

- **自动复制**默认关闭。在 **设置** 中开启后，新捕获的链接会写入 Windows 剪贴板。
- **历史**在本次运行期间最多保留 50 条去重记录，可以手动清空，退出程序后清除。
- **读取间隔**默认为 1,500 毫秒，可设置为 300 至 10,000 毫秒。

Rust 主程序负责托盘、网络协议、播放器控制、监测调度和历史管理。检测到 FloePlayer 运行且启用了读取功能时，程序会启动随包提供的 Python 兼容组件，以只读方式获取播放器进程中的媒体信息。该功能依赖 FloePlayer 内置的 libmpv 版本，可在设置中关闭。

## 常见问题

### 手机搜不到电脑怎么办？

确认手机和电脑在同一局域网，路由器允许设备互访。检查控制台顶部是否显示已监听网络接口，并在 Windows 防火墙中允许 Macast 在受信任的专用网络通信。设备发现使用 IPv4 组播和 UDP 1900，播放控制使用程序实际监听的 TCP 端口。

### 怎样重新打开控制台？

单击系统托盘图标。默认地址为 `http://127.0.0.1:17680/`，端口被占用时系统会自动分配其他端口。管理页面仅允许本机访问。

### 设置保存在哪里？

在文件资源管理器地址栏输入 `%LOCALAPPDATA%\MacastRust`。其中 `settings.json` 保存偏好设置与设备标识，`port` 记录本次启动的端口。

### 为什么电脑能播，电视却打不开？

先用电视支持的格式和可直接访问的媒体链接测试。Macast 将链接交给电视播放，电视需要能访问媒体服务器并解码对应的音视频格式。

### 怎样提供诊断信息？

控制台的 **设置 → 诊断日志** 会显示本次运行的最近日志。日志文件保存在 `%LOCALAPPDATA%\MacastRust\macast.log`，内容限制为程序记录的诊断信息，不会主动扫描其他文件夹。

## 命令行

在解压目录打开 PowerShell。

```powershell
# 显示版本
.\Macast.exe --version | Out-String

# 在后台启动托盘，跳过自动打开浏览器
.\Macast.exe --background

# 以命令行模式运行服务
.\Macast.exe --cli

# 获取 FloePlayer 当前播放快照
.\Macast.exe --floe-cli --json --all | Out-String

# 创建或移除当前用户的开始菜单快捷方式
.\Macast.exe --install-start-menu
.\Macast.exe --remove-start-menu
```

## 源码构建

目标平台为 Windows x64。准备支持 Rust 2024 edition 的 stable GNU 工具链和 MinGW-w64，确保 `gcc`、`windres` 可从命令行调用。在包含 `Cargo.toml` 的仓库根目录执行以下命令。

```powershell
cargo +stable-x86_64-pc-windows-gnu fmt -- --check
cargo +stable-x86_64-pc-windows-gnu test --locked --all-targets
cargo +stable-x86_64-pc-windows-gnu test --locked --release
cargo +stable-x86_64-pc-windows-gnu build --locked --release
```

默认输出为 `target\release\macast.exe`。要测试完整功能，可将编译结果放入已解压的便携包目录，替换其中的同名程序。如修改过读取器，请同步更新 `Floe\floe_reader.py`。

| 源码 | 用途 |
| --- | --- |
| [src/main.rs](src/main.rs) | 程序入口、配置与本机 HTTP 接口 |
| [src/network.rs](src/network.rs) | SSDP 发现、设备描述解析和向外投屏 |
| [src/protocol.rs](src/protocol.rs) | DLNA 接收、SOAP 控制和事件订阅 |
| [src/player.rs](src/player.rs) | 播放器启动和 MPV IPC 通信 |
| [src/windows.rs](src/windows.rs) | Windows 托盘、单实例和系统集成 |
| [src/floe.rs](src/floe.rs) · [assets/floe_reader.py](assets/floe_reader.py) | Floe 监测、历史与只读兼容组件 |
| [assets/index.html](assets/index.html) | 内嵌中文控制台 |

界面和 Windows 文件版本为 **1.1**，Cargo 包版本为 `1.1.0`。此版本面向 Windows，原版 Python 插件无法直接加载。

## 致谢与许可

本项目基于 [xfangfang/Macast](https://github.com/xfangfang/Macast) 和 [Rachamchen/Macast_chen v0.8.0-floe.1](https://github.com/Rachamchen/Macast_chen/releases/tag/v0.8.0-floe.1)（提交 `62d78ca`）开发。协议 XML、媒体格式表、图标和 Floe 读取器沿用或改编自上游。读取器移除了 CherryPy 依赖和原监听器，改为通过标准输入输出与 Rust 主程序通信。

项目采用 [GNU GPL v3.0](LICENSE) 许可。便携包中的第三方组件遵循各自的许可证。

- [MPV 源码](https://github.com/mpv-player/mpv/tree/afd386480c) · [Windows 构建项目](https://github.com/shinchiro/mpv-winbuild-cmake)。本版使用 `mpv-x86_64-20261210-git-afd386480c.7z`，原始压缩包 SHA-256 为 `f91b579ecbbf620c7dcd4de100e5a79589fb5ea224e9d2e95c78c792d5eea63a`。
- [Python 3.12.10 Windows x64 嵌入式运行库](https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip) 的部分文件用于 Floe 兼容组件，许可见便携包内的 `Floe/LICENSE.txt`。

## 赞助支持

如果 Macast 让你投屏更方便，欢迎用支付宝扫码请我喝杯咖啡。感谢你对项目的支持！

<p align="center">
  <img src="docs/alipay.png" alt="使用支付宝扫码赞助 Macast" width="240">
</p>
