use crate::{
    runtime::read_response,
    store::{atomic, Store},
};
use anyhow::{anyhow, ensure, Context, Result};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;

pub(crate) const SLOT_COUNT: usize = 5;

fn controller_limit(path: &str) -> usize {
    match path {
        // Connections contain per-request metadata. Selector lists can contain
        // thousands of UUIDs. Other calls only return acknowledgments or a version.
        "/connections" => 8 * 1024 * 1024,
        path if path.starts_with("/proxies/") => 4 * 1024 * 1024,
        _ => 64 * 1024,
    }
}

#[derive(Deserialize)]
struct Version {
    version: String,
}

#[derive(Deserialize)]
struct Selection {
    now: String,
}

#[derive(Deserialize)]
struct Connections {
    // Mihomo may report null for an empty list. A missing field is an error.
    #[serde(deserialize_with = "Option::deserialize")]
    connections: Option<Vec<Connection>>,
}

#[derive(Deserialize)]
struct Connection {
    id: String,
    metadata: ConnectionMetadata,
}

#[derive(Deserialize)]
struct ConnectionMetadata {
    #[serde(rename = "inboundName")]
    inbound: String,
}

fn controller_json<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T> {
    // A response body may contain upstream node details. Keep it out of events.
    ensure!(
        bytes.trim_ascii_start().starts_with(b"{"),
        "Mihomo 控制器响应格式异常"
    );
    serde_json::from_slice(bytes).map_err(|_| anyhow!("Mihomo 控制器响应格式异常"))
}

pub(crate) static NET: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
});

#[derive(Clone)]
pub struct Inbound {
    pub port: u16,
    username: String,
    password: String,
}
impl Inbound {
    pub(crate) fn new(port: u16) -> Self {
        Self {
            port,
            username: uuid::Uuid::new_v4().simple().to_string(),
            password: uuid::Uuid::new_v4().simple().to_string(),
        }
    }
    pub fn proxy(&self) -> Result<reqwest::Proxy> {
        Ok(
            reqwest::Proxy::all(format!("http://127.0.0.1:{}", self.port))?
                .basic_auth(&self.username, &self.password),
        )
    }
    pub fn socks_auth(&self) -> Vec<u8> {
        let mut packet = vec![1, self.username.len() as u8];
        packet.extend(self.username.bytes());
        packet.push(self.password.len() as u8);
        packet.extend(self.password.bytes());
        packet
    }
}
pub struct Core {
    guard: Option<Child>,
    pub child: Child,
    pub inbounds: Vec<Inbound>,
    controller: u16,
    secret: String,
    client: Client,
    dir: PathBuf,
    pub idle: Instant,
    pub exited: tokio::sync::watch::Sender<bool>,
}
impl Core {
    pub fn launch(store: &Store, exe: &Path) -> Result<Self> {
        let dir = store.root.join("engine");
        let sockets = (0..SLOT_COUNT)
            .map(|_| TcpListener::bind(("127.0.0.1", 0)))
            .collect::<std::io::Result<Vec<_>>>()?;
        let ports = sockets
            .iter()
            .map(|s| Ok(s.local_addr()?.port()))
            .collect::<std::io::Result<Vec<_>>>()?;
        let controller_socket = TcpListener::bind(("127.0.0.1", 0))?;
        let controller = controller_socket.local_addr()?.port();
        let secret = uuid::Uuid::new_v4().simple().to_string();
        let inbounds: Vec<_> = ports.into_iter().map(Inbound::new).collect();
        let mut selectors = Vec::with_capacity(SLOT_COUNT);
        let mut listeners = Vec::with_capacity(SLOT_COUNT);
        for (index, inbound) in inbounds.iter().enumerate() {
            let selector = format!("SLOT_{index}");
            selectors.push(json!({
                "name": selector,
                "type": "select",
                "proxies": ["REJECT"],
                "use": ["nodes"]
            }));
            listeners.push(json!({
                "name": format!("slot-{index}"),
                "type": "mixed",
                "listen": "127.0.0.1",
                "port": inbound.port,
                "udp": false,
                "users": [{"username": inbound.username, "password": inbound.password}],
                "proxy": selector
            }));
        }
        let config = json!({
            "external-controller": format!("127.0.0.1:{controller}"),
            "secret": secret,
            "allow-lan": false,
            "redir-port": 0,
            "tproxy-port": 0,
            "mode": "rule",
            "log-level": "silent",
            "geo-auto-update": false,
            "tun": {"enable": false},
            "dns": {"enable": false},
            "sniffer": {"enable": false},
            "profile": {"store-selected": false},
            "proxy-providers": {"nodes": {"type": "file", "path": "./nodes.yaml"}},
            "proxy-groups": selectors,
            "listeners": listeners,
            "rules": ["MATCH,REJECT"]
        });
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?;
        let provider = write_provider(store)?;
        drop((sockets, controller_socket));
        let mut command = Command::new(exe);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("CLASH_") {
                command.env_remove(name);
            }
        }
        let child = command
            .arg("-d")
            .arg(&dir)
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Mihomo 启动失败")?;
        let mut core = Self {
            guard: None,
            child,
            inbounds,
            controller,
            secret,
            client,
            dir,
            idle: Instant::now(),
            exited: tokio::sync::watch::channel(false).0,
        };
        let pid = core.child.id();
        core.guard = Some(crate::supervisor::guard(
            &exe.with_file_name("profile-harbor-guard"),
            pid,
            None,
        )?);
        core.child
            .stdin
            .take()
            .context("Mihomo 配置管道缺失")?
            .write_all(&serde_json::to_vec(&config)?)?;
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline && core.child.try_wait()?.is_none() {
            if core.api("GET", "/version", None).is_ok()
                && (0..SLOT_COUNT).all(|i| core.selected(i).is_ok_and(|s| s == "REJECT"))
            {
                provider.close()?;
                core.verify_authentication()?;
                return Ok(core);
            }
            thread::sleep(Duration::from_millis(60));
        }
        anyhow::bail!("Mihomo 槽位初始化失败，请检查节点配置")
    }
    fn verify_authentication(&self) -> Result<()> {
        let status = self
            .client
            .get(format!("http://127.0.0.1:{}/version", self.controller))
            .send()
            .map_err(|_| anyhow!("Mihomo 控制器认证检查失败"))?
            .status();
        ensure!(
            status == reqwest::StatusCode::UNAUTHORIZED,
            "Mihomo 控制器未拒绝匿名请求"
        );
        // Slots still select REJECT. A future core ignoring listener auth must
        // fail startup before selection of a user's node.
        for slot in &self.inbounds {
            let client = Client::builder()
                .no_proxy()
                .proxy(reqwest::Proxy::all(format!(
                    "http://127.0.0.1:{}",
                    slot.port
                ))?)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(2))
                .build()?;
            let status = client
                .get("http://127.0.0.1/")
                .send()
                .map_err(|_| anyhow!("Mihomo 入站认证检查失败"))?
                .status();
            ensure!(
                status == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED,
                "Mihomo 入站未拒绝匿名请求"
            );
        }
        Ok(())
    }
    fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Vec<u8>> {
        let mut req = self.client.request(
            method.parse()?,
            format!("http://127.0.0.1:{}{path}", self.controller),
        );
        req = req.bearer_auth(&self.secret);
        if let Some(v) = body {
            req = req.json(&v)
        }
        let response = req.send().map_err(|_| anyhow!("无法连接 Mihomo 控制器"))?;
        if method != "GET" && response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(Vec::new());
        }
        read_response(response.status(), response, controller_limit(path))
            .context("读取 Mihomo 控制器响应失败")
    }
    pub fn api(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let bytes = self.request(method, path, body)?;
        if bytes.is_empty() && method != "GET" {
            return Ok(Value::Null);
        }
        if path == "/version" {
            let result: Version = controller_json(&bytes)?;
            ensure!(
                !result.version.trim().is_empty(),
                "Mihomo 控制器缺少版本信息"
            );
        }
        controller_json(&bytes)
    }
    fn selected(&self, slot: usize) -> Result<String> {
        let bytes = self.request("GET", &format!("/proxies/SLOT_{slot}"), None)?;
        Ok(controller_json::<Selection>(&bytes)?.now)
    }
    pub fn select(&self, slot: usize, node: &str) -> Result<()> {
        let path = format!("/proxies/SLOT_{slot}");
        self.api("PUT", &path, Some(json!({"name":node})))?;
        ensure!(self.selected(slot)? == node, "槽位选择未生效");
        Ok(())
    }
    pub fn reject(&self, slot: usize) -> Result<()> {
        self.select(slot, "REJECT")?;
        let tag = format!("slot-{slot}");
        let bytes = self.request("GET", "/connections", None)?;
        let list: Connections = controller_json(&bytes)?;
        for row in list.connections.unwrap_or_default() {
            if row.metadata.inbound == tag {
                let id = row.id;
                ensure!(
                    (1..=128).contains(&id.len())
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
                    "Mihomo 连接标识无效"
                );
                self.api("DELETE", &format!("/connections/{id}"), None)?;
            }
        }
        Ok(())
    }
    pub fn refresh(&self, store: &Store) -> Result<()> {
        let provider = write_provider(store)?;
        self.api("PUT", "/providers/proxies/nodes", None)?;
        provider.close()?;
        Ok(())
    }
}
impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(guard) = self.guard.take() {
            crate::supervisor::stop_guard(guard);
        }
        for f in ["nodes.yaml", "config.yaml", "api.sock"] {
            let _ = fs::remove_file(self.dir.join(f));
        }
    }
}

fn write_provider(store: &Store) -> Result<tempfile::TempPath> {
    let path = store.root.join("engine/nodes.yaml");
    atomic(&path, &serde_json::to_vec(&store.provider()?)?)?;
    Ok(tempfile::TempPath::try_from_path(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_reads_require_unambiguous_fields() -> Result<()> {
        assert_eq!(
            controller_json::<Selection>(br#"{"now":"REJECT","all":[]}"#)?.now,
            "REJECT"
        );
        assert!(controller_json::<Selection>(br#"{"now":"a","now":"b"}"#).is_err());
        assert!(controller_json::<Selection>(br#"["REJECT"]"#).is_err());
        assert!(controller_json::<Version>(br#"{"version":"a","version":"b"}"#).is_err());
        assert!(controller_json::<Connections>(br#"{}"#).is_err());
        assert!(controller_json::<Connections>(br#"{"connections":null}"#)?
            .connections
            .is_none());
        assert!(controller_json::<Connections>(br#"{"connections":[{"id":"1"}]}"#).is_err());
        let parsed: Connections = controller_json(
            br#"{"connections":[{"id":"1","metadata":{"inboundName":"slot-0"}}]}"#,
        )?;
        assert_eq!(parsed.connections.unwrap()[0].metadata.inbound, "slot-0");
        Ok(())
    }
}

#[cfg(test)]
impl Core {
    pub fn audit_listeners(&self, store: &Store) -> Result<()> {
        use std::{
            collections::BTreeSet,
            net::{Ipv6Addr, TcpStream},
        };
        let listing = Command::new("/usr/sbin/lsof")
            .args([
                "-nP",
                "-a",
                "-p",
                &self.child.id().to_string(),
                "-i",
                "-F",
                "PntT",
            ])
            .output()?;
        ensure!(listing.status.success());
        let output = String::from_utf8(listing.stdout)?;
        let ports = std::iter::once(self.controller)
            .chain(self.inbounds.iter().map(|n| n.port))
            .collect::<Vec<_>>();
        let expected = ports
            .iter()
            .map(|p| format!("127.0.0.1:{p}"))
            .collect::<BTreeSet<_>>();
        let mut listeners = BTreeSet::new();
        for fd in output.split("\nf") {
            ensure!(
                !fd.lines().any(|l| l == "PUDP"),
                "Mihomo 存在额外 UDP 套接字"
            );
            if fd.lines().any(|l| l == "TST=LISTEN") {
                listeners.insert(
                    fd.lines()
                        .find_map(|l| l.strip_prefix('n'))
                        .context("lsof 未报告地址")?
                        .to_owned(),
                );
            }
        }
        ensure!(listeners == expected, "监听清单与声明不一致: {listeners:?}");
        for p in ports {
            let control = p == self.controller;
            let mut curl = Command::new("/usr/bin/curl");
            curl.args([
                "-q",
                "-s",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                "--max-time",
                "2",
            ]);
            if control {
                curl.args(["--noproxy", "*", &format!("http://127.0.0.1:{p}/version")]);
            } else {
                curl.args([
                    "--noproxy",
                    "",
                    "-x",
                    &format!("http://127.0.0.1:{p}"),
                    "http://localhost/",
                ]);
            }
            let res = curl.output()?;
            ensure!(res.status.success() && res.stdout == if control { b"401" } else { b"407" });
            ensure!(TcpStream::connect((Ipv6Addr::LOCALHOST, p))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused));
            println!(
                "Mihomo 127.0.0.1:{p}/TCP  匿名 {}；[::1]:{p} 拒绝连接",
                if control { 401 } else { 407 }
            );
        }
        let args = Command::new("/bin/ps")
            .args(["-ww", "-p", &self.child.id().to_string(), "-o", "command="])
            .output()?;
        ensure!(
            args.status.success()
                && String::from_utf8_lossy(&args.stdout)
                    .trim_end()
                    .ends_with("-f -")
        );
        let secrets = std::iter::once(&self.secret)
            .chain(
                self.inbounds
                    .iter()
                    .flat_map(|s| [&s.username, &s.password]),
            )
            .collect::<Vec<_>>();
        let clean = |data: &[u8]| {
            secrets
                .iter()
                .all(|s| !data.windows(s.len()).any(|v| v == s.as_bytes()))
        };
        ensure!(clean(&args.stdout));
        for file in fs::read_dir(&self.dir)?.chain(fs::read_dir(&store.root)?) {
            let path = file?.path();
            if path.is_file() {
                ensure!(clean(&fs::read(path)?), "运行文件含入站凭据");
            }
        }
        ensure!(!self.dir.join("config.yaml").exists() && !self.dir.join("nodes.yaml").exists());
        crate::baseline_record("core-listeners", &json!(true))
    }
}
