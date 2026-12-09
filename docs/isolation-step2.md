# 第 2 步 · 故障时的网络阻断

本次验收使用 macOS、Mozilla 签发的 Firefox、Mihomo v1.19.33 和五个本地测试节点。复测命令为 `scripts/test-isolation.sh --sudo-capture`。应用、Firefox 与测试进程均以桌面用户身份运行，抓包需要系统授权。[完整测试输出](validation/step2-macos.txt)

## 监听与凭据

| 组件 | 实际监听 | 独立进程的结果 |
| --- | --- | --- |
| Profile 入口 | 每个运行配置一个 Unix 套接字，核对 Darwin audit token 和 Firefox 进程树 | 未授权连接被关闭，拒绝事件写入运行记录 |
| Mihomo 控制器 | 一个动态分配的 IPv4 回环 TCP 端口，每次启动独立生成 Bearer secret | 匿名请求 `/version` 返回 401 |
| Mihomo 入站 | 五个动态分配的 IPv4 回环 mixed 端口，每个槽位独立生成用户名和密码 | 匿名 HTTP 返回 407，未授权的 SOCKS5 握手被拒绝 |

开发前实测已有以上六个 Mihomo TCP 监听。运行时需要控制器选择和拒绝槽位、刷新节点及检查健康状态。试用本版本的 Unix 控制器时，设置 secret 后，匿名访问 Unix 套接字上的 `/version` 仍返回 200，因此保留带随机 secret 的 IPv4 回环控制器。配置显式关闭 LAN、DNS、redir、tproxy、TUN、嗅探和入站 UDP。套件用 lsof 枚举实际网络套接字，与预期清单逐一比较；同一组端口上的 IPv6 回环连接均被拒绝。本轮动态端口见完整输出。

管理器通过子进程的标准输入传递主配置，命令行只包含工作目录和 `-f -`。节点 provider 单独通过私有临时文件加载，加载后删除。测试核对 Mihomo 的实际启动参数，并在应用运行目录和数据库等文件中查找本次生成的凭据。检查范围不含操作系统交换空间、崩溃转储或特权调试器。

## 故障处理

| 事件 | 阻断与恢复 |
| --- | --- |
| Mihomo 退出 | macOS 的 kqueue 发送进程退出事件，唤醒各已放行入口并取消现有转发。管理器显示菜单栏告警，重启内核后逐个槽位校验上次出口和固定 IP，再经该槽位第二次复核。任一次失败均阻止放行。 |
| 管理器被强制结束 | 原生守护进程撤销对应 Unix 套接字路径，核对它的设备号和 inode，等待管理器退出事件，再终止 Firefox。这个顺序也覆盖退出时已经建立的转发连接。 |
| 出口变化或无法复核 | 每个活动入口独立执行复核。发现出口变化、固定 IP 不符或探测超时后撤销转发，将原因写入运行记录并显示菜单栏告警。 |
| 节点不可达或拒绝认证 | Firefox 请求失败。槽位只使用所选节点；默认规则为 REJECT。 |

**生产复核周期为 60 秒。** 从上一次成功校验起约 50 秒发起下一次探测，余下 10 秒供主、备回显服务使用，每个请求最多 5 秒。每个服务都经过同一槽位。这样五个运行配置无需为每个网页请求额外查询出口。测试把周期缩短到 3 秒，在同一实现上观察轮换和阻断。

出口刚通过校验就发生变化时，检测可能接近一个完整周期。操作系统休眠或进程暂停会影响实际调度。已发出的请求无法撤回。抓包结论限于本轮登记的进程和故障窗口，不覆盖其他应用、系统服务或所有未来网络行为。

## 验收依据

- **强制结束 Mihomo**。Firefox 页面持续发送请求。测试先确认节点能收到，再终止内核，并观察在管理器执行恢复前入口已阻断。恢复后由 Firefox 页面对故障窗口内失败的请求回报时间。同一配置另测一次重启后出口变化，即使未固定 IP，也必须保持阻断。
- **强制结束管理器**。独立测试管理器运行 Firefox，测试端发出 SIGKILL。测试版守护程序记录撤销入口、收到管理器退出事件、向 Firefox 发送终止信号的顺序，并核对进程退出及各节点的请求记录。
- **两段独立抓包**。macOS PKTAP 记录测试开始时登记的 Firefox 进程树和 Mihomo 的出站 IPv4/IPv6 流量。每段都有开始、结束两次回环阳性对照，要求检测到两次校准、外网包数为零、内核丢包数为零且抓包正常退出。原 DNS/mDNS 抓包另行执行。
- **升级迁移**。通过 SQLite 在线备份读取真实数据库的一致副本，复制活动配置的生成文件 `user.js`，在临时目录执行生产首选项写入逻辑。本轮验证三个旧配置，均改写为 Unix 入口，并用 lsof 核对原 TCP 端口。测试结束后删除副本。

## 本步改动文件

| 文件 | 改动 |
| --- | --- |
| [proxy.rs](../src-tauri/src/proxy.rs) | 明确关闭额外入站，发布内核退出状态，增加监听、认证及凭据验收。 |
| [gate.rs](../src-tauri/src/gate.rs)、[runtime.rs](../src-tauri/src/runtime.rs) | 复用认证槽位执行出口探测，为每次放行设置独立监控；换节点或阻断后取消旧转发。 |
| [manager.rs](../src-tauri/src/manager.rs)、[main.rs](../src-tauri/src/main.rs) | 处理故障、逐配置复核恢复、记录原因、更新菜单栏，并增加桌面故障用例。 |
| [supervisor.rs](../src-tauri/src/supervisor.rs)、[core-guard.c](../native/core-guard.c)、[browser.rs](../src-tauri/src/browser.rs) | 内核退出通知、守护就绪握手、套接字与进程关闭次序、Firefox 迁移及浏览器测试。 |
| [fixtures.mjs](../probes/fixtures.mjs)、[desktop.mjs](../tests/desktop.mjs)、[session-probe.js](../tests/fixtures/session-probe.js) | 可控的认证失败、节点下线、出口轮换与 Firefox 实际请求回执。 |
| [isolation.mjs](../tests/isolation.mjs)、[dns-capture.mjs](../tests/dns-capture.mjs)、[fault-capture.mjs](../tests/fault-capture.mjs)、[migration-copy.py](../tests/migration-copy.py) | 构建当前守护程序、编排两次故障抓包、准备数据库副本并汇总旧、新检查。 |
| [英文 README](../README.md)、[中文 README](../README.zh-CN.md)、本文与[验收日志](validation/step2-macos.txt) | 记录开发版行为、复测命令、结果及边界。 |
