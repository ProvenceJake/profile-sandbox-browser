use crate::{
    proxy::Gate,
    store::{atomic, Environment, Profile},
    supervisor,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub struct Browser {
    pub child: Child,
    guard: Option<Child>,
    profile: PathBuf,
    pub env: Environment,
}

fn preferences(dir: &Path, p: &Profile, port: u16) -> Result<()> {
    fs::create_dir_all(dir)?;
    if let Ok(file) = fs::File::open(dir.join(".parentlock")) {
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK;
        lock.l_whence = libc::SEEK_SET as i16;
        ensure!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) } != -1
                && lock.l_type == libc::F_UNLCK,
            "此 Firefox 配置正在使用"
        );
    }
    let mut langs = vec![p.env.locale.as_str()];
    if let Some((base, _)) = p.env.locale.split_once('-') {
        langs.push(base);
    }
    let geo = json!({"location":{"lat":p.env.lat,"lng":p.env.lng},"accuracy":100.0});
    let settings = json!({
        "network.proxy.type":1,"network.proxy.http":"127.0.0.1","network.proxy.http_port":port,
        "network.proxy.ssl":"127.0.0.1","network.proxy.ssl_port":port,
        "network.proxy.socks":"127.0.0.1","network.proxy.socks_port":port,
        "network.proxy.socks_version":5,"network.proxy.socks_remote_dns":true,"network.proxy.socks5_remote_dns":true,
        "network.proxy.no_proxies_on":"","network.proxy.allow_hijacking_localhost":true,
        "network.proxy.failover_direct":false,"network.proxy.allow_bypass":false,
        "network.trr.mode":5,"network.dns.disablePrefetch":true,"network.dns.disablePrefetchFromHTTPS":true,
        "network.prefetch-next":false,"network.predictor.enabled":false,"network.http.http3.enable":false,
        "network.captive-portal-service.enabled":false,"network.connectivity-service.enabled":false,
        "media.peerconnection.enabled":false,"browser.startup.homepage":"about:blank",
        "browser.startup.page":0,"browser.shell.checkDefaultBrowser":false,
        "intl.accept_languages":langs.join(","),"intl.locale.requested":p.env.locale,
        "intl.regional_prefs.use_os_locales":false,
        "geo.provider.use_corelocation":false,"geo.provider.network.url":format!("data:application/json,{geo}"),
        "browser.cache.disk.smart_size.enabled":false,"browser.cache.disk.capacity":512000
    });
    let mut js = String::new();
    for (key, value) in settings.as_object().unwrap() {
        js.push_str(&format!(
            "user_pref({}, {});\n",
            serde_json::to_string(key)?,
            value
        ));
    }
    atomic(&dir.join("user.js"), js.as_bytes())
}

fn spawn(exe: &Path, dir: &Path, env: &Environment, url: &str) -> Result<Child> {
    let mut command = Command::new(exe);
    command
        .env("TZ", &env.zone)
        .env("MOZ_DISABLE_NONLOCAL_CONNECTIONS", "1")
        .args(["-no-remote", "-profile"])
        .arg(dir);
    #[cfg(test)]
    command.arg("-headless");
    command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Firefox 启动失败")
}

impl Browser {
    pub fn launch(
        exe: &Path,
        dir: &Path,
        p: &Profile,
        gate: &Gate,
        guard_exe: &Path,
    ) -> Result<Self> {
        preferences(dir, p, gate.port)?;
        // Until Firefox reports its own page and worker settings, its proxy only serves
        // this one-time local start page. No external traffic can leave through this gate.
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        gate.set(Some(listener.local_addr()?.port()));
        let url = format!("http://{}.harbor.invalid/", uuid::Uuid::new_v4());
        let child = spawn(exe, dir, &p.env, &url)?;
        let mut browser = Self {
            child,
            guard: None,
            profile: dir.into(),
            env: p.env.clone(),
        };
        browser.guard = Some(supervisor::guard(guard_exe, browser.child.id())?);
        browser.await_start(listener, &url, p)?;
        Ok(browser)
    }

    fn await_start(&mut self, listener: TcpListener, url: &str, p: &Profile) -> Result<()> {
        let label = p
            .name
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let script = format!(
            r#"<script>
            (async()=>{{
              try {{
                const rows=await {};
                const expectedZone=new Intl.DateTimeFormat("en", {{timeZone:{}}}).resolvedOptions().timeZone;
                for (const row of rows) row.expectedZone=expectedZone;
                await fetch("report?rows="+encodeURIComponent(JSON.stringify(rows)),{{cache:"no-store"}});
              }} catch {{ document.getElementById("region").textContent="环境校验失败"; }}
            }})();
            </script>"#,
            include_str!("environment-check.js")
                .trim()
                .trim_end_matches(';'),
            serde_json::to_string(&p.env.zone)?.replace('<', r"\u003c")
        );
        let body = include_str!("ready.html")
            .replace("PROFILE_LABEL", &label)
            .replace("</html>", &(script + "</html>"));
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            ensure!(self.child.try_wait()?.is_none(), "Firefox 已提前退出");
            let (mut conn, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(15));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            conn.set_read_timeout(Some(Duration::from_millis(350)))?;
            conn.set_write_timeout(Some(Duration::from_millis(500)))?;
            let mut reader = BufReader::new((&conn).take(16384));
            let mut first = String::new();
            if reader.read_line(&mut first).is_err() {
                continue;
            }
            let mut fields = first.split_whitespace();
            let method = fields.next();
            let target = fields.next().unwrap_or("");
            if method != Some("GET") || !target.starts_with(url) {
                let _ = respond(&mut conn, "404 Not Found", "");
                continue;
            }
            let mut language = String::new();
            for line in reader.lines().map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("Accept-Language") {
                        language = v.trim().to_owned();
                    }
                }
            }
            if target == url {
                respond(&mut conn, "200 OK", &body)?;
                continue;
            }
            if let Some(data) = target.strip_prefix(&format!("{url}report?")) {
                let rows = url::form_urlencoded::parse(data.as_bytes())
                    .find(|(k, _)| k == "rows")
                    .context("环境自检结果缺失")?
                    .1;
                let rows: Vec<Value> = serde_json::from_str(&rows)?;
                ensure!(
                    rows.len() == 2
                        && language
                            .split([',', ';'])
                            .next()
                            .is_some_and(|v| v.eq_ignore_ascii_case(&p.env.locale)),
                    "Firefox 请求语言与配置不一致"
                );
                for row in rows {
                    ensure!(
                        row["zone"].is_string() && row["zone"] == row["expectedZone"],
                        "Firefox 时区与配置不一致（{}）",
                        row["zone"]
                    );
                    for field in ["language", "dateLocale", "numberLocale"] {
                        ensure!(
                            row[field]
                                .as_str()
                                .is_some_and(|v| v.eq_ignore_ascii_case(&p.env.locale)),
                            "Firefox 的 {field} 与配置不一致（{}）",
                            row[field]
                        );
                    }
                }
                respond(&mut conn, "200 OK", "")?;
                return Ok(());
            }
            let _ = respond(&mut conn, "404 Not Found", "");
        }
        bail!("Firefox 未在代理入口完成启动页自检")
    }

    pub fn tabs(&self) -> Option<usize> {
        let file =
            fs::File::open(self.profile.join("sessionstore-backups/recovery.jsonlz4")).ok()?;
        let mut data = Vec::new();
        file.take(16 * 1024 * 1024).read_to_end(&mut data).ok()?;
        let block = data.strip_prefix(b"mozLz40\0")?;
        let size = u32::from_le_bytes(block.get(..4)?.try_into().ok()?) as usize;
        if size > 32 * 1024 * 1024 {
            return None;
        }
        let bytes = lz4_flex::block::decompress(block.get(4..)?, size).ok()?;
        let json: Value = serde_json::from_slice(&bytes).ok()?;
        json["windows"]
            .as_array()?
            .iter()
            .map(|w| w["tabs"].as_array().map(Vec::len))
            .sum()
    }
}

fn respond(s: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    write!(s,"HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len())
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(mut guard) = self.guard.take() {
            drop(guard.stdin.take());
            let _ = guard.wait();
        }
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{runtime, store::Store};

    #[test]
    #[ignore = "requires Firefox and the packaged process guard; run tests/desktop.mjs"]
    fn desktop_flow_firefox_disconnect() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path().join("store"))?;
        let profile = Profile {
            id: crate::store::id(),
            name: "Network check".into(),
            env: Environment::default(),
            auto: false,
            node: String::new(),
            ip: String::new(),
            country: String::new(),
            expected_ip: None,
            version: String::new(),
            error: String::new(),
            used: 0,
        };
        let ipv4 = TcpListener::bind(("127.0.0.1", 0))?;
        let ipv6 = TcpListener::bind(("::1", 0))?;
        for origin in [&ipv4, &ipv6] {
            TcpStream::connect(origin.local_addr()?)?;
            drop(origin.accept()?);
            origin.set_nonblocking(true)?;
        }
        let proxy = TcpListener::bind(("127.0.0.1", 0))?;
        proxy.set_nonblocking(true)?;
        let gate = Gate::new()?;
        let proxy_port = proxy.local_addr()?.port();
        gate.set(Some(proxy_port));
        let dir = directory.path().join("firefox");
        preferences(&dir, &profile, gate.port)?;
        let browser_url = format!("http://localhost:{}/", ipv4.local_addr()?.port());
        let binary = runtime::firefox(&store);
        let child = spawn(&binary, &dir, &profile.env, &browser_url)?;
        let mut browser = Browser {
            child,
            guard: None,
            profile: dir,
            env: profile.env,
        };
        let guard = PathBuf::from(std::env::var("HARBOR_TEST_ENGINE")?)
            .with_file_name("profile-harbor-guard");
        browser.guard = Some(supervisor::guard(&guard, browser.child.id())?);
        let body = format!(
            r#"<!doctype html><script>
          (async()=>{{
            document.cookie="session=local; SameSite=Lax";
            await fetch("/armed");
            await new Promise(r=>setTimeout(r,350));
            const blocked=await Promise.all(["http://127.0.0.1:{}","http://[::1]:{}"].map(async host=>{{
              try {{await fetch(host+"/direct",{{mode:"no-cors",signal:AbortSignal.timeout(2000)}});return false;}}
              catch {{return true;}}
            }}));
            for(let retry=0;retry<80;retry++) {{
              try {{await fetch("/result?blocked="+blocked.every(Boolean)+"&cookie="+(document.cookie==="session=local"));break;}}
              catch {{await new Promise(r=>setTimeout(r,150));}}
            }}
          }})()
        </script>"#,
            ipv4.local_addr()?.port(),
            ipv6.local_addr()?.port()
        );
        let deadline = Instant::now() + Duration::from_secs(25);
        let mut interrupted = false;
        while Instant::now() < deadline {
            ensure!(browser.child.try_wait()?.is_none(), "test browser exited");
            let (mut conn, _) = match proxy.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            conn.set_read_timeout(Some(Duration::from_secs(1)))?;
            let mut line = String::new();
            if BufReader::new((&conn).take(8192))
                .read_line(&mut line)
                .is_err()
            {
                continue;
            }
            let url = line.split_whitespace().nth(1).unwrap_or("");
            if url == browser_url {
                respond(&mut conn, "200 OK", &body)?;
            } else if url == format!("{browser_url}armed") {
                respond(&mut conn, "200 OK", "")?;
                drop(conn);
                thread::sleep(Duration::from_millis(100));
                gate.set(None);
                thread::sleep(Duration::from_secs(4));
                for origin in [&ipv4, &ipv6] {
                    ensure!(
                        matches!(origin.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),
                        "Firefox contacted a direct origin during the outage"
                    );
                }
                interrupted = true;
                gate.set(Some(proxy_port));
            } else if url.starts_with(&format!("{browser_url}result?")) {
                ensure!(
                    interrupted && url.ends_with("blocked=true&cookie=true"),
                    "Unexpected Firefox result: {url}"
                );
                respond(&mut conn, "200 OK", "")?;
                return Ok(());
            } else {
                let _ = respond(&mut conn, "404 Not Found", "");
            }
        }
        bail!("no Firefox result after proxy recovery")
    }
}
