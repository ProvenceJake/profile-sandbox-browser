# Firefox 官方语言包与启动校验

## 配置何时准备

在 0.17.2 中，新建配置会先保存，再经选定节点测量出口。在有空闲槽位时，管理器用该配置启动一次无窗口 Firefox。该次启动只允许访问本地自检页，完成后关闭进程并释放槽位。没有空闲槽位、下载失败或自检失败时，配置仍保留，运行记录显示原因。点击「启动」会重新检查。

手动语言按用户填写的标签严格校验。自动模式根据实际出口及[语言目录](../resources/locales.json)确定目标。英国使用 `en-GB`。马来西亚使用官方包名称 `ms`，日期与数字也必须报告 `ms`，且页面和 Worker 的 `Intl.Locale(...).maximize().region` 都必须是 `MY`。这种检查仅适用于自动选择的单一语言标签。手动填写 `ms-MY` 时，Firefox 只返回 `ms` 仍会被阻止。

切换节点时先关闭旧连接。已通过校验的自动配置若推导出不同的国家、时区或语言，仍需确认地区变化。选择更新会按新目标准备语言包，选择保留会转为手动环境。目标环境、Firefox 版本和已启用的语言包都不变时，沿用本次 Firefox 进程的启动自检结果，复查语言包和出口。Firefox 升级在下次启动或切换时处理，不在空闲时轮询。

## 可信来源与失败处理

1. 验证 Firefox 应用的 Mozilla 签名及版本，阻止降级。读取已签名应用内的默认语言。若与目标完全匹配，可直接使用内置语言。
2. 需要额外语言包时，管理器使用所选槽位的认证代理，经 HTTPS 请求 Mozilla 的对应版本 `SHA256SUMS` 和 `mac/xpi/<语言>.xpi`，禁止重定向。订阅刷新、城市库和 Firefox 安装包下载仍走管理器自身的网络。
3. 只缓存清单中的 macOS 语言包校验值和通过 SHA-256 的文件。缓存按版本分开。损坏的包会阻断本次启动，清理后下次再下载。下载清单的信任来自 HTTPS，安装时另由 Firefox 验签。
4. 在 Firefox 配置未占用时，通过其启动安装队列提交所选语言包，保留其他扩展。管理器只读 Firefox 维护的 `extensions.json`，核对已安装包的字节、位置、签名、启用标记和下次启动索引。该队列依赖 Firefox 内部格式。遇到无法解析的新格式时停止并保留原文件。
5. Firefox 只能访问本地自检页。两次请求头、页面和 Worker 的语言顺序、时区、默认日期和数字区域以及页面 WebRTC 检查通过后，管理器再次核对出口。只有正常会话才开放网页流量。

部分地区没有对应的官方翻译。即使翻译可用，Firefox 也可能返回与手动标签不同的默认区域。此时保持阻断，运行记录显示原因。系统同语言地区偏好也可能影响该结果。不会修改 macOS 偏好、注入脚本替换浏览器 API 或自动改选其他国家的语言包。

## 复现

测试需要 Apple Silicon Mac、开发工具、已打包的应用、旧版 Mozilla Firefox 161.0.1、新版系统 Firefox、DB-IP 城市库和一个可访问 Mozilla 发布目录的本地 HTTP 测试代理。请将示例路径和端口替换为测试机上的值。

```sh
export HARBOR_TEST_ENGINE="$PWD/dist/Profile Harbor.app/Contents/MacOS/mihomo"
export HARBOR_TEST_CITY="$HOME/Library/Application Support/dev.provencejake.profileharbor/runtime/city.mmdb"
export HARBOR_TEST_OLD_FIREFOX="/path/to/161.0.1/Firefox.app"
export HARBOR_TEST_ARCHIVE_PROXY="http://127.0.0.1:7890"
node tests/desktop.mjs --languages
```

浏览器、数据库和测试节点都使用临时目录。英国、美国和马来西亚的出口由本地节点回显，只有指定的测试节点可将 `archive.mozilla.org:443` 的 CONNECT 请求转交本地代理。下载和 Firefox 安装使用真实的 Mozilla 文件。测试覆盖离线创建与重试、后台准备和重新启动、Firefox 升级、双向切换、缺包恢复、语言默认地区、缓存损坏和降级阻断。另用 `scripts/test-isolation.sh --sudo-capture` 验证故障和泄漏边界。
