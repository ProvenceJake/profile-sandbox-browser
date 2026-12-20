use crate::{
    gate::{Gate, LocalRequest},
    store::{atomic, private_directory, Environment, Profile},
    supervisor,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{de::IgnoredAny, Deserialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

pub struct Browser {
    pub child: Child,
    guard: Option<Child>,
    tab_cache: TabCount,
    pub env: Environment,
}

fn profile_languages(locale: &str) -> Vec<&str> {
    let mut languages = vec![locale];
    if let Some((base, _)) = locale.split_once('-') {
        languages.push(base);
    }
    languages
}

fn check_request_languages(mut reader: impl BufRead, expected: &[&str]) -> Result<()> {
    let mut index = 0;
    let mut previous_quality = 1000;
    let mut line = String::new();
    loop {
        line.clear();
        ensure!(
            reader.read_line(&mut line)? > 0 && line.ends_with('\n'),
            "Firefox 请求头不完整"
        );
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            break;
        }
        let (key, value) = header.split_once(':').context("Firefox 请求头格式错误")?;
        if !key.eq_ignore_ascii_case("Accept-Language") {
            continue;
        }
        for entry in value.split(',') {
            let mut parts = entry.split(';');
            let tag = parts.next().unwrap_or("").trim();
            ensure!(
                expected
                    .get(index)
                    .is_some_and(|v| tag.eq_ignore_ascii_case(v)),
                "Firefox 请求语言列表与配置不一致"
            );
            let quality = match parts.next() {
                None => 1000,
                Some(parameter) => {
                    let (key, value) = parameter
                        .trim()
                        .split_once('=')
                        .context("Firefox 语言权重格式错误")?;
                    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
                    ensure!(
                        key.eq_ignore_ascii_case("q")
                            && matches!(whole, "0" | "1")
                            && fraction.len() <= 3
                            && fraction.bytes().all(|b| b.is_ascii_digit())
                            && parts.next().is_none(),
                        "Firefox 语言权重格式错误"
                    );
                    let decimals =
                        fraction.parse::<u16>().unwrap_or(0) * 10u16.pow(3 - fraction.len() as u32);
                    if whole == "1" {
                        1000 + decimals
                    } else {
                        decimals
                    }
                }
            };
            ensure!(
                quality > 0 && quality <= previous_quality,
                "Firefox 请求语言优先级与配置不一致"
            );
            previous_quality = quality;
            index += 1;
        }
    }
    ensure!(index == expected.len(), "Firefox 请求语言列表与配置不一致");
    Ok(())
}

fn check_environments(rows: &[Value], expected: &[&str]) -> Result<()> {
    ensure!(rows.len() == 2, "Firefox 页面或 Worker 自检结果缺失");
    ensure!(
        rows[0]["webRTC"].as_bool() == Some(false),
        "Firefox 未确认 WebRTC 已关闭，已阻止出网"
    );
    for (context, row) in ["页面", "Worker"].into_iter().zip(rows) {
        let languages = row["languages"]
            .as_array()
            .context(format!("Firefox {context}语言列表缺失"))?;
        ensure!(
            languages.len() == expected.len()
                && languages
                    .iter()
                    .zip(expected)
                    .all(|(v, tag)| v.as_str().is_some_and(|v| v.eq_ignore_ascii_case(tag))),
            "Firefox {context}语言列表与配置不一致"
        );
        ensure!(
            row["zone"].is_string() && row["zone"] == row["expectedZone"],
            "Firefox {context}时区与配置不一致（{}）",
            row["zone"]
        );
        for field in ["language", "dateLocale", "numberLocale"] {
            ensure!(
                row[field]
                    .as_str()
                    .is_some_and(|v| v.eq_ignore_ascii_case(expected[0])),
                "Firefox {context}的 {field} 与配置不一致（{}）",
                row[field]
            );
        }
    }
    Ok(())
}

// The automatic catalog uses Firefox's language-only names (e.g. ms)
// solely where the language's likely territory equals the exit country.
// Manual regional tags still have to match verbatim in check_environments.
fn check_inferred_region(rows: &[Value], country: &str) -> Result<()> {
    ensure!(
        rows.len() == 2 && country.len() == 2 && rows.iter().all(|row| row["region"] == country),
        "Firefox 页面或 Worker 的语言默认地区与出口国家不一致，已阻止出网"
    );
    Ok(())
}

pub(crate) fn prepare_directory(dir: &Path) -> Result<()> {
    private_directory(dir.parent().context("配置目录缺失")?)?;
    private_directory(dir)?;
    let file = match fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(".parentlock"))
    {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result.context("无法读取 Firefox 配置锁")?,
    };
    ensure!(file.metadata()?.is_file(), "Firefox 配置锁类型无效");
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK;
    lock.l_whence = libc::SEEK_SET as i16;
    ensure!(
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) } != -1
            && lock.l_type == libc::F_UNLCK,
        "此 Firefox 配置正在使用"
    );
    Ok(())
}

fn preferences(dir: &Path, p: &Profile, socket: &Path) -> Result<()> {
    prepare_directory(dir)?;
    let geo = json!({"location":{"lat":p.env.lat,"lng":p.env.lng},"accuracy":100.0});
    let settings = json!({
        "network.proxy.type":1,"network.proxy.http":"","network.proxy.http_port":0,"network.proxy.share_proxy_settings":false,
        "network.proxy.ssl":"","network.proxy.ssl_port":0,
        "network.proxy.socks":url::Url::from_file_path(socket).map_err(|_| anyhow::anyhow!("Unix 入口路径无效"))?.as_str(),"network.proxy.socks_port":1,
        "network.proxy.socks_version":5,"network.proxy.socks_remote_dns":true,"network.proxy.socks5_remote_dns":true,
        "network.proxy.no_proxies_on":"","network.proxy.allow_hijacking_localhost":true,
        "network.proxy.failover_direct":false,"network.proxy.allow_bypass":false,
        "network.trr.mode":5,"network.dns.disablePrefetch":true,"network.dns.disablePrefetchFromHTTPS":true,
        "network.prefetch-next":false,"network.predictor.enabled":false,"network.http.http3.enable":false,
        "network.http.speculative-parallel-limit":0,
        "browser.urlbar.speculativeConnect.enabled":false,
        "browser.places.speculativeConnect.enabled":false,
        "datareporting.healthreport.uploadEnabled":false,
        "datareporting.policy.dataSubmissionEnabled":false,
        "network.captive-portal-service.enabled":false,"network.connectivity-service.enabled":false,
        "media.peerconnection.enabled":false,"browser.startup.homepage":"about:blank",
        "browser.startup.page":0,"browser.shell.checkDefaultBrowser":false,
        "intl.accept_languages":profile_languages(&p.env.locale).join(","),"intl.locale.requested":p.env.locale,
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

fn spawn(exe: &Path, dir: &Path, env: &Environment, url: &str, headless: bool) -> Result<Child> {
    let mut command = Command::new(exe);
    command
        .env("TZ", &env.zone)
        .env("MOZ_DISABLE_NONLOCAL_CONNECTIONS", "1")
        .args(["-no-remote", "-profile"])
        .arg(dir);
    if headless || cfg!(test) {
        command.arg("-headless");
    }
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
        headless: bool,
    ) -> Result<Self> {
        preferences(dir, p, &gate.path)?;
        let host = format!("{}.harbor-probe.invalid", uuid::Uuid::new_v4());
        let url = format!("http://{host}/");
        let listener = gate.local(Some(host.clone()));
        let child = spawn(exe, dir, &p.env, &url, headless)?;
        let mut browser = Self {
            child,
            guard: None,
            tab_cache: TabCount::new(dir),
            env: p.env.clone(),
        };
        gate.attach(browser.child.id())?;
        browser.guard = Some(supervisor::guard(
            guard_exe,
            browser.child.id(),
            Some(&gate.path),
        )?);
        browser.await_start(listener, &host, p)?;
        Ok(browser)
    }

    fn await_start(
        &mut self,
        listener: Receiver<LocalRequest>,
        host: &str,
        p: &Profile,
    ) -> Result<()> {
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
        #[cfg(test)]
        let body = if std::env::var_os("HARBOR_BASELINE_DIR").is_some() {
            // A distinct per-launch beacon. Only the external fixture can acknowledge it.
            let proof = serde_json::to_string(&p.id)?;
            let script =
                include_str!("../../tests/fixtures/session-probe.js").replace("PROFILE_ID", &proof);
            format!("{body}<script>{script}</script>")
        } else {
            body
        };
        let expected = profile_languages(&p.env.locale);
        let mut served_page = false;
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            ensure!(self.child.try_wait()?.is_none(), "Firefox 已提前退出");
            let LocalRequest {
                stream: mut conn,
                authority,
            } = match listener.recv_timeout(Duration::from_millis(250)) {
                Ok(request) => request,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(e) => return Err(e.into()),
            };
            ensure!(authority == host, "自检主机与配置入口不符");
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
            if method != Some("GET") || !target.starts_with('/') {
                let _ = respond(&mut conn, "404 Not Found", "");
                continue;
            }
            if target == "/" {
                check_request_languages(reader, &expected)?;
                respond(&mut conn, "200 OK", &body)?;
                served_page = true;
                continue;
            }
            if let Some(data) = target.strip_prefix("/report?") {
                ensure!(served_page, "Firefox 尚未完成启动页请求校验");
                check_request_languages(reader, &expected)?;
                let rows = url::form_urlencoded::parse(data.as_bytes())
                    .find(|(k, _)| k == "rows")
                    .context("环境自检结果缺失")?
                    .1;
                let rows: Vec<Value> = serde_json::from_str(&rows)?;
                check_environments(&rows, &expected)?;
                if p.auto && !p.env.locale.contains('-') {
                    check_inferred_region(&rows, &p.country)?;
                }
                respond(&mut conn, "200 OK", "")?;
                return Ok(());
            }
            let _ = respond(&mut conn, "404 Not Found", "");
        }
        bail!("Firefox 未在代理入口完成启动页自检")
    }

    pub fn tabs(&mut self) -> Option<usize> {
        self.tab_cache.read()
    }
}

struct TabCount {
    file: PathBuf,
    // Cache invalid snapshots as well. Only a new revision warrants another decode.
    saved: Option<(fs::Metadata, Option<usize>)>,
}

impl TabCount {
    fn new(profile: &Path) -> Self {
        Self {
            file: profile.join("sessionstore-backups/recovery.jsonlz4"),
            saved: None,
        }
    }

    fn same_revision(a: &fs::Metadata, b: &fs::Metadata) -> bool {
        a.dev() == b.dev()
            && a.ino() == b.ino()
            && a.len() == b.len()
            && a.mtime() == b.mtime()
            && a.mtime_nsec() == b.mtime_nsec()
            && a.ctime() == b.ctime()
            && a.ctime_nsec() == b.ctime_nsec()
    }

    fn read(&mut self) -> Option<usize> {
        let revision = fs::symlink_metadata(&self.file).ok()?;
        if !revision.is_file() {
            return None;
        }
        if let Some((previous, count)) = &self.saved {
            if Self::same_revision(&revision, previous) {
                return *count;
            }
        }
        const MAX_COMPRESSED: u64 = 16 * 1024 * 1024;
        if !(12..=MAX_COMPRESSED).contains(&revision.len()) {
            return None;
        }
        let mut file = fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.file)
            .ok()?;
        if !Self::same_revision(&revision, &file.metadata().ok()?) {
            return None;
        }
        let mut data = Vec::with_capacity(revision.len() as usize);
        (&mut file)
            .take(MAX_COMPRESSED + 1)
            .read_to_end(&mut data)
            .ok()?;
        if data.len() as u64 != revision.len()
            || !Self::same_revision(&revision, &file.metadata().ok()?)
        {
            return None;
        }
        let count = Self::decode(&data);
        self.saved = Some((revision, count));
        count
    }

    fn decode(data: &[u8]) -> Option<usize> {
        let block = data.strip_prefix(b"mozLz40\0")?;
        let size = u32::from_le_bytes(block.get(..4)?.try_into().ok()?) as usize;
        if size > 32 * 1024 * 1024 {
            return None;
        }
        let bytes = lz4_flex::block::decompress(block.get(4..)?, size).ok()?;
        if bytes.len() != size {
            return None;
        }
        #[derive(Deserialize)]
        struct Session {
            windows: Vec<Window>,
        }
        #[derive(Deserialize)]
        struct Window {
            tabs: Vec<IgnoredAny>,
        }
        let session: Session = serde_json::from_slice(&bytes).ok()?;
        Some(session.windows.iter().map(|window| window.tabs.len()).sum())
    }
}

fn respond(s: &mut impl Write, status: &str, body: &str) -> std::io::Result<()> {
    write!(s,"HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len())
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(guard) = self.guard.take() {
            supervisor::stop_guard(guard);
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
    use std::{
        net::{TcpListener, TcpStream},
        thread,
    };

    fn write_session(path: &Path, windows: Value) -> Result<()> {
        let mut data = b"mozLz40\0".to_vec();
        data.extend(lz4_flex::compress_prepend_size(&serde_json::to_vec(
            &json!({"windows":windows}),
        )?));
        atomic(path, &data)
    }

    #[test]
    fn managed_directory_rejects_redirected_profile_and_lock() -> Result<()> {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let profile = root.path().join("profile");
        let firefox = profile.join("firefox");
        symlink(other.path(), &profile)?;
        assert!(prepare_directory(&firefox).is_err());
        assert!(!other.path().join("firefox").exists());
        fs::remove_file(&profile)?;
        prepare_directory(&firefox)?;
        assert_eq!(firefox.metadata()?.mode() & 0o777, 0o700);
        symlink(other.path().join("missing"), firefox.join(".parentlock"))?;
        assert!(prepare_directory(&firefox).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires a read-only snapshot produced by tests/isolation.mjs"]
    fn desktop_flow_upgrade_copy() -> Result<()> {
        let Some(root) = std::env::var_os("HARBOR_MIGRATION_COPY") else {
            ensure!(
                std::env::var_os("HARBOR_BASELINE_DIR").is_none(),
                "真实数据库副本缺失"
            );
            return Ok(());
        };
        let root = PathBuf::from(root);
        let store = Store {
            db: rusqlite::Connection::open_with_flags(
                root.join("harbor.sqlite3"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?,
            root,
        };
        let mut checked = 0;
        let mut tcp_ports = 0;
        for p in store.profiles()? {
            let dir = store.root.join("profiles").join(&p.id).join("firefox");
            let old = match fs::read_to_string(dir.join("user.js")) {
                Ok(prefs) => prefs,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e.into()),
            };
            let old_port = old.lines().find_map(|s| {
                s.strip_prefix("user_pref(\"network.proxy.http_port\", ")?
                    .strip_suffix(");")?
                    .parse::<u16>()
                    .ok()
                    .filter(|port| *port > 0)
            });
            let gate = Gate::new(&store, &p.id, std::sync::mpsc::channel().0)?;
            preferences(&dir, &p, &gate.path)?;
            let prefs = fs::read_to_string(dir.join("user.js"))?;
            ensure!(
                prefs.contains(&format!("file://{}", gate.path.display()))
                    && prefs.contains("user_pref(\"network.proxy.http_port\", 0);")
                    && prefs.contains("user_pref(\"network.proxy.ssl_port\", 0);")
            );
            if let Some(port) = old_port {
                let listeners = Command::new("/usr/sbin/lsof")
                    .args(["-nP", "-a", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
                    .output()?;
                ensure!(
                    listeners.status.code() == Some(1)
                        && listeners.stdout.is_empty()
                        && listeners.stderr.is_empty(),
                    "旧端口仍在监听或 lsof 失败"
                );
                tcp_ports += 1;
            }
            checked += 1;
        }
        ensure!(checked > 0, "数据库副本缺少活动配置");
        crate::baseline_record("migration", &json!({"profiles": checked, "tcp": tcp_ports}))
    }
    #[test]
    fn tab_count_tracks_firefox_recovery_replacements() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut tabs = TabCount::new(dir.path());
        fs::create_dir(dir.path().join("sessionstore-backups"))?;
        assert_eq!(tabs.read(), None);
        write_session(&tabs.file, json!([{"tabs":[{},{}]}, {"tabs":[{}]}]))?;
        assert_eq!(tabs.read(), Some(3));
        assert_eq!(tabs.read(), Some(3));
        write_session(&tabs.file, json!([{"tabs":[{}]}]))?;
        assert_eq!(tabs.read(), Some(1));
        fs::write(&tabs.file, b"incomplete")?;
        assert_eq!(tabs.read(), None);
        write_session(&tabs.file, json!([{"closedTabs":[]}]))?;
        assert_eq!(tabs.read(), None);
        assert!(matches!(tabs.saved, Some((_, None))));
        write_session(&tabs.file, json!([]))?;
        assert_eq!(tabs.read(), Some(0));
        fs::remove_file(&tabs.file)?;
        assert_eq!(tabs.read(), None);
        let other = dir.path().join("outside.jsonlz4");
        write_session(&other, json!([{"tabs":[{}]}]))?;
        std::os::unix::fs::symlink(other, &tabs.file)?;
        assert_eq!(tabs.read(), None);
        Ok(())
    }

    #[test]
    fn startup_request_must_match_the_complete_language_order() {
        let expected = profile_languages("en-US");
        for header in [
            "Accept-Language: EN-us, en;q=0.5\r\n\r\n",
            "accept-language: en-US\r\nAccept-Language: en;q=0.8\r\n\r\n",
        ] {
            assert!(check_request_languages(header.as_bytes(), &expected).is_ok());
        }
        for header in [
            "\r\n",
            "Accept-Language: en-US\r\n\r\n",
            "Accept-Language: en-US,en,zh-CN\r\n\r\n",
            "Accept-Language: en,en-US\r\n\r\n",
            "Accept-Language: en-US,en,en\r\n\r\n",
            "Accept-Language: en-US,en,\r\n\r\n",
            "Accept-Language: en-US;q=0.2,en;q=1\r\n\r\n",
            "Accept-Language: en-US,en;q=0\r\n\r\n",
            "Accept-Language: en-US,en;q=bogus\r\n\r\n",
            "Accept-Language: en-US,en\r\n",
        ] {
            assert!(
                check_request_languages(header.as_bytes(), &expected).is_err(),
                "{header:?}"
            );
        }
        assert_eq!(profile_languages("de"), vec!["de"]);
        assert_eq!(profile_languages("zh-Hant-TW"), vec!["zh-Hant-TW", "zh"]);
    }

    #[test]
    fn base_locale_must_map_to_the_exit_in_both_contexts() {
        let row = json!({"language":"ms","languages":["ms"],"zone":"Asia/Kuala_Lumpur","expectedZone":"Asia/Kuala_Lumpur","dateLocale":"ms","numberLocale":"ms","webRTC":false,"region":"MY"});
        let mut rows = [row.clone(), row];
        assert!(check_environments(&rows, &["ms"]).is_ok());
        assert!(check_inferred_region(&rows, "MY").is_ok());
        assert!(check_inferred_region(&rows, "BN").is_err());
        rows[1]["region"] = Value::Null;
        assert!(check_inferred_region(&rows, "MY").is_err());
        for row in &mut rows {
            row["language"] = json!("ms-MY");
            row["languages"] = json!(["ms-MY", "ms"]);
        }
        assert!(check_environments(&rows, &["ms-MY", "ms"]).is_err());
    }

    #[test]
    fn startup_requires_matching_page_and_worker_languages() {
        let expected = profile_languages("en-US");
        let valid = json!({"language":"en-US", "languages":["en-US","en"],
            "zone":"UTC", "expectedZone":"UTC","dateLocale":"en-US","numberLocale":"en-US","webRTC":false});
        let rows = [valid.clone(), valid];
        assert!(check_environments(&rows, &expected).is_ok());
        assert!(check_environments(&rows[..1], &expected).is_err());
        for exposed in [Value::Bool(true), Value::Null] {
            let mut changed = rows.clone();
            changed[0]["webRTC"] = exposed;
            assert!(check_environments(&changed, &expected).is_err());
        }
        for index in 0..2 {
            for invalid in [
                Value::Null,
                json!(["en-US"]),
                json!(["en-US", "en", "zh-CN"]),
                json!(["en", "en-US"]),
                json!(["en-US", null]),
            ] {
                let mut changed = rows.clone();
                changed[index]["languages"] = invalid;
                assert!(check_environments(&changed, &expected).is_err());
            }
        }
    }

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
        let gate = Gate::new(&store, &profile.id, std::sync::mpsc::channel().0)?;
        let mut proxy = gate.local(None);
        let dir = directory.path().join("firefox");
        preferences(&dir, &profile, &gate.path)?;
        let browser_url = format!("http://localhost:{}/", ipv4.local_addr()?.port());
        let binary = runtime::firefox(&store)?;
        let child = spawn(&binary, &dir, &profile.env, &browser_url, true)?;
        let mut browser = Browser {
            child,
            guard: None,
            tab_cache: TabCount::new(&dir),
            env: profile.env,
        };
        gate.attach(browser.child.id())?;
        let guard = PathBuf::from(std::env::var("HARBOR_TEST_ENGINE")?)
            .with_file_name("profile-harbor-guard");
        browser.guard = Some(supervisor::guard(
            &guard,
            browser.child.id(),
            Some(&gate.path),
        )?);
        let stun = std::net::UdpSocket::bind(("127.0.0.1", 0))?;
        stun.set_read_timeout(Some(Duration::from_secs(1)))?;
        stun.send_to(b"control", stun.local_addr()?)?;
        let mut packet = [0u8; 512];
        let (size, _) = stun.recv_from(&mut packet)?;
        ensure!(&packet[..size] == b"control", "invalid UDP control");
        stun.set_nonblocking(true)?;
        let dns_host = std::env::var("HARBOR_DNS_HOST")
            .unwrap_or_else(|_| format!("{}.example.com", uuid::Uuid::new_v4()));
        let mdns_host = format!("{}.local", dns_host.split('.').next().unwrap());
        let body = include_str!("../../tests/fixtures/isolation.html")
            .replace("V4_PORT", &ipv4.local_addr()?.port().to_string())
            .replace("V6_PORT", &ipv6.local_addr()?.port().to_string())
            .replace("STUN_PORT", &stun.local_addr()?.port().to_string())
            .replace("MDNS_HOST", &mdns_host)
            .replace("DNS_HOST", &dns_host);
        let mut saw_hostname = false;
        let mut saw_mdns_name = false;
        let mut saw_report = false;
        let deadline = Instant::now() + Duration::from_secs(25);
        let mut interrupted = false;
        while Instant::now() < deadline {
            ensure!(browser.child.try_wait()?.is_none(), "test browser exited");
            let LocalRequest {
                stream: mut conn,
                authority,
            } = match proxy.recv_timeout(Duration::from_millis(30)) {
                Ok(request) => request,
                Err(RecvTimeoutError::Timeout) => continue,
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
            let url = format!(
                "http://{authority}{}",
                line.split_whitespace().nth(1).unwrap_or("")
            );
            if url == browser_url {
                respond(&mut conn, "200 OK", &body)?;
            } else if url == format!("http://{dns_host}/dns-check") {
                saw_hostname = true;
                respond(&mut conn, "200 OK", "")?;
            } else if url == format!("http://{mdns_host}/dns-check") {
                saw_mdns_name = true;
                respond(&mut conn, "200 OK", "")?;
            } else if let Some(query) = url.strip_prefix(&format!("{browser_url}observed?")) {
                let params: std::collections::HashMap<_, _> =
                    url::form_urlencoded::parse(query.as_bytes()).collect();
                let rows: Vec<Value> =
                    serde_json::from_str(params.get("rows").context("missing samples")?)?;
                ensure!(
                    rows.len() == 2
                        && rows.iter().all(|r| r["ua"]
                            .as_str()
                            .is_some_and(|v| v.contains("Macintosh"))
                            && r["platform"].as_str().is_some_and(|v| v.starts_with("Mac"))
                            && r["language"] == browser.env.locale
                            && r["zone"] == browser.env.zone
                            && r["cores"].as_u64().is_some_and(|n| n > 0)
                            && ["fonts", "canvas", "webgl"]
                                .iter()
                                .all(|f| r[*f].is_boolean())),
                    "inconsistent page/worker observation: {rows:?}"
                );
                ensure!(
                    rows[0]["screen"].is_array() && rows[1]["screen"].is_null(),
                    "unexpected screen API visibility"
                );
                crate::baseline_record("observations", &json!(rows))?;
                ensure!(
                    saw_hostname && saw_mdns_name,
                    "proxy did not receive the unresolved hostname"
                );
                crate::baseline_record("proxy-dns", &json!(true))?;
                ensure!(
                    params.get("rtc").is_some_and(|v| v == "undefined")
                        && stun
                            .recv_from(&mut packet)
                            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock),
                    "WebRTC constructor exposed or local STUN receiver contacted"
                );
                crate::baseline_record("rtc", &json!(true))?;
                saw_report = true;
                respond(&mut conn, "200 OK", "")?;
            } else if url.contains("/probe-error?") {
                bail!("Firefox fixture failed: {url}");
            } else if url == format!("{browser_url}armed") {
                respond(&mut conn, "200 OK", "")?;
                drop(conn);
                thread::sleep(Duration::from_millis(100));
                gate.close();
                thread::sleep(Duration::from_secs(4));
                for origin in [&ipv4, &ipv6] {
                    ensure!(
                        matches!(origin.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),
                        "Firefox contacted a direct origin during the outage"
                    );
                }
                interrupted = true;
                proxy = gate.local(None);
            } else if url.starts_with(&format!("{browser_url}result?")) {
                ensure!(
                    interrupted && saw_report && url.ends_with("blocked=true&cookie=true"),
                    "Unexpected Firefox result: {url}"
                );
                respond(&mut conn, "200 OK", "")?;
                crate::baseline_record("disconnect", &json!(true))?;
                return Ok(());
            } else {
                let _ = respond(&mut conn, "404 Not Found", "");
            }
        }
        bail!("no Firefox result after proxy recovery")
    }
}
