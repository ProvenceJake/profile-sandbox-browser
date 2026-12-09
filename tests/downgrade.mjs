// Run against a disposable post-upgrade profile while the archived manager owns its database.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { access, readdir, readFile, writeFile } from "node:fs/promises";
import http from "node:http";
import { homedir } from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const [stage, store] = process.argv.slice(2);
const profiles = path.join(store, "profiles");
let directory;
for (const id of await readdir(profiles)) {
  const candidate = path.join(profiles, id, "firefox");
  const prefs = await readFile(path.join(candidate, "user.js"), "utf8").catch(() => "");
  const stale = prefs.match(/^user_pref\("network.proxy.socks", "(file:[^"]+)"\);$/m)?.[1];
  if (stale && !existsSync(fileURLToPath(stale)) && prefs.includes('user_pref("network.proxy.failover_direct", false);')) {
    directory = candidate;
    break;
  }
}
assert.ok(directory, "No migrated profile with a retired Unix socket");
const firefoxApp = ["/Applications", path.join(homedir(), "Applications")]
  .map(base => path.join(base, "Firefox.app")).find(existsSync);
execFileSync("/usr/bin/codesign", ["--verify", "--strict", "-R",
  '=anchor apple generic and certificate leaf[subject.OU] = "43AQ936H96" and identifier "org.mozilla.firefox"', firefoxApp]);

let hits = 0;
const origins = [];
let browser, ws, exited;
try {
  for (const address of ["127.0.0.1", "::1"]) {
    const server = http.createServer((req, res) => { hits++; res.end("direct origin"); });
    origins.push(server);
    server.listen(0, address);
    await once(server, "listening");
  }
  const urls = origins.map(server => {
    const {address, port} = server.address();
    return "http://" + (address.includes(":") ? "[" + address + "]" : address) + ":" + port + "/";
  });
  for (const url of urls) assert.equal(await (await fetch(url)).text(), "direct origin");
  assert.equal(hits, 2);

  browser = spawn(path.join(firefoxApp, "Contents/MacOS/firefox"), [
    "-headless", "-no-remote", "-profile", directory, "--remote-debugging-port", "0", "about:blank"
  ], {stdio: ["ignore", "ignore", "pipe"], env: {...process.env, MOZ_DISABLE_NONLOCAL_CONNECTIONS: "1"}});
  exited = once(browser, "exit");
  let diagnostics = "";
  browser.stderr.on("data", chunk => { diagnostics = (diagnostics + chunk).slice(-8192); });
  const until = async (test, timeout, label) => {
    const deadline = Date.now() + timeout;
    while (Date.now() < deadline && browser.exitCode === null) {
      const value = await test();
      if (value) return value;
      await delay(40);
    }
    throw Error(label);
  };
  const port = await until(() => diagnostics.match(/WebDriver BiDi listening on ws:\/\/[^: ]+:(\d+)/)?.[1],
    15000, "Firefox browser control not ready");
  ws = new WebSocket("ws://127.0.0.1:" + port + "/session");
  await Promise.race([once(ws, "open"), delay(4000, null, {ref:false}).then(() => {throw Error("WebSocket timeout");})]);
  let serial = 0;
  async function command(method, params) {
    const id = ++serial;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => finish(Error("Timeout: " + method)), 6000);
      const finish = (err, result) => {
        clearTimeout(timer);
        ws.removeEventListener("message", onMessage);
        if (err) reject(err); else resolve(result);
      };
      const onMessage = e => {
        const message = JSON.parse(e.data);
        if (message.id !== id) return;
        finish(message.type === "error" ? Error(message.message) : null, message.result);
      };
      ws.addEventListener("message", onMessage);
      ws.send(JSON.stringify({id, method, params}));
    });
  }
  await command("session.new", {capabilities:{alwaysMatch:{}}});
  const {contexts} = await command("browsingContext.getTree", {});
  const context = contexts[0].context;
  const processes = execFileSync("/bin/ps", ["-Ao", "pid=,ppid="], {encoding:"utf8"})
    .trim().split("\n").map(row => row.trim().split(/\s+/).map(Number));
  const pids = [browser.pid];
  for (const pid of pids) pids.push(...processes.filter(([,parent]) => parent === pid).map(([child]) => child));
  await writeFile(path.join(stage, "arm-downgrade"), JSON.stringify(pids));
  await until(() => access(path.join(stage, "armed-downgrade")).then(()=>true,()=>false), 10000, "capture did not arm");
  for (const url of urls) {
    // The navigation may itself report a network error. Require the browser's error document as well.
    await command("browsingContext.navigate", {context, url, wait:"none"}).catch(() => {});
    let lastState = "";
    await until(async () => {
      const result = await command("script.evaluate", {expression:"document.documentURI",
        target:{context}, awaitPromise:false});
      const value = result.result?.value ?? "";
      lastState = value;
      if (!value.startsWith("about:neterror?")) return false;
      const params = new URL(value).searchParams;
      return params.get("e") === "proxyConnectFailure" && params.get("u") === url;
    }, 5000, "No explicit proxy connection failure for " + url).catch(err => { throw Error(err.message + " · " + lastState + " · origin hits " + hits); });
  }
  assert.equal(hits, 2, "Firefox reached a direct origin");
  await writeFile(path.join(stage, "done-downgrade"), "true");
  console.log("Retired socket: Firefox returned proxyConnectFailure for both IPv4 and IPv6 controls");
} finally {
  ws?.close();
  if (browser && browser.exitCode === null) {
    browser.kill("SIGTERM");
    await Promise.race([exited, delay(3000, null, {ref:false})]);
    if (browser.exitCode === null && browser.signalCode === null) {browser.kill("SIGKILL"); await exited;}
  }
  for (const server of origins) {server.closeAllConnections(); server.close();}
}
