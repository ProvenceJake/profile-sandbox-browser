# Profile Harbor 更新记录

## 0.17.2 预发布版

- 新建配置时经绑定节点测量出口，按实际 Firefox 版本获取 Mozilla 官方语言包。在不打开交互窗口的情况下完成安装和自检。准备失败保留配置，下次启动重试。
- 切换节点时沿用地区变化确认。Firefox 升级后在下次启动或切换时重新匹配语言包。校验发布清单中的 SHA-256、Firefox 的签名与启用记录，以及后续启动所需的扩展索引。
- 自动语言目录按官方翻译名称选择目标。对使用单一语言标签的地区，额外检查页面和 Worker 推导的国家。手动语言标签仍逐项精确匹配。没有官方包或无法匹配真实日期、数字格式时阻止出网。
- 继续保留原有配置和版本降级保护。[语言包测试说明](docs/language-packs.md)
- 本次发布面向 Apple Silicon 和 macOS 15 及更高版本。使用临时签名，尚未通过 Apple 公证。

## 0.17.1 预发布版

- 无运行配置和代理内核时，管理器等待进程事件或下一次定时维护。资源采样只更新对应配置的数字，窗口隐藏时暂缓界面刷新。
- 刷新订阅时可以浏览运行记录。管理器在提交前复查来源版本，避免慢请求覆盖较新的修改。关闭表单后清理节点凭据和导入内容。
- 收紧本地目录与数据库权限，限制代理入口的并发连接数量，检测异常响应并减少错误信息中的敏感数据。保留 Mozilla 签名、版本降级和出口校验。
- 升级时退出管理器并替换应用包，保留原来的 Firefox 配置目录、数据库和钥匙串。macOS 可能在首次访问已保存的节点凭据时再次要求授权。
- 本次发布面向 Apple Silicon 和 macOS 15 及更高版本。应用采用临时签名，尚无 Developer ID 签名和 Apple 公证。
- [重构测试与空闲测量](docs/validation/refactor-macos.md) · [隔离边界](docs/isolation-boundaries.md)

## 0.17.0 预发布版

- 配置继续使用独立 Unix 套接字，并按 Darwin audit token 校验 Firefox 进程身份。Mihomo 的五个槽位分别认证，控制器只监听回环地址。
- 内核退出时阻断转发；恢复前重新核对最近一次出口与固定 IP。会话中每 60 秒内复核出口。管理器异常退出时先撤销入口，再关闭浏览器。
- 保留代理 DNS、禁用 WebRTC、关闭预测连接和遥测上传。Firefox 启动时确认 WebRTC 检查结果，再放行页面。以上网络保护已随上一预发布包交付，本次增加跨版本安装和残留入口的回归验收。
- 「关于」显示实际运行的应用版本。自动安装的 Rust 编译器、标准库及 Cargo 均固定版本并校验 SHA-256。打包检查发布符号、嵌入的测试标记和原生守护程序。
- 升级前请退出运行中的配置和管理器。安装新应用后保留原配置、节点绑定和历史记录；下次启动配置时重写代理首选项。降回 0.16.0 时，停止后遗留的套接字路径应当连接失败。旧版也支持 Unix 入口，正常启动获准的配置时会创建新的入口并重新验证出口。
- 本次按未公证预发布公开。ZIP 使用临时签名，Developer ID 签名和 Apple 公证待办。

## 历史发布包

下列是升级测试使用的原始 Apple Silicon ZIP。测试按 SHA-256 核对下载内容。

| 版本 | SHA-256 |
| --- | --- |
| 0.15.0 | `c0ed75e71c172682fa051e45270fed6c2f4067a1009b40737d36fc273f0a76fd` |
| 0.16.0 | `c8515788726526d3496329003b3d9073bfde6957fd5df9d05471798eb86ed2a1` |
| 0.17.0 | `68764628396069cf1f30d0c164ed84a190321a1a0fd2b94707a62ea524618ed3` |
| 0.17.1 | `761d3a1cc3d7ce3f39ef7bbb94101279c1e6fab1f3fe96eb8d2e1388c22b5b60` |

<details><summary>0.16.0 原始验收输出</summary>

```text
   Compiling profile-harbor v0.16.0 (~/Documents/macos小应用/src-tauri)
    Finished `release` profile [optimized] target(s) in 2.54s
     Running unittests src/main.rs (.build/prepare-016.Hyjyba/target/release/build/profile-harbor/71d3918a1aae52d9/out/profile_harbor-71d3918a1aae52d9)

running 13 tests
test browser::tests::desktop_flow_firefox_disconnect ... ignored, requires Firefox and the packaged process guard; run tests/desktop.mjs
test browser::tests::desktop_flow_upgrade_copy ... ignored, requires a read-only snapshot produced by tests/isolation.mjs
test manager::tests::desktop_flow ... ignored, requires macOS Firefox, Keychain, local fixture nodes and bundled Mihomo; run tests/desktop.mjs
test manager::tests::desktop_flow_crash ... ignored, requires the local desktop fixtures
test manager::tests::desktop_flow_session_faults ... ignored, requires local proxy and browser fixtures
test manager::tests::sacrificial_manager ... ignored, invoked as an isolated child by desktop_flow_crash
test runtime::tests::signed_install_image ... ignored, requires the pinned Firefox DMG
test gate::tests::socket_path_reserves_space_for_nul ... ok
test browser::tests::startup_request_must_match_the_complete_language_order ... ok
test browser::tests::startup_requires_matching_page_and_worker_languages ... ok
test browser::tests::tab_count_tracks_firefox_recovery_replacements ... ok
test gate::tests::browser_stays_offline_during_exit_check ... ok
test store::tests::profile_history_filters_before_applying_the_row_limit ... ok

test result: ok. 6 passed; 0 failed; 7 ignored; 0 measured; 0 filtered out; finished in 0.03s

    Finished `release` profile [optimized] target(s) in 0.12s
     Running unittests src/main.rs (.build/prepare-016.Hyjyba/target/release/build/profile-harbor/71d3918a1aae52d9/out/profile_harbor-71d3918a1aae52d9)

running 5 tests
test browser::tests::desktop_flow_firefox_disconnect ... ok
test browser::tests::desktop_flow_upgrade_copy ... ok
test manager::tests::desktop_flow ... ok
test manager::tests::desktop_flow_crash ... ok
test manager::tests::desktop_flow_session_faults ... Mihomo 127.0.0.1:50136/TCP  匿名 401；[::1]:50136 拒绝连接
Mihomo 127.0.0.1:50131/TCP  匿名 407；[::1]:50131 拒绝连接
Mihomo 127.0.0.1:50132/TCP  匿名 407；[::1]:50132 拒绝连接
Mihomo 127.0.0.1:50133/TCP  匿名 407；[::1]:50133 拒绝连接
Mihomo 127.0.0.1:50134/TCP  匿名 407；[::1]:50134 拒绝连接
Mihomo 127.0.0.1:50135/TCP  匿名 407；[::1]:50135 拒绝连接
ok

test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 8 filtered out; finished in 41.89s


Profile Harbor · 本机隔离基线
[通过] Rust 单元回归
[通过] Firefox / Mihomo 桌面回归
[通过] 本地订阅导入和刷新
[通过] 出口 IP（本地节点回显及入口复核）
[通过] IPv4 入口断开后无直连
[通过] IPv6 入口断开后无直连
[通过] Accept-Language — Firefox 启动自检
[通过] 语言列表 — Firefox 启动自检
[通过] 时区 — Firefox 启动自检
[通过] 日期格式区域 — Firefox 启动自检
[通过] 数字格式区域 — Firefox 启动自检
[通过] 代理收到未解析域名
[通过] 系统 DNS / mDNS 未观察到测试域名
[通过] WebRTC API 已禁用且本机 STUN 监听器未收到数据
[通过] 内核 audit token 校验 — Firefox 主进程
[通过] 独立进程被配置入口拒绝并写入运行记录 — Firefox 同期经所选节点取回页面
[通过] 独立进程直连 Mihomo 被拒绝 — HTTP 和 SOCKS5
[通过] 配置入口仅监听 Unix 套接字 — lsof，目录 0700，套接字 0600
[通过] Mihomo 全部监听、控制器拒绝及入站凭据检查
[通过] 真实数据库副本升级及旧端口关闭 — 3 个旧配置
[通过] 节点离线或拒绝认证时 Firefox 请求失败
[通过] 会话出口轮换后按期阻断
[通过] 内核重启后出口改变时保持阻断
[通过] 正常浏览时 Firefox 无外网直连 — 校准 1/1，外网包 0，内核丢包 0，退出 0
[通过] SIGKILL Mihomo：浏览器断网、复核后恢复、故障窗口抓包 — 校准 1/1，外网包 0，内核丢包 0，退出 0
[通过] SIGKILL 管理器：入口关闭、Firefox 退出、故障窗口抓包 — 校准 1/1，外网包 0，内核丢包 0，退出 0
[通过] 页面和 Worker 隐私接口采样
{
  "page": {
    "canvas": true,
    "cores": 14,
    "fonts": true,
    "language": "en-US",
    "platform": "MacIntel",
    "screen": [
      1366,
      768
    ],
    "ua": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:161.0) Gecko/20100101 Firefox/161.0",
    "webgl": true,
    "zone": "UTC"
  },
  "worker": {
    "canvas": true,
    "cores": 14,
    "fonts": true,
    "language": "en-US",
    "platform": "MacIntel",
    "screen": null,
    "ua": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:161.0) Gecko/20100101 Firefox/161.0",
    "webgl": true,
    "zone": "UTC"
  }
}
[通过] 页面和 Worker 的 UA / 平台与 macOS 一致
[通过] 城市库时区与纽约测试地址一致 — 128.59.1.1
[通过] 配置语言与美国测试节点及页面自检一致 — en-US

```

</details>

<a id="validation-017"></a>

## 0.17.0 完整验收输出

命令为 `scripts/test-isolation.sh --sudo-capture`，退出码为 0。输出中的主目录以 `~` 表示。

```text
0.15.0 → 0.17.0: isolated bundle and database verified (3 profiles)
0.16.0 → 0.17.0: isolated bundle and database verified (3 profiles)
    Finished `release` profile [optimized] target(s) in 0.18s
     Running unittests src/main.rs (.build/candidate-017.2kp3P0/target/release/build/profile-harbor/5cefe40d454e5edf/out/profile_harbor-5cefe40d454e5edf)

running 13 tests
test browser::tests::desktop_flow_firefox_disconnect ... ignored, requires Firefox and the packaged process guard; run tests/desktop.mjs
test browser::tests::desktop_flow_upgrade_copy ... ignored, requires a read-only snapshot produced by tests/isolation.mjs
test manager::tests::desktop_flow ... ignored, requires macOS Firefox, Keychain, local fixture nodes and bundled Mihomo; run tests/desktop.mjs
test manager::tests::desktop_flow_crash ... ignored, requires the local desktop fixtures
test manager::tests::desktop_flow_session_faults ... ignored, requires local proxy and browser fixtures
test manager::tests::sacrificial_manager ... ignored, invoked as an isolated child by desktop_flow_crash
test runtime::tests::signed_install_image ... ignored, requires the pinned Firefox DMG
test browser::tests::startup_request_must_match_the_complete_language_order ... ok
test gate::tests::socket_path_reserves_space_for_nul ... ok
test browser::tests::startup_requires_matching_page_and_worker_languages ... ok
test browser::tests::tab_count_tracks_firefox_recovery_replacements ... ok
test gate::tests::browser_stays_offline_during_exit_check ... ok
test store::tests::profile_history_filters_before_applying_the_row_limit ... ok

test result: ok. 6 passed; 0 failed; 7 ignored; 0 measured; 0 filtered out; finished in 0.03s

    Finished `release` profile [optimized] target(s) in 0.18s
     Running unittests src/main.rs (.build/candidate-017.2kp3P0/target/release/build/profile-harbor/5cefe40d454e5edf/out/profile_harbor-5cefe40d454e5edf)

running 5 tests
test browser::tests::desktop_flow_firefox_disconnect ... ok
test browser::tests::desktop_flow_upgrade_copy ... ok
test manager::tests::desktop_flow ... ok
test manager::tests::desktop_flow_crash ... ok
test manager::tests::desktop_flow_session_faults ... Mihomo 127.0.0.1:63246/TCP  匿名 401；[::1]:63246 拒绝连接
Mihomo 127.0.0.1:63241/TCP  匿名 407；[::1]:63241 拒绝连接
Mihomo 127.0.0.1:63242/TCP  匿名 407；[::1]:63242 拒绝连接
Mihomo 127.0.0.1:63243/TCP  匿名 407；[::1]:63243 拒绝连接
Mihomo 127.0.0.1:63244/TCP  匿名 407；[::1]:63244 拒绝连接
Mihomo 127.0.0.1:63245/TCP  匿名 407；[::1]:63245 拒绝连接
ok

test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 8 filtered out; finished in 46.58s

Retired socket: Firefox returned proxyConnectFailure for both IPv4 and IPv6 controls
0.17.0 → 0.16.0: isolated bundle and database verified (3 profiles)

Profile Harbor · 本机隔离基线
[通过] 两个历史发布包在真实数据库副本上升级
[通过] 降级后失效套接字阻断 IPv4 / IPv6，抓包无直连 — 校准 1/1，外网包 0，内核丢包 0，退出 0
[通过] Rust 单元回归
[通过] Firefox / Mihomo 桌面回归
[通过] 本地订阅导入和刷新
[通过] 出口 IP（本地节点回显及入口复核）
[通过] IPv4 入口断开后无直连
[通过] IPv6 入口断开后无直连
[通过] Accept-Language — Firefox 启动自检
[通过] 语言列表 — Firefox 启动自检
[通过] 时区 — Firefox 启动自检
[通过] 日期格式区域 — Firefox 启动自检
[通过] 数字格式区域 — Firefox 启动自检
[通过] 代理收到未解析域名
[通过] 系统 DNS / mDNS 未观察到测试域名
[通过] WebRTC API 已禁用且本机 STUN 监听器未收到数据
[通过] 内核 audit token 校验 — Firefox 主进程
[通过] 独立进程被配置入口拒绝并写入运行记录 — Firefox 同期经所选节点取回页面
[通过] 独立进程直连 Mihomo 被拒绝 — HTTP 和 SOCKS5
[通过] 配置入口仅监听 Unix 套接字 — lsof，目录 0700，套接字 0600
[通过] Mihomo 全部监听、控制器拒绝及入站凭据检查
[通过] 真实数据库副本升级及旧端口关闭 — 3 个配置，2 个旧 TCP 入口
[通过] 节点离线或拒绝认证时 Firefox 请求失败
[通过] 会话出口轮换后按期阻断
[通过] 内核重启后出口改变时保持阻断
[通过] 正常浏览时 Firefox 无外网直连 — 校准 1/1，外网包 0，内核丢包 0，退出 0
[通过] SIGKILL Mihomo：浏览器断网、复核后恢复、故障窗口抓包 — 校准 1/1，外网包 0，内核丢包 0，退出 0
[通过] SIGKILL 管理器：入口关闭、Firefox 退出、故障窗口抓包 — 校准 1/1，外网包 0，内核丢包 0，退出 0
[通过] 页面和 Worker 隐私接口采样
{
  "page": {
    "canvas": true,
    "cores": 14,
    "fonts": true,
    "language": "en-US",
    "platform": "MacIntel",
    "screen": [
      1366,
      768
    ],
    "ua": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:161.0) Gecko/20100101 Firefox/161.0",
    "webgl": true,
    "zone": "UTC"
  },
  "worker": {
    "canvas": true,
    "cores": 14,
    "fonts": true,
    "language": "en-US",
    "platform": "MacIntel",
    "screen": null,
    "ua": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:161.0) Gecko/20100101 Firefox/161.0",
    "webgl": true,
    "zone": "UTC"
  }
}
[通过] 页面和 Worker 的 UA / 平台与 macOS 一致
[通过] 城市库时区与纽约测试地址一致 — 128.59.1.1
[通过] 配置语言与美国测试节点及页面自检一致 — en-US
```
