//! One Firefox-only SOCKS5 entry point. Route replacements cancel active streams.
use crate::{
    peer::{AuditToken, Owner},
    proxy::Inbound,
    runtime,
    store::Store,
};
use anyhow::{ensure, Context, Result};
use std::{
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::PermissionsExt, net::UnixStream as LocalStream},
    },
    path::{Path, PathBuf},
    sync::{mpsc, Arc, OnceLock},
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UnixListener, UnixStream},
    sync::{watch, Semaphore},
};

// Count handshakes and established relays against the same per-profile budget.
const MAX_RELAYS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    CoreExited,
    ExitChanged,
    ProbeFailed,
    ListenerFailed,
}

impl Fault {
    pub fn message(self) -> &'static str {
        match self {
            Self::CoreExited => "代理内核退出，已阻断",
            Self::ExitChanged => "会话出口或固定 IP 不匹配，已阻断",
            Self::ProbeFailed => "会话出口复核失败或超时，已阻断",
            Self::ListenerFailed => "代理入口监听失败，已阻断，请重启此配置",
        }
    }
}

pub struct LocalRequest {
    pub stream: LocalStream,
    pub authority: String,
}
#[derive(Clone)]
enum Route {
    Closed,
    Local {
        host: Option<String>,
        requests: mpsc::SyncSender<LocalRequest>,
    },
    Open(Arc<Inbound>),
    Blocked(Fault),
}

pub struct Gate {
    _directory: tempfile::TempDir,
    pub path: PathBuf,
    owner: Arc<OnceLock<Owner>>,
    #[cfg(test)]
    pub last_peer: Arc<std::sync::atomic::AtomicI32>,
    state: watch::Sender<Route>,
    task: tokio::task::JoinHandle<()>,
}

fn socket_path(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("proxy.sock");
    ensure!(
        path.as_os_str().as_bytes().len() < 104,
        "Unix 代理路径超过 sockaddr_un 限制"
    );
    Ok(path)
}

impl Gate {
    pub fn new(store: &Store, profile: &str, wake: mpsc::Sender<()>) -> Result<Self> {
        let directory = tempfile::Builder::new().prefix("ph-").tempdir_in("/tmp")?;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
        let path = socket_path(directory.path())?;
        let socket = std::os::unix::net::UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        socket.set_nonblocking(true)?;
        let _runtime = crate::proxy::NET.enter();
        let listener = UnixListener::from_std(socket)?;
        let (state, routes) = watch::channel(Route::Closed);
        let owner = Arc::new(OnceLock::<Owner>::new());
        let identity = owner.clone();
        let db =
            crate::store::open_database(&store.root, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let profile = profile.to_owned();
        let (denied, mut events) = tokio::sync::mpsc::channel::<(i64, Option<i32>)>(32);
        thread::Builder::new()
            .name("profile-gate-audit".into())
            .spawn(move || {
                while let Some((time, pid)) = events.blocking_recv() {
                    if db
                        .execute(
                            "INSERT INTO events VALUES(?,?,?)",
                            rusqlite::params![
                                time,
                                profile,
                                format!(
                                    "Unix 代理拒绝连接：对端身份与 Firefox 配置不匹配，PID {}",
                                    pid.map_or_else(|| "未知".into(), |p| p.to_string())
                                )
                            ],
                        )
                        .is_err()
                    {
                        eprintln!("未能写入 Unix 代理拒绝记录");
                    }
                }
            })?;
        #[cfg(test)]
        let last_peer = Arc::new(std::sync::atomic::AtomicI32::new(0));
        #[cfg(test)]
        let observed = last_peer.clone();
        let monitor = state.clone();
        let task = crate::proxy::NET.spawn(async move {
            let budget = Arc::new(Semaphore::new(MAX_RELAYS));
            let mut previous_denial = None;
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                        ) =>
                    {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        continue;
                    }
                    Err(_) => break,
                };
                let token = AuditToken::read(stream.as_raw_fd());
                let Some(_peer) =
                    token.filter(|t| identity.get().is_some_and(|owner| owner.permits(*t)))
                else {
                    drop(stream);
                    // Record the first refusal for a PID in each second, not a row per retry.
                    let event = (crate::store::now(), token.map(AuditToken::pid));
                    if previous_denial != Some(event) {
                        if denied.send(event).await.is_err() {
                            break;
                        }
                        previous_denial = Some(event);
                    }
                    continue;
                };
                #[cfg(test)]
                observed.store(_peer.pid(), std::sync::atomic::Ordering::Relaxed);
                let mut generation = routes.clone();
                let route = generation.borrow_and_update().clone();
                if matches!(route, Route::Closed | Route::Blocked(_)) {
                    continue;
                }
                let Ok(permit) = budget.clone().try_acquire_owned() else {
                    continue;
                };
                tokio::spawn(async move {
                    let _permit = permit;
                    tokio::select! {biased;
                        _ = generation.changed() => {},
                        _ = forward(stream, route) => {},
                    }
                });
            }
            monitor.send_replace(Route::Blocked(Fault::ListenerFailed));
            let _ = wake.send(());
        });
        Ok(Self {
            _directory: directory,
            path,
            owner,
            state,
            task,
            #[cfg(test)]
            last_peer,
        })
    }
    pub fn attach(&self, pid: u32) -> Result<()> {
        let owner = Owner::new(pid).context("无法固定 Firefox 进程身份")?;
        ensure!(self.owner.set(owner).is_ok(), "入口已绑定进程");
        Ok(())
    }
    pub fn local(&self, host: Option<String>) -> mpsc::Receiver<LocalRequest> {
        let (requests, rx) = mpsc::sync_channel(32);
        self.replace(Route::Local { host, requests });
        rx
    }
    // A failed listener cannot be reused, even after a new successful exit check.
    fn replace(&self, next: Route) -> bool {
        self.state.send_if_modified(|current| {
            if matches!(current, Route::Blocked(Fault::ListenerFailed)) {
                return false;
            }
            *current = next;
            true
        })
    }
    pub fn close(&self) {
        self.replace(Route::Closed);
    }
    pub fn fault(&self) -> Option<Fault> {
        match &*self.state.borrow() {
            Route::Blocked(reason) => Some(*reason),
            _ => None,
        }
    }
    pub fn open_verified(
        &self,
        target: Inbound,
        expected: IpAddr,
        pin: Option<IpAddr>,
        probe: runtime::ExitProbe,
        mut exited: watch::Receiver<bool>,
        wake: mpsc::Sender<()>,
        period: Duration,
    ) -> Result<()> {
        ensure!(!*exited.borrow(), "代理内核已退出");
        let target = Arc::new(target);
        ensure!(
            self.replace(Route::Open(target.clone())),
            Fault::ListenerFailed.message()
        );
        let state = self.state.clone();
        let mut replaced = state.subscribe();
        crate::proxy::NET.spawn(async move {
            let probes = async {
                loop {
                    // Reserve the last ten seconds of each period for the two echo services.
                    let deadline = tokio::time::Instant::now() + period;
                    tokio::time::sleep_until(deadline - (period / 2).min(Duration::from_secs(10)))
                        .await;
                    match tokio::time::timeout_at(deadline, probe.check()).await {
                        Ok(Ok((ip, _))) if ip == expected && pin.is_none_or(|p| p == ip) => {}
                        Ok(Ok(_)) => return Fault::ExitChanged,
                        _ => return Fault::ProbeFailed,
                    }
                }
            };
            let death = async {
                if !*exited.borrow_and_update() {
                    let _ = exited.changed().await;
                }
            };
            let reason = tokio::select! {biased;
                _=replaced.changed()=>return,
                _=death=>Fault::CoreExited,
                reason=probes=>reason,
            };
            if state.send_if_modified(|route| {
                if matches!(route,Route::Open(current) if Arc::ptr_eq(current,&target)) {
                    *route = Route::Blocked(reason);
                    true
                } else {
                    false
                }
            }) {
                let _ = wake.send(());
            }
        });
        Ok(())
    }
    pub fn verify_exit(&self, probe: &runtime::ExitProbe, expected: IpAddr) -> Result<()> {
        self.close();
        let actual = crate::proxy::NET.block_on(probe.check())?.0;
        ensure!(actual == expected, "Firefox 代理入口出口不一致");
        Ok(())
    }
}
impl Drop for Gate {
    fn drop(&mut self) {
        self.close();
        self.task.abort();
    }
}

struct Destination {
    host: String,
    port: u16,
    request: Vec<u8>,
}
async fn negotiate(front: &mut UnixStream) -> Result<Destination> {
    ensure!(front.read_u8().await? == 5);
    let mut methods = vec![0; front.read_u8().await? as usize];
    front.read_exact(&mut methods).await?;
    ensure!(methods.contains(&0));
    front.write_all(&[5, 0]).await?;
    let mut head = [0; 4];
    front.read_exact(&mut head).await?;
    ensure!(head[..3] == [5, 1, 0], "仅支持 SOCKS5 CONNECT");
    let mut request = head.to_vec();
    let length = match head[3] {
        1 => 4,
        4 => 16,
        3 => {
            let n = front.read_u8().await?;
            ensure!(n > 0);
            request.push(n);
            n as usize
        }
        _ => anyhow::bail!("SOCKS 地址类型无效"),
    };
    let mut address = vec![0; length];
    front.read_exact(&mut address).await?;
    let port = front.read_u16().await?;
    request.extend(&address);
    request.extend(port.to_be_bytes());
    let host = match head[3] {
        1 => Ipv4Addr::from(<[u8; 4]>::try_from(address).unwrap()).to_string(),
        4 => format!(
            "[{}]",
            Ipv6Addr::from(<[u8; 16]>::try_from(address).unwrap())
        ),
        _ => String::from_utf8(address)?,
    };
    Ok(Destination {
        host,
        port,
        request,
    })
}

async fn forward(mut front: UnixStream, route: Route) -> Result<()> {
    let dest = tokio::time::timeout(Duration::from_secs(5), negotiate(&mut front)).await??;
    match route {
        Route::Local { host, requests } => {
            ensure!(host.is_none_or(|expected| dest.host == expected && dest.port == 80));
            let authority = if dest.port == 80 {
                dest.host
            } else {
                format!("{}:{}", dest.host, dest.port)
            };
            let (local, handler) = LocalStream::pair()?;
            local.set_nonblocking(true)?;
            let mut local = UnixStream::from_std(local)?;
            requests
                .try_send(LocalRequest {
                    stream: handler,
                    authority,
                })
                .map_err(|_| io::Error::from(io::ErrorKind::ConnectionRefused))?;
            front.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await?;
            tokio::io::copy_bidirectional(&mut front, &mut local).await?;
        }
        Route::Open(target) => {
            let mut upstream = tokio::time::timeout(Duration::from_secs(5), async {
                let mut upstream = TcpStream::connect(("127.0.0.1", target.port)).await?;
                upstream.write_all(&[5, 1, 2]).await?;
                let mut reply = [0; 2];
                upstream.read_exact(&mut reply).await?;
                ensure!(reply == [5, 2], "Mihomo 未要求认证");
                upstream.write_all(&target.socks_auth()).await?;
                upstream.read_exact(&mut reply).await?;
                ensure!(reply == [1, 0], "Mihomo 入站认证失败");
                upstream.write_all(&dest.request).await?;
                Ok::<_, anyhow::Error>(upstream)
            })
            .await??;
            tokio::io::copy_bidirectional(&mut front, &mut upstream).await?;
        }
        Route::Closed | Route::Blocked(_) => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::mpsc::sync_channel,
    };

    #[test]
    fn socket_path_reserves_space_for_nul() {
        assert!(socket_path(Path::new(&"x".repeat(92))).is_ok());
        assert!(socket_path(Path::new(&"x".repeat(93))).is_err());
        assert!(socket_path(Path::new(&"界".repeat(32))).is_err());
    }
    #[test]
    fn browser_stays_offline_during_exit_check() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::open(root.path().to_owned())?;
        store.setting_set("echo", "http://localhost/echo")?;
        store.setting_set("fallback", "")?;
        let gate = Gate::new(&store, "test", mpsc::channel().0)?;
        gate.attach(std::process::id())?;
        let socket = gate.path.clone();
        let _old_route = gate.local(Some("local-check.invalid".into()));
        let server = TcpListener::bind(("127.0.0.1", 0))?;
        let inbound = Inbound::new(server.local_addr()?.port());
        let (started, wait_for_check) = sync_channel(1);
        let (finish, wait_for_denial) = sync_channel(1);
        let echo = thread::spawn(move || -> Result<()> {
            let (mut stream, _) = server.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut reader = BufReader::new(&stream);
            let mut authenticated = false;
            loop {
                let mut line = String::new();
                ensure!(reader.read_line(&mut line)? > 0);
                if line == "\r\n" {
                    break;
                }
                authenticated |= line
                    .to_ascii_lowercase()
                    .starts_with("proxy-authorization: basic ");
            }
            ensure!(authenticated);
            started.send(())?;
            wait_for_denial.recv_timeout(Duration::from_secs(5))?;
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n9.9.9.9")?;
            Ok(())
        });
        let probe = runtime::ExitProbe::new(&store, inbound.proxy()?)?;
        let check = thread::spawn(move || {
            let result = gate.verify_exit(&probe, "8.8.8.8".parse().unwrap());
            (gate, result)
        });
        let denied = || -> Result<()> {
            let mut front = LocalStream::connect(&socket)?;
            front.set_read_timeout(Some(Duration::from_secs(2)))?;
            let attempt = front
                .write_all(&[5, 1, 0])
                .and_then(|_| front.read(&mut [0; 2]));
            ensure!(
                matches!(attempt, Ok(0))
                    || attempt.is_err_and(|e| matches!(
                        e.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                    ))
            );
            Ok(())
        };
        wait_for_check.recv_timeout(Duration::from_secs(5))?;
        denied()?;
        finish.send(())?;
        echo.join().unwrap()?;
        let (_gate, result) = check.join().unwrap();
        ensure!(result.unwrap_err().to_string().contains("出口不一致"));
        denied()
    }
}
