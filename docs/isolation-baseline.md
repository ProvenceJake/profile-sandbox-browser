# 本机隔离测试基线

从仓库根目录运行。需要 Apple Silicon Mac、Xcode 命令行工具、Node.js 22+、可用的登录钥匙串、已安装的官方 Firefox，以及已打包或安装的 Profile Harbor。测试使用临时配置、临时数据库和回环模拟节点。若找不到 Cargo，脚本会下载固定的 Rust 1.100.1 编译器、Cargo 和标准库，分别核对 SHA-256 后才解包，命令退出时清理。

```sh
scripts/test-isolation.sh
```

如果 macOS 拒绝监听数据包，终端中运行以下命令。sudo 启动固定的抓包命令。它在控制管道关闭时结束系统 tcpdump 并等待读取统计。Firefox、Mihomo、钥匙串操作和构建均以登录用户身份运行。

```sh
scripts/test-isolation.sh --sudo-capture
```

脚本优先使用打包目录，其次使用已安装的应用；也可通过 `HARBOR_TEST_ENGINE` 指定 Mihomo，守护进程须位于同目录。地区测试默认只读使用已安装的城市库；也可通过 `HARBOR_TEST_CITY` 提供项目所固定版本的 city.mmdb 绝对路径。已观测到的失败显示「失败」，前置步骤中断或缺少观测时显示「未验证」。两种情况均返回非零状态。第 0 步仅将已实测可复现的本机入口借用归为「已知缺口」。

## 2026-12-09 本机结果

| 检查 | 结果 | 证据和边界 |
| --- | --- | --- |
| Rust 回归 / 桌面回归 | 通过 | 5 项单元测试、3 项真实 Firefox 和 Mihomo 集成测试。桌面测试使用 headless Firefox。 |
| 出口 IP | 通过 | 临时节点报告预设地址。启动时从选定节点和配置入口各复核一次；既有回归同时覆盖固定 IP 不符时阻断。本轮没有测量用户真实公网 IP。 |
| IPv4、IPv6 | 通过 | 两个回环源站均先做可达性对照。入口关闭时 Firefox 的两个请求均失败，两个监听器都没有收到连接；恢复后页面回报结果。 |
| Accept-Language、语言、时区和日期、数字格式区域 | 通过 | 启动页和回报请求经过实际入口；页面及 Worker 都经现有启动校验后才放行。日期、数字检查比较 Intl 默认 locale。 |
| 主机名经过代理 | 通过 | 测试代理收到本轮生成的普通域名及 .local 域名，Firefox 完成两个请求。 |
| 系统 DNS / mDNS 抓包 | 通过 | 本机授权复测监听 pktap,all 的 53 与 5353 端口。收到起止两个独立校准包，内核丢包为零，两条随机测试域名均未出现在 DNS 流量中。此项覆盖这次导航的明文 DNS/mDNS；其他应用协议和浏览器后台请求需另测。 |
| WebRTC / STUN | 通过 | 页面没有 RTCPeerConnection 构造器，经阳性对照的回环 UDP 接收器未收到 STUN 包。 |
| 本机进程借用入口 | 已知缺口 | 单独启动的 curl 没有入口凭据，通过运行中的配置入口取回所选模拟节点的标记。 |
| 页面与 Worker 采样、UA 与平台 | 通过 | 各采一次屏幕尺寸或 API 缺失、字体接口是否存在、二维 Canvas 是否可用、WebGL 接口是否存在、硬件并发、语言、时区、UA、平台。本轮 Worker 没有 screen。两处 UA 和平台均报告 Mac。采样不枚举已安装字体，也不生成像素指纹。 |
| 时区和语言与出口地区 | 通过 | 独立启动时，模拟节点报告纽约测试地址 128.59.1.1。使用项目固定的城市库和现有生产推导逻辑得到 US、America/New_York、en-US，然后由真实 Firefox 完成环境校验。这是固定样例，不能推广到所有国家和语言。 |

以上是改动前的记录。当前入口和入站的验收见[第 1 步](isolation-step1.md)。本轮第 0 步验收退出码为 0，其中包含计划允许的入口借用已知缺口。抓包进程正常退出。另用不可达的默认代理复现了旧版的本机订阅下载错误；修复后在相同环境中再次通过了全部桌面回归。

## 文件

- [store.rs](../src-tauri/src/store.rs) 让管理器直接访问回环订阅，远端订阅继续使用管理器的代理策略。
- [scripts/test-isolation.sh](../scripts/test-isolation.sh) 提供单命令入口。
- [tests/isolation.mjs](../tests/isolation.mjs) 汇总两组回归和逐项结果；[tests/dns-capture.mjs](../tests/dns-capture.mjs) 校准 DNS 抓包并识别测试查询。不会写出原始系统 DNS 流量。
- [tests/fixtures/isolation.html](../tests/fixtures/isolation.html) 运行临时测试页面与 Worker，发起断网、DNS 和 STUN 探针。
- [tests/desktop.mjs](../tests/desktop.mjs) 为纽约地区测试提供固定出口样例。
- [browser.rs](../src-tauri/src/browser.rs)、[manager.rs](../src-tauri/src/manager.rs)、[main.rs](../src-tauri/src/main.rs) 的改动仅在 Rust 测试构建生效，用于断网观测、验证独立进程访问、地区推导和记录测试证据。

## 第 1 步的本机可行性实测

运行 `python3 tests/firefox-unix-proxy.py`。在 macOS 的官方 Firefox 161.0.1 上，TCP 对照组和权限为 0600 的 Unix 套接字均收到完整的 SOCKS5 握手及测试页 GET。在 Unix 连接上，LOCAL_PEERPID 与本次启动的 Firefox PID 相符。该实验使用临时配置并在本地应答，不连接目的网站。第 0 步时应用的入口仍是 TCP。随后开发版接入了进程身份校验。[最小实验](../tests/firefox-unix-proxy.py)

跨版本安装测试通过发布包摘要校验历史 ZIP，在临时 HOME 中从真实数据库在线备份启动两个版本。各进程必须实际持有副本的 SQLite 数据库和管理器锁。复制时丢弃副本中的待删除钥匙串队列，避免历史管理器执行对本机钥匙串的删除操作。降级后在历史管理器打开该副本期间，测试驱动同一配置的官方 Firefox 访问两个已验证可达的回环地址，要求旧 Unix 入口返回明确的代理连接失败。抓包另行核对外网流量及内核丢包。[历史发布包与验收输出](../CHANGELOG.md)
