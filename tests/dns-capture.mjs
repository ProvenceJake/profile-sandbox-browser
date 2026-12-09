import { spawn } from "node:child_process";
import dgram from "node:dgram";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";

// The process that starts tcpdump owns its shutdown. The control pipe closes
// even if Node exits unexpectedly. No input from the pipe is executed.
export const supervisor = `
/usr/sbin/tcpdump "$@" </dev/null &
capture=$!
stop() { kill -TERM "$capture" 2>/dev/null || :; }
trap stop HUP INT TERM
IFS= read -r _ || :
kill -TERM "$capture" 2>/dev/null || { wait "$capture"; exit 1; }
wait "$capture"
`;

async function sendControl(name) {
  const socket = dgram.createSocket("udp4");
  const labels = name.split(".").map(label => Buffer.concat([Buffer.from([label.length]), Buffer.from(label)]));
  // An unsolicited response is visible to tcpdump without asking the resolver to recurse.
  const packet = Buffer.concat([Buffer.from("abcd81830001000000000000", "hex"), ...labels, Buffer.from("0000010001", "hex")]);
  try {
    await new Promise((resolve, reject) => socket.send(packet, 53, "127.0.0.1", err => err ? reject(err) : resolve()));
  } finally { socket.close(); }
}

export async function startDnsCapture(hosts, control, useSudo) {
  const args = ["-c", supervisor, "harbor-capture", "-p", "-i", "pktap,all", "--immediate-mode",
    "-s", "0", "-nn", "-l", "-vv", "port 53 or port 5353"];
  const child = useSudo ? spawn("/usr/bin/sudo", ["/bin/sh", ...args]) : spawn("/bin/sh", args);
  let listening = false, exited = false, observed = false, dropped, error;
  const controls = ["start." + control, "end." + control];
  const seen = new Set();
  child.stdin.on("error", err => { error ??= err.message; });
  const closed = new Promise(resolve => {
    child.once("error", err => { error = err.message; });
    child.once("close", (code, signal) => { exited = true; resolve(signal ?? code); });
  });
  function observe(line) {
    if (line.includes("listening on")) listening = true;
    if (/^(tcpdump|sudo):/i.test(line) && /permission|permitted|password|device|terminal|tty|failed|denied/i.test(line)) error = line.trim();
    const count = /^\s*(\d+) packets? dropped by kernel\b/i.exec(line);
    if (count) dropped = Number(count[1]);
    const lower = line.toLowerCase();
    if (hosts.some(host => lower.includes(host))) observed = true;
    for (const name of controls) if (lower.includes(name)) seen.add(name);
  }
  for (const input of [child.stdout, child.stderr]) createInterface({input}).on("line", observe);
  for (let i = 0; i < (useSudo ? 1200 : 50) && !listening && !exited && !error; i++) await delay(100);
  async function calibrate(name) {
    for (let i = 0; i < 6 && !seen.has(name) && !exited && !error; i++) {
      try { await sendControl(name); } catch (err) { error = err.message; }
      await delay(200);
    }
  }
  if (listening) await calibrate(controls[0]);
  return async () => {
    if (listening && !exited) await calibrate(controls[1]);
    child.stdin.end("stop\n");
    const code = await Promise.race([closed, delay(8000, "timeout", {ref: false})]);
    if (observed) return {result: false, detail: "观察到本轮 Firefox 测试域名的 DNS 数据包"};
    const issues = [];
    if (error) issues.push(error);
    if (!listening) issues.push("监听未就绪");
    if (!seen.has(controls[0])) issues.push("未收到启动校准包");
    if (!seen.has(controls[1])) issues.push("未收到结束校准包");
    if (code !== 0) issues.push("抓包退出状态 " + code);
    if (dropped !== 0) issues.push(dropped === undefined ? "未收到内核丢包统计" : "内核丢包 " + dropped);
    return issues.length ? {result: null, detail: issues.join("，")} : {result: true, detail: ""};
  };
}
