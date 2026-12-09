import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdtemp, readFile, rm, symlink, mkdir } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {watchFault} from "./fault-capture.mjs";
import { startDnsCapture } from "./dns-capture.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const dir = await mkdtemp(path.join(tmpdir(), "harbor-baseline-"));
const host = randomUUID() + ".example.com";
const env = {...process.env, HARBOR_BASELINE_DIR: dir, HARBOR_DNS_HOST: host};
const city = path.join(homedir(), "Library/Application Support/dev.provencejake.profileharbor/runtime/city.mmdb");
if (!env.HARBOR_TEST_CITY && existsSync(city)) env.HARBOR_TEST_CITY = city;
env.HARBOR_TEST_ENGINE ??= [
  path.join(root, "dist/Profile Harbor.app"), path.join(homedir(), "Applications/Profile Harbor.app"),
  "/Applications/Profile Harbor.app",
].map(app => path.join(app, "Contents/MacOS/mihomo")).find(existsSync) ?? "";

async function run(program, args) {
  return new Promise(resolve => {
    const child = spawn(program, args, {env, cwd: root, stdio: "inherit"});
    child.on("error", e => { console.error(e.message); resolve(false); });
    child.on("close", code => resolve(code === 0));
  });
}
async function evidence(name) {
  try { return JSON.parse(await readFile(path.join(dir, name), "utf8")); }
  catch (e) { if (e.code === "ENOENT") return null; throw e; }
}
function report(label, result, detail = "") {
  if (!result) process.exitCode = 1;
  console.log(`[${result == null ? "未验证" : result === "gap" ? "已知缺口" : result ? "通过" : "失败"}] ${label}${detail ? " — " + detail : ""}`);
}

let finishCapture;
try {
  const replica = path.join(dir, "db-copy");
  const copied = await run("/usr/bin/python3", ["tests/migration-copy.py", env.HARBOR_LEGACY_STORE ??
    path.join(homedir(), "Library/Application Support/dev.provencejake.profileharbor"), replica]);
  if (copied) env.HARBOR_MIGRATION_COPY = replica;
  const upgraded = copied && await run("/usr/bin/python3", ["tests/release-paths.py", dir, replica, "upgrade"]);
  const unit = await run("cargo", ["test", "--release", "--locked", "--manifest-path", "src-tauri/Cargo.toml"]);
  finishCapture = await startDnsCapture([host, host.split(".")[0] + ".local"], randomUUID() + ".invalid", process.argv.includes("--sudo-capture"));
  const firefox = ["/Applications", path.join(homedir(), "Applications")]
    .some(directory => existsSync(path.join(directory, "Firefox.app/Contents/MacOS/firefox")));
  const engine = env.HARBOR_TEST_ENGINE;
  const desktopReady = firefox && existsSync(engine) && existsSync(path.join(path.dirname(engine), "profile-harbor-guard"));
  if (!desktopReady) console.error("桌面测试需要已安装的 Firefox、Mihomo 和同目录的 profile-harbor-guard。");
  // Exercise the guard in this checkout even when Mihomo comes from an older installed app.
  const bundle=path.join(dir,"bin");
  await mkdir(bundle);
  const compiled=await run("/usr/bin/xcrun",["clang","-Wall","-Wextra","-Werror","tests/guard-observer.c","-o",path.join(bundle,"profile-harbor-guard")]);
  if(desktopReady){await symlink(path.resolve(engine),path.join(bundle,"mihomo"));env.HARBOR_TEST_ENGINE=path.join(bundle,"mihomo");}
  const stop=new AbortController();
  const captures = ["core-crash", "manager-crash", "healthy-firefox"];
  const faults = captures.map(name => watchFault(dir, name, process.argv.includes("--sudo-capture"), stop.signal));
  const desktop = desktopReady && compiled && await run(process.execPath, ["tests/desktop.mjs"]);
  const downgradeStop = new AbortController();
  const downgradeCapture = watchFault(dir, "downgrade", process.argv.includes("--sudo-capture"), downgradeStop.signal);
  const downgraded = desktop && await run("/usr/bin/python3", ["tests/release-paths.py", dir, replica, "downgrade"]);
  if (!downgraded) downgradeStop.abort();
  const downgradePackets = await downgradeCapture;
  stop.abort();
  const faultPackets=await Promise.all(faults);
  const capture = await finishCapture();
  finishCapture = null;
  const subscription = await evidence("subscription");
  const launch = await evidence("launch");
  const launchDetail = launch ? "Firefox 启动自检" : subscription ? "未取得启动自检结果" : "本地订阅导入或刷新未完成";
  const disconnected = await evidence("disconnect");
  const rows = await evidence("observations");
  const dns = await evidence("proxy-dns");
  const geo = await evidence("geo");

  console.log("\nProfile Harbor · 本机隔离基线");
  report("两个历史发布包在真实数据库副本上升级", upgraded);
  report("降级后失效套接字阻断 IPv4 / IPv6，抓包无直连", downgraded && downgradePackets.ok, downgradePackets.detail);
  report("Rust 单元回归", unit);
  report("Firefox / Mihomo 桌面回归", desktop);
  report("本地订阅导入和刷新", subscription ?? (desktopReady && unit ? false : null));
  report("出口 IP（本地节点回显及入口复核）", launch, launch ? "" : launchDetail);
  report("IPv4 入口断开后无直连", disconnected);
  report("IPv6 入口断开后无直连", disconnected);
  for (const label of ["Accept-Language", "语言列表", "时区", "日期格式区域", "数字格式区域"]) {
    report(label, launch, launchDetail);
  }
  report("代理收到未解析域名", dns);
  report("系统 DNS / mDNS 未观察到测试域名", capture.result === false ? false : dns && capture.result, capture.detail);
  report("WebRTC API 已禁用且本机 STUN 监听器未收到数据", await evidence("rtc"));
  const peer = await evidence("peer");
  report("内核 audit token 校验", Boolean(peer), peer ?? "未观察到 Firefox 对端");
  report("独立进程被配置入口拒绝并写入运行记录", await evidence("borrow"), "Firefox 同期经所选节点取回页面");
  report("独立进程直连 Mihomo 被拒绝", await evidence("inbound"), "HTTP 和 SOCKS5");
  report("配置入口仅监听 Unix 套接字", await evidence("listeners"), "lsof，目录 0700，套接字 0600");
  report("Mihomo 全部监听、控制器拒绝及入站凭据检查",await evidence("core-listeners"));
  const migrated=await evidence("migration");
  report("真实数据库副本升级及旧端口关闭", migrated?.profiles > 0,
    migrated ? `${migrated.profiles} 个配置，${migrated.tcp} 个旧 TCP 入口` : "");
  report("节点离线或拒绝认证时 Firefox 请求失败",await evidence("node-failure"));
  report("会话出口轮换后按期阻断",await evidence("rotation"));
  report("内核重启后出口改变时保持阻断", await evidence("recovery-mismatch"));
  report("正常浏览时 Firefox 无外网直连", await evidence("done-healthy-firefox") && faultPackets[2].ok, faultPackets[2].detail);
  for(const [i,name] of ["core-crash","manager-crash"].entries()){
    const measured=await evidence(name);
    report(name==="core-crash"?"SIGKILL Mihomo：浏览器断网、复核后恢复、故障窗口抓包":"SIGKILL 管理器：入口关闭、Firefox 退出、故障窗口抓包",
      measured && faultPackets[i].ok,faultPackets[i].detail);
  }
  report("页面和 Worker 隐私接口采样", rows && Array.isArray(rows) && rows.length === 2);
  if (rows) console.log(JSON.stringify({page: rows[0], worker: rows[1]}, null, 2));
  report("页面和 Worker 的 UA / 平台与 macOS 一致", rows && rows.length === 2);
  report("城市库时区与纽约测试地址一致", geo, "128.59.1.1");
  report("配置语言与美国测试节点及页面自检一致", geo, "en-US");
} finally {
  if (finishCapture) await finishCapture();
  await rm(dir, {recursive: true, force: true});
}
