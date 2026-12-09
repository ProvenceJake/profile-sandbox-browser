import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import dgram from "node:dgram";
import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { supervisor } from "./dns-capture.mjs";

// Each test registers its real process tree before sending SIGKILL. Only packet
// counts are retained. Calibration datagrams use two distinct loopback ports.
export async function watchFault(dir, name, sudo, stop) {
  const file = key => path.join(dir, key + "-" + name);
  async function until(test, timeout) {
    const limit = Date.now() + timeout;
    while (!stop.aborted && Date.now() < limit) {
      const value = await test();
      if (value) return value;
      await delay(30);
    }
    return false;
  }
  async function read(key) {
    try { return JSON.parse(await readFile(file(key), "utf8")); }
    catch (err) { if (err.code === "ENOENT") return null; throw err; }
  }
  let child, closed;
  const controls = [];
  try {
    const pids = await until(() => read("arm"), 240000);
    if (!Array.isArray(pids) || !pids.length || !pids.every(n => Number.isSafeInteger(n) && n > 1)) {
      return {ok: false, detail: "缺少被测进程"};
    }
    for (let i=0; i<2; i++) {
      const s=dgram.createSocket("udp4");
      controls.push(s);
      s.bind(0,"127.0.0.1");
      await once(s,"listening");
    }
    const ports = controls.map(s => s.address().port);
    const match = [...new Set([...pids, process.pid])].flatMap(p => ["pid="+p, "epid="+p]).join(" or ");
    const filter = "(ip or ip6) and (not ((src net 127.0.0.0/8 and dst net 127.0.0.0/8) or (src host ::1 and dst host ::1)) or (udp and dst host 127.0.0.1 and (dst port "+ports.join(" or dst port ")+")))";
    const args = ["-c",supervisor,"harbor-fault-capture","-p","-i","pktap,all","--immediate-mode","-tt","-nn","-q","-l","-s","96","-Q","dir=out and ("+match+")",filter];
    child = sudo ? spawn("/usr/bin/sudo",["-n","/bin/sh",...args]) : spawn("/bin/sh",args);
    let ready=false, ended=false, dropped, packets=0, diagnostic="";
    const calibrated=[false,false];
    closed=new Promise(resolve=>child.once("close",code=>{ended=true; resolve(code);}));
    child.on("error",err=>{diagnostic=err.message;});
    child.stdin.on("error",()=>{});
    function line(text) {
      if (text.includes("listening on")) ready=true;
      const drops=text.match(/^\s*(\d+) packets? dropped by kernel/);
      if(drops)dropped=Number(drops[1]);
      if(/^(tcpdump|sudo):.*(permission|permitted|password|syntax|invalid)/i.test(text)) diagnostic=text.trim();
      if(!/^\d+\.\d+\s/.test(text))return;
      const index=ports.findIndex(port=>text.includes("> 127.0.0.1."+port+":"));
      if(index>=0)calibrated[index]=true;
      else packets++;
    }
    for(const input of [child.stdout,child.stderr])createInterface({input}).on("line",line);
    await until(()=>ready || ended || diagnostic,4000);
    async function calibrate(i) {
      for(let n=0;n<8 && ready && !ended && !calibrated[i];n++){
        controls[i].send(Buffer.from([i]),ports[i],"127.0.0.1");
        await delay(120);
      }
    }
    await calibrate(0);
    const initial=calibrated[0] && !ended;
    await writeFile(file("armed"),JSON.stringify(initial));
    const done=await until(()=>read("done"),20000);
    await calibrate(1);
    child.stdin.end("stop\n");
    const status=await Promise.race([closed,delay(4000,-1,{ref:false})]);
    const ok=!!done && initial && calibrated[1] && status===0 && dropped===0 && packets===0;
    return {ok,detail:diagnostic || `校准 ${Number(initial)}/${Number(calibrated[1])}，外网包 ${packets}，内核丢包 ${dropped??"未知"}，退出 ${status}`};
  } finally {
    if(child && !child.stdin.destroyed)child.stdin.end();
    for(const s of controls)s.close();
  }
}
