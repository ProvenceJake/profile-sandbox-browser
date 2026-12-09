# Firefox 网络设置 · 0.17.0

每次启动都会在该配置的目录中写入 Firefox 原生首选项。在首页启动配置后，管理器先在本地页面上校验网络及语言环境，再验证所选槽位的出口。可在应用的「运行时」页面查看这些设置。[实现](../src-tauri/src/browser.rs)

| 功能 | 行为与验证范围 |
| --- | --- |
| DNS | SOCKS5 远端解析；关闭 Firefox 的 DoH/TRR 和 DNS 预取。测试向普通域名和 mDNS 域名发出请求，代理收到域名，带阳性对照的系统抓包检查是否有对应 DNS 数据包。 |
| WebRTC / STUN | 关闭 WebRTC。启动自检若观察到网页暴露 WebRTC 构造器，或读不到检测结果，会阻止放行。独立桌面测试另行核对 STUN 监听器。 |
| 连通性服务 | 关闭 Firefox 的网络连通性检查和强制门户探测。 |
| 预取和预测 | 关闭 DNS、网页链接预取和网络预测。TCP 预测连接上限设为 0，并关闭地址栏及历史记录触发的预测连接。 |
| 遥测 | 在受管配置中关闭健康报告上传及数据提交。[Mozilla 遥测首选项说明](https://firefox-source-docs.mozilla.org/toolkit/components/telemetry/internals/preferences.html) |
| Firefox 更新和 Safe Browsing | 保留官方 Firefox 的安全更新和恶意网站防护。这两项没有应用专用的直连例外。正常浏览抓包未单独触发完整的更新下载或远程恶意网址查询，因此这两类事务仍属部分验证。 |

正常浏览用例在入口放行后登记 Firefox 进程树，用 macOS PKTAP 观察其出站连接。在窗口开始及结束时，真实浏览器均须通过选定模拟节点完成网页请求。通过条件包括起止两次抓包校准、零外网包和零内核丢包。Mihomo 的上游连接由单独的故障测试覆盖。测试观测限于当时登记的进程和窗口。

Firefox 的签名校验和版本降级检查继续生效。订阅刷新、安装 Firefox 和下载城市库属于管理器自己的网络操作。[本版本完整验收输出](../CHANGELOG.md#validation-017)
