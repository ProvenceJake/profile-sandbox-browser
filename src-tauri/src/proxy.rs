use crate::{
    runtime,
    store::{atomic, Store},
};
use anyhow::{ensure, Context, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::{
    fs,
    net::{IpAddr, TcpListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener as AsyncListener, TcpStream},
    runtime::Runtime,
    sync::watch,
};
static NET: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
});

#[derive(Clone)]
enum Route {
    Closed,
    Open(u16),
    Checking {
        upstream: u16,
        authorization: String,
    },
}

// During exit verification only the manager knows this attempt's proxy credential.
// Remove it before forwarding the request to Mihomo, including for HTTPS CONNECT.
async fn probe_header(front: &mut TcpStream, authorization: &str) -> Option<Vec<u8>> {
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    while request.len() < 16 * 1024 {
        let n = front.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        request.extend_from_slice(&chunk[..n]);
        let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let mut lines = std::str::from_utf8(&request[..end]).ok()?.split("\r\n");
        let first = lines.next()?;
        if !(first.starts_with("GET ") || first.starts_with("CONNECT ")) {
            return None;
        }
        let mut outgoing = first.as_bytes().to_vec();
        let mut authenticated = false;
        for line in lines {
            let (key, value) = line.split_once(':')?;
            if key.eq_ignore_ascii_case("Proxy-Authorization") {
                if authenticated || value.trim() != authorization {
                    return None;
                }
                authenticated = true;
            } else {
                outgoing.extend_from_slice(b"\r\n");
                outgoing.extend_from_slice(line.as_bytes());
            }
        }
        if !authenticated {
            return None;
        }
        outgoing.extend_from_slice(&request[end..]);
        return Some(outgoing);
    }
    None
}

async fn forward(mut front: TcpStream, route: Route) {
    let (port, header) = match route {
        Route::Closed => return,
        Route::Open(port) => (port, None),
        Route::Checking {
            upstream,
            authorization,
        } => {
            let Ok(Some(header)) = tokio::time::timeout(
                Duration::from_secs(2),
                probe_header(&mut front, &authorization),
            )
            .await
            else {
                return;
            };
            (upstream, Some(header))
        }
    };
    let Ok(mut back) = TcpStream::connect(("127.0.0.1", port)).await else {
        return;
    };
    if let Some(header) = header {
        if back.write_all(&header).await.is_err() {
            return;
        }
    }
    let _ = tokio::io::copy_bidirectional(&mut front, &mut back).await;
}

pub struct Gate {
    pub port: u16,
    state: watch::Sender<Route>,
    task: tokio::task::JoinHandle<()>,
}
impl Gate {
    pub fn new() -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let (state, rx) = watch::channel(Route::Closed);
        let task = NET.spawn(async move {
            let Ok(listener) = AsyncListener::from_std(listener) else {
                return;
            };
            while let Ok((front, _)) = listener.accept().await {
                let mut generation = rx.clone();
                let route = generation.borrow_and_update().clone();
                if matches!(route, Route::Closed) {
                    continue;
                }
                tokio::spawn(async move {
                    tokio::select! { biased;
                        _ = generation.changed() => {},
                        _ = forward(front, route) => {},
                    }
                });
            }
        });
        Ok(Self { port, state, task })
    }
    pub fn set(&self, port: Option<u16>) {
        self.state
            .send_replace(port.map_or(Route::Closed, Route::Open));
    }
    pub fn verify_exit(&self, store: &Store, upstream: u16, expected: IpAddr) -> Result<()> {
        let authorization = format!("Bearer {}", uuid::Uuid::new_v4());
        let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{}", self.port))?
            .custom_http_auth(authorization.parse()?);
        self.state.send_replace(Route::Checking {
            upstream,
            authorization,
        });
        let actual = runtime::verify_exit_with_proxy(store, proxy);
        self.set(None);
        ensure!(actual?.0 == expected, "Firefox 代理入口出口不一致");
        Ok(())
    }
}
impl Drop for Gate {
    fn drop(&mut self) {
        self.set(None);
        self.task.abort();
    }
}
pub struct Core {
    guard: Option<Child>,
    pub child: Child,
    pub ports: Vec<u16>,
    client: Client,
    dir: PathBuf,
    pub idle: Instant,
}
impl Core {
    pub fn launch(store: &Store, exe: &Path) -> Result<Self> {
        let dir = store.root.join("engine");
        let sockets = (0..5)
            .map(|_| TcpListener::bind(("127.0.0.1", 0)))
            .collect::<std::io::Result<Vec<_>>>()?;
        let ports = sockets
            .iter()
            .map(|s| Ok(s.local_addr()?.port()))
            .collect::<std::io::Result<Vec<_>>>()?;
        let socket = dir.join("api.sock");
        let _ = fs::remove_file(&socket);
        let selectors=(0..5).map(|i|json!({"name":format!("SLOT_{i}"),"type":"select","proxies":["REJECT"],"use":["nodes"]})).collect::<Vec<_>>();
        let listeners=ports.iter().enumerate().map(|(i,p)|json!({"name":format!("slot-{i}"),"type":"mixed","listen":"127.0.0.1","port":p,"proxy":format!("SLOT_{i}")})).collect::<Vec<_>>();
        let config = json!({"external-controller-unix":socket,"mode":"rule","log-level":"silent","geo-auto-update":false,"tun":{"enable":false},"dns":{"enable":false},"sniffer":{"enable":false},"profile":{"store-selected":false},"proxy-providers":{"nodes":{"type":"file","path":"./nodes.yaml"}},"proxy-groups":selectors,"listeners":listeners,"rules":["MATCH,REJECT"]});
        atomic(
            &dir.join("nodes.yaml"),
            &serde_json::to_vec(&store.provider()?)?,
        )?;
        atomic(&dir.join("config.yaml"), &serde_json::to_vec(&config)?)?;
        let client = Client::builder()
            .unix_socket(socket)
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?;
        drop(sockets);
        let child = Command::new(exe)
            .arg("-d")
            .arg(&dir)
            .arg("-f")
            .arg(dir.join("config.yaml"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Mihomo 启动失败")?;
        let mut core = Self {
            guard: None,
            child,
            ports,
            client,
            dir,
            idle: Instant::now(),
        };
        let pid = core.child.id();
        core.guard = Some(crate::supervisor::guard(
            &exe.with_file_name("profile-harbor-guard"),
            pid,
        )?);
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline && core.child.try_wait()?.is_none() {
            if core.api("GET", "/version", None).is_ok()
                && (0..5).all(|i| {
                    core.api("GET", &format!("/proxies/SLOT_{i}"), None)
                        .is_ok_and(|v| v["now"] == "REJECT")
                })
            {
                return Ok(core);
            }
            thread::sleep(Duration::from_millis(60));
        }
        anyhow::bail!("Mihomo 槽位初始化失败，请检查节点配置")
    }
    pub fn api(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let mut req = self
            .client
            .request(method.parse()?, format!("http://localhost{path}"));
        if let Some(v) = body {
            req = req.json(&v)
        }
        let res = req.send()?.error_for_status()?;
        let bytes = res.bytes()?;
        if bytes.is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_slice(&bytes)?)
        }
    }
    pub fn select(&self, slot: usize, node: &str) -> Result<()> {
        let path = format!("/proxies/SLOT_{slot}");
        self.api("PUT", &path, Some(json!({"name":node})))?;
        ensure!(
            self.api("GET", &path, None)?["now"] == node,
            "槽位选择未生效"
        );
        Ok(())
    }
    pub fn reject(&self, slot: usize) -> Result<()> {
        self.select(slot, "REJECT")?;
        let tag = format!("slot-{slot}");
        if let Some(rows) = self.api("GET", "/connections", None)?["connections"].as_array() {
            for r in rows.iter().filter(|r| r["metadata"]["inboundName"] == tag) {
                if let Some(id) = r["id"].as_str() {
                    self.api("DELETE", &format!("/connections/{id}"), None)?;
                }
            }
        }
        Ok(())
    }
    pub fn refresh(&self, store: &Store) -> Result<()> {
        atomic(
            &self.dir.join("nodes.yaml"),
            &serde_json::to_vec(&store.provider()?)?,
        )?;
        self.api("PUT", "/providers/proxies/nodes", None)?;
        Ok(())
    }
}
impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(mut guard) = self.guard.take() {
            drop(guard.stdin.take());
            let _ = guard.wait();
        }
        for f in ["nodes.yaml", "config.yaml", "api.sock"] {
            let _ = fs::remove_file(self.dir.join(f));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;

    #[test]
    fn browser_stays_offline_during_exit_check() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::open(root.path().to_owned())?;
        store.setting_set("echo", "https://example.invalid/echo")?;
        store.setting_set("fallback", "http://localhost/echo")?;
        let gate = Gate::new()?;
        let upstream = TcpListener::bind(("127.0.0.1", 0))?;
        let upstream_port = upstream.local_addr()?.port();
        let gate_port = gate.port;
        let checked = thread::spawn(move || {
            // Deliberately return a different exit. A failed check must leave the gate closed.
            let result = gate.verify_exit(&store, upstream_port, "8.8.8.8".parse().unwrap());
            (gate, result)
        });
        upstream.set_nonblocking(true)?;
        let request_at_upstream = |method: &str| -> Result<TcpStream> {
            let deadline = Instant::now() + Duration::from_secs(4);
            let echo = loop {
                match upstream.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err)
                        if err.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(err) => return Err(err.into()),
                }
            };
            echo.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut reader = BufReader::new(&echo);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            assert!(line.starts_with(method));
            loop {
                line.clear();
                assert!(reader.read_line(&mut line)? > 0);
                if line == "\r\n" {
                    break;
                }
                assert!(!line
                    .to_ascii_lowercase()
                    .starts_with("proxy-authorization:"));
            }
            Ok(echo)
        };
        // Verify CONNECT credentials reach the gate but never the upstream proxy.
        request_at_upstream("CONNECT ")?
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")?;
        let mut echo = request_at_upstream("GET ")?;
        let denied = |request: &[u8]| -> Result<()> {
            let mut browser = TcpStream::connect(("127.0.0.1", gate_port))?;
            browser.set_read_timeout(Some(Duration::from_secs(2)))?;
            browser.write_all(request)?;
            let mut reply = [0; 1];
            match browser.read(&mut reply) {
                Ok(0) => (),
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => (),
                other => panic!("browser connection was not rejected: {other:?}"),
            }
            Ok(())
        };
        denied(b"GET http://localhost/browse HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
        denied(b"CONNECT localhost:443 HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
        assert_eq!(
            upstream.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        echo.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n9.9.9.9")?;
        let (_gate, result) = checked.join().unwrap();
        assert!(result.unwrap_err().to_string().contains("出口不一致"));
        denied(b"GET http://localhost/ HTTP/1.1\r\n\r\n")?;
        Ok(())
    }
}
