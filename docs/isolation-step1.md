# 第 1 步 · 配置代理入口隔离

2026-12-09 在本机 Firefox 161.0.1、Mihomo 1.19.33 上完成验收。进程 audit token 标识的实际连接方为 Firefox 主进程。6 项单元测试和 3 项桌面集成测试通过，套件退出码为 0。DNS/mDNS 抓包取得起止校准包、零内核丢包，两条导航探针域名均未被观察到。[完整测试输出](validation/step1-macos.txt)

本文记录 macOS 开发构建。GitHub 的 0.15.0 预发布包使用原来的 TCP 入口。

## 实现

Firefox 通过 SOCKS5 连接每次启动创建的 `/tmp/ph-*/proxy.sock`。目录权限为 0700，套接字为 0600，路径最多 103 字节，剩余一字节留给终止符。新启动会覆盖旧配置的 HTTP、HTTPS 代理地址和端口。启动自检、正常浏览共用这一个 Unix 入口。自检所需的 HTTP 会话使用进程内创建的匿名 socket pair。

入口从已接受的连接读取 Darwin 的 LOCAL_PEERTOKEN。管理器核对有效 UID、Firefox 主进程的 PID 与启动标识；子进程还要通过父进程链检查。最后用 proc_pidpath_audittoken 让内核检查连接方的进程实例。无法取得或验证 token 即断开，并在对应配置的运行记录写入拒绝事件和可取得的 PID。本实现不回退到单独的 PID 判断。启动前的 Mozilla 签名校验和版本降级检查仍由管理器执行。

每次启动 Mihomo 都为五个回环 mixed 入站分别生成随机用户名和密码。管理器通过 stdin 把配置交给子进程；入站密码不写入 Firefox 配置、命令行或主配置文件。节点 provider 临时文件通过私有文件原子发布，内核加载或刷新后删除。控制器使用单独的回环端口和 Bearer secret，匿名访问须返回 401，各槽位须向匿名 HTTP 客户端返回 407 后才允许开始选择节点。Firefox 经身份校验后，入口代其与 Mihomo 协商带认证的 SOCKS5 CONNECT。换节点、阻断或回收入口会取消旧连接。

出口复核时，管理器先关闭 Firefox 的外网通路，再用同一槽位凭据建立独立的 HTTP 代理连接，比较实际出口与预期值。入口不为复核开设 TCP 监听端口。

## 复测与边界

从仓库根目录运行：

```sh
scripts/test-isolation.sh --sudo-capture
```

改动前，独立 curl 无凭据访问已放行的配置入口和底层 Mihomo 入站，均取得选定模拟节点的 local-0 回显。改动后的测试使用官方 Firefox 和真实 Mihomo，网页、节点和出口回显均为本地测试服务。桌面用例顺序执行，以便 lsof 能区分管理器监听与其他测试自己的回环服务器。

| 检查 | 要求的证据 |
| --- | --- |
| 配置入口 | 另一个系统进程成功连接套接字，发送 SOCKS5 握手后收到关闭或重置。相同 Profile 的 Firefox 在拒绝前后均抵达选定节点。 |
| 运行记录 | 数据库中有该配置和被拒绝进程 PID 对应的事件。 |
| 监听与权限 | lsof 同时确认管理器持有指定 Unix 套接字且没有 TCP LISTEN。另检查目录和套接字权限。 |
| Mihomo 入站 | 独立 HTTP 客户端收到 407。SOCKS5 无认证方法或错误凭据被拒绝。 |
| 复核阻断 | 复核过程中，连已授权进程的 SOCKS 握手也无法转发；出口不匹配后仍阻断。 |
| 原有基线 | 出口回显、IPv4/IPv6 断网、DNS/mDNS 抓包、WebRTC、页面与 Worker、地区推导及崩溃清理。 |

隔离针对直接借用入口的其他进程。运行中的 Firefox 及其后代是本配置的信任边界；未对每个后代单独验签。同用户修改 Firefox 配置或替换套接字路径、向受信任进程注入代码、读取其进程内存，以及管理员权限攻击均超出本步验证范围。Mihomo 仍监听有认证的回环 TCP 端口。抓包结论仅覆盖本轮探针和校准窗口。

## 源码和测试

- [gate.rs](../src-tauri/src/gate.rs)、[peer.rs](../src-tauri/src/peer.rs) 实现 Unix 入口、SOCKS5 转发、进程身份判断与拒绝审计。
- [browser.rs](../src-tauri/src/browser.rs)、[manager.rs](../src-tauri/src/manager.rs) 写入 Firefox 首选项，绑定子进程，执行启动自检、复核和放行。
- [proxy.rs](../src-tauri/src/proxy.rs)、[runtime.rs](../src-tauri/src/runtime.rs)、[main.rs](../src-tauri/src/main.rs) 管理内核、独立复核通道和模块注册。
- [desktop.mjs](../tests/desktop.mjs)、[fixtures.mjs](../probes/fixtures.mjs)、[isolation.mjs](../tests/isolation.mjs) 记录 Firefox 真实请求、运行独立进程检查并汇总结果。
