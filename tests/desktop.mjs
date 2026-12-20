import { startFixture } from "../probes/fixtures.mjs";
import { spawn } from "node:child_process";
import { once } from "node:events";
import http from "node:http";
import net from "node:net";
import { appendFileSync, renameSync, writeFileSync } from "node:fs";
import path from "node:path";

const languages = process.argv.includes("--languages");
// Only the explicit language test can tunnel Mozilla release downloads,
// through a caller-supplied local HTTP proxy. Keep all other hosts blocked.
function archiveTunnel() {
  const proxy = new URL(process.env.HARBOR_TEST_ARCHIVE_PROXY);
  if (proxy.protocol !== "http:" || !["127.0.0.1", "localhost"].includes(proxy.hostname)
    || proxy.username || proxy.password) throw new Error("Expected a local test HTTP proxy");
  return (client, head) => {
    const upstream = net.connect(Number(proxy.port || 80), proxy.hostname);
    upstream.on("error", () => client.destroy());
    client.on("close", () => upstream.destroy());
    upstream.write("CONNECT archive.mozilla.org:443 HTTP/1.1\r\nHost: archive.mozilla.org:443\r\n\r\n");
    if (head.length) upstream.write(head);
    client.pipe(upstream).pipe(client);
  };
}
const archive = languages ? archiveTunnel() : null;
const fixtures = [];
let subscription;
const ipv6 = http.createServer((req, res) =>
  res.end("reachable direct IPv6 origin"),
);
ipv6.listen(0, "::1");
await once(ipv6, "listening");
try {
  const countries = languages ? ["JP", "MY", "GB", "US", "GB"] : ["JP", "JP", "FR", "US", "GB"];
  const addresses = languages ? [null, "175.136.1.1", "81.2.69.142", "128.59.1.1", "81.2.69.142"] : [];
  for (const [i, country] of countries.entries()) {
    const ip = addresses[i] ?? (i === 3 ? "128.59.1.1" : "9.9.9." + (i + 1));
    fixtures.push(
      await startFixture(
        "local-" + i,
        "ip=" + ip + "\nloc=" + country,
        (id, failed) => {
          if (!process.env.HARBOR_BASELINE_DIR) return;
          const proof = path.join(process.env.HARBOR_BASELINE_DIR, "proof-" + id);
          writeFileSync(proof + ".tmp", "local-" + i);
          renameSync(proof + ".tmp", proof);
          const failures = (failed ?? "").split(",").filter(Boolean).map(Number);
          const sample = { at: Date.now(), node: i, failed: failures.filter(Number.isSafeInteger) };
          appendFileSync(proof + ".jsonl", JSON.stringify(sample) + "\n");
        },
        i === 1 || i === 4 ? archive : null,
      ),
    );
  }
  subscription = http.createServer(async (req,res) => {
    if(req.method==="POST"){
      const mode=req.url.slice(1);
      try {await fixtures[0].setMode(mode);res.end(String(fixtures[0].challenges));}
      catch {res.writeHead(400).end();}
      return;
    }
    res.end(
      JSON.stringify({
        proxies: fixtures.map((f, i) => ({
          name: "Node " + i,
          type: "http",
          server: "127.0.0.1",
          port: f.port,
        })),
      }),
    );
  });
  subscription.listen(0, "127.0.0.1");
  await once(subscription, "listening");
  const env = {
    ...process.env,
    HARBOR_TEST_SUB:
      "http://127.0.0.1:" + subscription.address().port + "/list",
    HARBOR_TEST_V6: String(ipv6.address().port),
    HARBOR_TEST_PORTS: fixtures.map((f) => f.port).join(","),
  };
  const child = spawn(
    "cargo",
    [
      "test",
      "--release",
      "--locked",
      "--manifest-path",
      "src-tauri/Cargo.toml",
      languages ? "language_flow" : "desktop_flow",
      "--",
      "--ignored",
      "--nocapture",
      "--test-threads=1",
    ],
    { env, stdio: "inherit" },
  );
  const [code] = await once(child, "exit");
  process.exitCode = code ?? 1;
} finally {
  subscription?.close();
  ipv6.close();
  await Promise.all(fixtures.map((f) => f.close()));
}
