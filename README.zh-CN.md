<p align="center"><img src="src-tauri/icons/icon.png" width="120" height="120" alt="Profile Harbor 应用图标"></p>
<h1 align="center">Profile Harbor</h1>
<p align="center">在 Mac 上同时管理五个 Firefox 配置文件，直接查看各自的出口 IP 和时区。</p>
<p align="center">
  <img src="https://img.shields.io/badge/macOS-15%2B-334155?style=flat-square" alt="macOS 15+">
  <img src="https://img.shields.io/badge/Mac-Apple_Silicon-21695E?style=flat-square" alt="Apple Silicon">
  <a href="https://github.com/ProvenceJake/profile-sandbox-browser/releases/tag/v0.17.2"><img src="https://img.shields.io/badge/prerelease-v0.17.2-526581?style=flat-square" alt="0.17.2 预发布版"></a>
</p>
<p align="center"><a href="README.md">English</a> · <strong>简体中文</strong></p>
<p align="center"><a href="https://github.com/ProvenceJake/profile-sandbox-browser/releases/download/v0.17.2/Profile-Harbor-0.17.2-mac-arm64.zip"><strong>下载 macOS 版</strong></a> · <a href="https://github.com/ProvenceJake/profile-sandbox-browser/releases">版本记录</a> · <a href="https://github.com/ProvenceJake/profile-sandbox-browser/issues">反馈问题</a></p>

---

每个配置文件使用独立的 Firefox 进程、数据目录和代理连接。停止后，列表会保留上次校验的出口 IP。管理器使用 Rust 和 Tauri 2 开发，管理界面为中文，使用本地 WebView。

![配置文件首页，展示运行中、已停止和已断网的示例配置](docs/images/profiles.png)

## 安装与开始使用

从 [macOS 预发布版本](https://github.com/ProvenceJake/profile-sandbox-browser/releases) 下载 ZIP，解压后打开 Profile Harbor.app。0.17.2 预发布包使用临时签名，尚无 Developer ID 签名和 Apple 公证。

**0.17.2** 在新建、切换节点和 Firefox 升级后首次使用时自动准备[官方语言包](docs/language-packs.md)。经选定节点下载并核对版本、哈希和 Firefox 的签名与启用状态。准备失败时保留配置，下次启动自动重试。手动指定的地区标签必须精确匹配。

1. 在「节点与订阅」添加 HTTP/SOCKS5 节点，或导入含 proxies 列表的 Clash/Mihomo YAML 文件或订阅 URL。单个节点的其他受支持协议也可用 YAML 导入。来源中的名称用于在刷新后匹配节点。
2. 在「配置文件」创建工作区并绑定节点。自动模式首次使用时下载 DB-IP 离线城市库，手动模式可按中文名称选择语言和城市时区，预览当地时间，也支持自定义语言标签、时区和坐标。浏览器与 Mac 共用实际时钟，网页按 Profile 时区显示当地时间。
3. 点击「启动」。管理器经绑定节点测量出口，在 Firefox 启动自检后通过同一槽位的独立认证通道复核。复核期间关闭浏览器入口。对外放行前，管理器核对两次本地启动请求的完整 Accept-Language，并逐项核对页面和 Worker 的语言列表及顺序，同时校验时区、首选语言及默认日期与数字格式。任一项不符即停止启动。浏览器首页显示 Profile 名称、语言、时区与当地时间。网页地理位置权限继续由用户逐站授权。
4. 在首页按 **⌘F** 可按名称、出口 IP、时区或节点搜索，多个关键词用空格分隔。「需处理」显示已断网或出错的配置。Profile 停止后，列表标出上次出口，首次启动前显示待校验。运行时可停止浏览器，或在「更多操作」中切换节点。出口地区变化时可更新环境、保留原环境或取消。切换时关闭此 Profile 的旧网络连接，更改时区或语言会重新启动该浏览器。
5. 关闭管理窗口后可从菜单栏重新打开，或选择停止所有 Profile 并退出。在配置的「更多操作」中选「查看运行记录」，即可查看该配置的启动记录、事件和资源采样。切换记录类型会保留筛选。

每个 Profile 都有独立的 Firefox 数据目录。旧版 Chrome 配置的节点绑定和运行记录可继续使用。如果 Firefox 实际使用的默认日期或数字区域与配置不符，应用会阻止启动，并在运行记录中显示实际值。在编辑页可填写固定出口 IP，启动或切换节点时如实测地址不匹配，会阻止出网。

## 存储与清理

- Firefox 默认复用本机已安装的 Firefox。「运行时」支持下载安装固定版官方 Firefox，并切回系统 Firefox。下载内容校验 SHA-256，浏览器启动前验证 Mozilla 签名并检查版本降级。
- 「复制配置」创建一个使用相同节点和环境的空白浏览器工作区。删除的 Profile 进入回收目录，可从「运行时」恢复或立即清除。管理器运行期间定期清理已保留七天的数据。
- 元数据和资源采样保存在应用私有目录的 SQLite WAL 数据库，采样保留 30 天。订阅 URL 和节点配置保存在 macOS 钥匙串。管理器通过标准输入传递 Mihomo 入站凭据，节点 provider 文件在加载或刷新完成后立即清理。
- 窗口关闭后销毁 WebView。最后一个 Profile 停止五分钟后回收代理内核。每个运行槽位有单独的浏览器代理入口，代理关闭或重新校验时切断旧连接。菜单栏管理器异常退出后，原生守护进程会关闭浏览器和代理内核。
- 各 Profile 共用 Mac 的系统字体和实际时钟。macOS 摄像头和麦克风等系统许可按 Firefox 应用包管理。0.17.2 为每个配置创建 Unix 套接字，用内核 audit token 校验 Firefox 进程树；Mihomo 回环槽位另有随机认证。[隔离实现与验收](docs/isolation-step1.md)

## 响应速度与本地数据

管理器根据进程事件和最近的定时任务唤醒。Firefox 和 Mihomo 都停止后，下一项定时任务是每小时一次的存储维护。运行中的配置仍每 10 秒采样，界面只更新资源数字。窗口隐藏时暂缓后台刷新。运行记录使用独立的只读数据库连接，刷新订阅时仍可查看。

应用数据目录权限为 0700，数据库文件为 0600。SQLite 没有额外加密，同一用户下的其他程序仍可能读取数据。启动记录包含出口 IP，Firefox 的登录信息和浏览数据保留在各自的配置目录。每个配置最多同时处理 256 个握手或转发连接，达到上限后会关闭新连接，直到有空余容量。

## 构建与验证

构建需要 Apple Silicon Mac、Xcode 命令行工具和 Rust stable。脚本获取哈希固定的官方 Mihomo，输出应用包与可上传的 ZIP。

```sh
scripts/package.sh
```

本机集成回归需要 Node.js 22+、可用的登录钥匙串和已安装的 Firefox。临时 Profile、数据库和节点只用于测试。以下命令在完成打包后运行。

```sh
HARBOR_TEST_ENGINE="$PWD/dist/Profile Harbor.app/Contents/MacOS/mihomo" node tests/desktop.mjs
```

打包后可运行本机 WebKit 界面回归和空闲性能测试。界面测试使用模拟通信和 5,000 个节点。性能测试在临时用户目录中采样管理器进程 30 秒，统计范围不含 Firefox、代理内核或 WebKit 辅助进程。

```sh
swift tests/ui.swift
python3 tests/idle.py "dist/Profile Harbor.app"
```

[本地重构验收与空闲性能记录](docs/validation/refactor-macos.md)

[本机隔离测试命令、结果与验证边界](docs/isolation-baseline.md)

运行时页面列出各配置使用的 Firefox 网络设置。启动时若网页可使用 WebRTC，或未回报该检查结果，管理器会阻止放行。[Firefox 网络设置与验收范围](docs/firefox-network.md)

0.17.2 在 Mihomo 退出时阻断已放行的入口。运行中的配置按 60 秒周期复核出口；内核恢复后须重新匹配上次出口和已设置的固定 IP，再放行网页流量。[故障阻断与 macOS 验收记录](docs/isolation-step2.md)

发布者可为打包脚本设置 MACOS_SIGN_IDENTITY 和 NOTARY_PROFILE，分别用于 Developer ID 签名和 notarytool 凭据配置。构建工作目录为项目内的 .build，发布输出位于 dist，均不进入 Git。

[第三方组件与数据来源](resources/licenses/Attribution.txt) · [设计规划](docs/plan-v1.md) · [首轮 M0 记录](docs/m0.md) · [桌面版本验收记录](docs/desktop-0.9.md)

[版本更新说明](CHANGELOG.md) · [隔离边界与验证范围](docs/isolation-boundaries.md)
