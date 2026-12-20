use anyhow::{anyhow, bail, ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions, Permissions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn id() -> String {
    Uuid::new_v4().to_string()
}
pub fn valid_id(s: &str) -> Result<&str> {
    Uuid::parse_str(s)?;
    Ok(s)
}
pub fn name(s: &str) -> Result<String> {
    let value = s.trim();
    ensure!(
        !value.is_empty() && value.chars().count() <= 100 && !value.chars().any(char::is_control),
        "名称应为 1–100 个可显示字符"
    );
    Ok(value.into())
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("缺少数据目录")?)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

// The application umask protects new files. Repair older installations using
// file descriptors so a symlink cannot redirect a permissions change.
pub(crate) fn private_directory(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = dir.metadata()?;
    ensure!(
        metadata.uid() == unsafe { libc::geteuid() },
        "数据目录所有者不匹配"
    );
    if metadata.mode() & 0o7777 != 0o700 {
        dir.set_permissions(Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn private_database_file(path: &Path, create: bool) -> Result<()> {
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if !create && e.kind() == ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1 && metadata.uid() == unsafe { libc::geteuid() },
        "数据库文件类型或所有者不匹配"
    );
    if metadata.mode() & 0o7777 != 0o600 {
        file.set_permissions(Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[derive(Clone, Deserialize, Serialize, Debug, PartialEq)]
pub struct Environment {
    pub zone: String,
    pub locale: String,
    pub lat: f64,
    pub lng: f64,
}
impl Default for Environment {
    fn default() -> Self {
        Self {
            zone: "UTC".into(),
            locale: "en-US".into(),
            lat: 0.,
            lng: 0.,
        }
    }
}
impl Environment {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.zone.starts_with('/')
                && !self.zone.contains("..")
                && !self.zone.is_empty()
                && Path::new("/usr/share/zoneinfo").join(&self.zone).is_file(),
            "无效的 IANA 时区"
        );
        let mut magic = [0; 4];
        fs::File::open(Path::new("/usr/share/zoneinfo").join(&self.zone))?
            .read_exact(&mut magic)?;
        ensure!(&magic == b"TZif", "无效的 IANA 时区");
        ensure!(
            self.locale.len() <= 35
                && self.locale.split('-').all(|s| !s.is_empty()
                    && s.len() <= 8
                    && s.bytes().all(|c| c.is_ascii_alphanumeric())),
            "语言标签无效"
        );
        ensure!(
            (-90.0..=90.).contains(&self.lat) && (-180.0..=180.).contains(&self.lng),
            "坐标超出范围"
        );
        Ok(())
    }
}
#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub node: String,
    pub auto: bool,
    #[serde(default)]
    pub env: Environment,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub country: String,
    #[serde(default, rename = "expectedIp")]
    pub expected_ip: Option<std::net::IpAddr>,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub used: i64,
}
impl Profile {
    fn decode(key: &str, data: &str) -> Result<Self> {
        let profile: Self = serde_json::from_str(data).map_err(|_| anyhow!("配置数据损坏"))?;
        ensure!(profile.id == key, "配置标识不匹配");
        Ok(profile)
    }
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub remote: bool,
    pub updated: i64,
    #[serde(skip_serializing, default)]
    pub secret: String,
}
pub struct Store {
    pub root: PathBuf,
    pub db: Connection,
}
const SERVICE: &str = "dev.provencejake.profileharbor.sources";
const MAX_SUBSCRIPTION_BYTES: usize = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Subscription {
    url: Option<String>,
    proxies: Vec<Value>,
}

pub struct NodeImport {
    title: String,
    remote: bool,
    payload: Vec<u8>,
    summaries: Vec<(String, String, String)>,
}

impl NodeImport {
    pub fn parse(k: &str, title: &str, url: Option<&str>, body: &str) -> Result<Self> {
        let namespace = Uuid::parse_str(k)?;
        let title = name(title)?;
        ensure!(body.len() <= MAX_SUBSCRIPTION_BYTES, "节点数据过大");
        let mut doc: Value = serde_yaml::from_str(body).map_err(|_| anyhow!("YAML 格式无效"))?;
        let raw = if let Some(Value::Array(proxies)) = doc.get_mut("proxies") {
            std::mem::take(proxies)
        } else if doc.is_object() && doc["type"].is_string() {
            vec![doc]
        } else {
            bail!("需要包含 proxies 列表的 Clash YAML 或单个节点")
        };
        ensure!(
            !raw.is_empty() && raw.len() <= 5000,
            "每个来源应有 1–5000 个节点"
        );
        let mut seen = HashSet::with_capacity(raw.len());
        let mut summaries = Vec::with_capacity(raw.len());
        let mut configs = Vec::with_capacity(raw.len());
        for mut node in raw {
            let title = name(node["name"].as_str().context("缺少节点名称")?)?;
            ensure!(seen.insert(title.clone()), "来源内有重名节点");
            let kind = node["type"].as_str().context("缺少节点类型")?.to_owned();
            ensure!(
                matches!(
                    kind.as_str(),
                    "http"
                        | "socks5"
                        | "ss"
                        | "ssr"
                        | "vmess"
                        | "vless"
                        | "trojan"
                        | "hysteria"
                        | "hysteria2"
                        | "tuic"
                        | "anytls"
                        | "snell"
                        | "mieru"
                        | "wireguard"
                ),
                "不支持的节点协议"
            );
            ensure!(
                node["server"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                    && node["port"]
                        .as_u64()
                        .is_some_and(|p| (1..=65535).contains(&p)),
                "节点缺少有效服务器或端口"
            );
            ensure!(
                node.get("dialer-proxy").is_none() && node.get("interface-name").is_none(),
                "不支持引用外部代理或指定网卡的节点"
            );
            let key = Uuid::new_v5(&namespace, title.as_bytes()).to_string();
            node["name"] = json!(key);
            summaries.push((key, title, kind));
            configs.push(node);
        }
        let payload = serde_json::to_vec(&Subscription {
            url: url.map(str::to_owned),
            proxies: configs,
        })?;
        Ok(Self {
            title,
            remote: url.is_some(),
            payload,
            summaries,
        })
    }
}

fn secret_get(key: &str) -> Result<Subscription> {
    let bytes = security_framework::passwords::get_generic_password(SERVICE, key)
        .context("无法读取系统钥匙串中的节点凭据")?;
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("钥匙串中的节点数据损坏"))
}
pub fn checked_url(s: &str) -> Result<url::Url> {
    let u = url::Url::parse(s).map_err(|_| anyhow!("URL 格式无效"))?;
    ensure!(
        u.scheme() == "https"
            || (u.scheme() == "http"
                && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
        "需要 HTTPS URL（本机回环可用 HTTP）"
    );
    Ok(u)
}
pub fn fetch_source(url: &str) -> Result<String> {
    let u = checked_url(url)?;
    let mut client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none());
    if matches!(u.host_str(), Some("127.0.0.1" | "[::1]" | "localhost")) {
        client = client.no_proxy();
    }
    let response = client
        .build()
        .map_err(|_| anyhow!("无法初始化订阅下载"))?
        .get(u)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|err| {
            if let Some(status) = err.status() {
                anyhow!("下载订阅失败（HTTP {}）", status.as_u16())
            } else if err.is_timeout() {
                anyhow!("下载订阅超时")
            } else {
                anyhow!("订阅连接失败，请检查订阅服务和管理器网络")
            }
        })?;
    ensure!(
        response.status().is_success(),
        "订阅服务返回了意外状态（HTTP {}）",
        response.status().as_u16()
    );
    let mut body = String::new();
    response
        .take(MAX_SUBSCRIPTION_BYTES as u64 + 1)
        .read_to_string(&mut body)
        .map_err(|_| anyhow!("读取订阅失败，请检查连接和文本编码"))?;
    ensure!(body.len() <= MAX_SUBSCRIPTION_BYTES, "订阅超过 8 MB");
    Ok(body)
}
// Canonicalize the parent because macOS aliases /var and /tmp. Never
// resolve the database file itself before applying SQLITE_OPEN_NOFOLLOW.
pub fn open_database(root: &Path, access: OpenFlags) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        root.canonicalize()?.join("harbor.sqlite3"),
        access | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

impl Store {
    pub fn open(root: PathBuf) -> Result<Self> {
        private_directory(&root)?;
        for folder in ["profiles", "trash", "runtime", "engine", "children"] {
            private_directory(&root.join(folder))?;
        }
        // A terminated manager can leave its transient, credential-bearing provider behind.
        if let Err(error) = fs::remove_file(root.join("engine/nodes.yaml")) {
            if error.kind() != ErrorKind::NotFound {
                return Err(error).context("无法清理上次运行的临时节点文件");
            }
        }
        // Retire the optional executable cached by 0.10.x without touching profile data.
        let retired = root.join("runtime/obscura-0.2.7");
        if fs::symlink_metadata(&retired).is_ok_and(|entry| entry.is_dir()) {
            let _ = fs::remove_file(retired.join("obscura"));
            let _ = fs::remove_dir(retired);
        }
        let database = root.join("harbor.sqlite3");
        private_database_file(&database, true)?;
        for sidecar in [
            "harbor.sqlite3-shm",
            "harbor.sqlite3-wal",
            "harbor.sqlite3-journal",
        ] {
            private_database_file(&root.join(sidecar), false)?;
        }
        let db = open_database(&root, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
        PRAGMA secure_delete=FAST;
        BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS profiles(id TEXT PRIMARY KEY, data TEXT NOT NULL, deleted INTEGER);
        CREATE TABLE IF NOT EXISTS sources(id TEXT PRIMARY KEY,name TEXT NOT NULL,remote INTEGER NOT NULL,updated INTEGER NOT NULL,secret TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS nodes(id TEXT PRIMARY KEY,source TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,name TEXT NOT NULL,kind TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS nodes_source ON nodes(source);
        CREATE INDEX IF NOT EXISTS nodes_name ON nodes(name);
        CREATE TABLE IF NOT EXISTS launches(id TEXT PRIMARY KEY,profile TEXT NOT NULL,started INTEGER NOT NULL,ready_ms INTEGER,verify_ms INTEGER,ip TEXT,country TEXT,slot INTEGER,end_reason TEXT);
        CREATE TABLE IF NOT EXISTS metrics(launch TEXT NOT NULL,ts INTEGER NOT NULL,memory_mb REAL,cpu REAL,tabs INTEGER);
        CREATE INDEX IF NOT EXISTS metrics_ts ON metrics(ts);
        CREATE INDEX IF NOT EXISTS metrics_launch_ts ON metrics(launch,ts);
        CREATE TABLE IF NOT EXISTS events(ts INTEGER NOT NULL,profile TEXT,detail TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS events_profile ON events(profile);
        CREATE INDEX IF NOT EXISTS events_ts ON events(ts);
        CREATE INDEX IF NOT EXISTS launches_profile ON launches(profile);
        CREATE INDEX IF NOT EXISTS launches_profile_started ON launches(profile,started);
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS obsolete_keys(key TEXT PRIMARY KEY);
        PRAGMA user_version=1;
        COMMIT;")?;
        let s = Self { root, db };
        s.maintenance()?;
        Ok(s)
    }
    pub fn maintenance(&self) -> Result<()> {
        let current = now();
        let cutoff = current - 30 * 86400;
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM metrics WHERE ts<?", [cutoff])?;
        tx.execute("DELETE FROM events WHERE ts<?", [cutoff])?;
        tx.commit()?;

        // Finish reading before moving directories or deleting rows from the same table.
        let deleted = self
            .db
            .prepare("SELECT id,deleted FROM profiles WHERE deleted IS NOT NULL")?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (key, deleted_at) in deleted {
            valid_id(&key)?;
            let old = self.root.join("profiles").join(&key);
            let trash = self.root.join("trash").join(&key);
            if old.exists() && !trash.exists() {
                fs::rename(old, &trash)?;
            }
            if deleted_at < current - 7 * 86400 {
                if trash.exists() {
                    fs::remove_dir_all(trash)?
                }
                self.db.execute("DELETE FROM profiles WHERE id=?", [key])?;
            }
        }
        self.cleanup_keys()
    }

    fn cleanup_keys(&self) -> Result<()> {
        let unused = self
            .db
            .prepare(
                "SELECT key FROM obsolete_keys
                 WHERE NOT EXISTS (SELECT 1 FROM sources WHERE secret=obsolete_keys.key)",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for key in unused {
            let result = security_framework::passwords::delete_generic_password(SERVICE, &key);
            if result.is_ok() || result.err().is_some_and(|e| e.code() == -25300) {
                self.db
                    .execute("DELETE FROM obsolete_keys WHERE key=?", [key])?;
            }
        }
        Ok(())
    }
    pub fn profile(&self, k: &str) -> Result<Profile> {
        valid_id(k)?;
        let data: String = self
            .db
            .query_row(
                "SELECT data FROM profiles WHERE id=? AND deleted IS NULL",
                [k],
                |r| r.get(0),
            )
            .context("找不到 Profile")?;
        Profile::decode(k, &data)
    }
    pub fn save(&self, p: &Profile) -> Result<()> {
        valid_id(&p.id)?;
        self.db.execute(
            "INSERT INTO profiles(id,data) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
            params![p.id, serde_json::to_string(p)?],
        )?;
        Ok(())
    }
    pub fn profiles(&self) -> Result<Vec<Profile>> {
        let mut q = self
            .db
            .prepare_cached("SELECT id,data FROM profiles WHERE deleted IS NULL ORDER BY rowid")?;
        let mut rows = q.query([])?;
        let mut v = vec![];
        while let Some(row) = rows.next()? {
            let key = valid_id(row.get_ref(0)?.as_str()?)?;
            v.push(Profile::decode(key, row.get_ref(1)?.as_str()?)?);
        }
        Ok(v)
    }
    pub fn sources(&self) -> Result<Vec<Source>> {
        let mut q = self
            .db
            .prepare_cached("SELECT id,name,remote,updated,secret FROM sources ORDER BY rowid")?;
        let rows = q.query_map([], |r| {
            Ok(Source {
                id: r.get(0)?,
                name: r.get(1)?,
                remote: r.get(2)?,
                updated: r.get(3)?,
                secret: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn nodes(&self) -> Result<Vec<Value>> {
        let mut q = self
            .db
            .prepare_cached("SELECT id,source,name,kind FROM nodes ORDER BY name")?;
        let rows = q.query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "source": row.get::<_, String>(1)?,
                "name": row.get::<_, String>(2)?,
                "kind": row.get::<_, String>(3)?
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn has_node(&self, k: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT EXISTS(SELECT 1 FROM nodes WHERE id=?)", [k], |r| {
                r.get(0)
            })?)
    }
    pub fn provider(&self) -> Result<Value> {
        let mut nodes = vec![];
        for s in self.sources()? {
            nodes.extend(secret_get(&s.secret)?.proxies);
        }
        let mut provider = serde_json::Map::new();
        provider.insert("proxies".into(), Value::Array(nodes));
        Ok(Value::Object(provider))
    }
    pub fn source_secret(&self, k: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        valid_id(k)?;
        self.db
            .query_row("SELECT secret FROM sources WHERE id=?", [k], |row| {
                row.get(0)
            })
            .optional()
            .context("无法读取订阅版本")
    }
    pub fn refresh_info(&self, k: &str) -> Result<(String, String, String)> {
        valid_id(k)?;
        let (name, secret): (String, String) = self
            .db
            .query_row("SELECT name,secret FROM sources WHERE id=?", [k], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .context("订阅不存在")?;
        let url = secret_get(&secret)?.url.context("此来源为本地导入")?;
        Ok((name, url, secret))
    }
    pub fn import(&mut self, k: &str, import: NodeImport) -> Result<()> {
        let NodeImport {
            title,
            remote,
            payload,
            summaries,
        } = import;
        // Register the new item before the Keychain write. A crash anywhere before
        // the source transaction commits then leaves a durable cleanup record.
        let secret = id();
        self.db
            .execute("INSERT INTO obsolete_keys(key) VALUES(?)", [&secret])?;
        security_framework::passwords::set_generic_password(SERVICE, &secret, &payload)
            .context("凭据写入钥匙串失败")?;
        let result = self.replace_source(k, &title, remote, &secret, summaries);
        self.retry_key_cleanup();
        result
    }

    fn replace_source(
        &mut self,
        k: &str,
        title: &str,
        remote: bool,
        secret: &str,
        summaries: Vec<(String, String, String)>,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO obsolete_keys SELECT secret FROM sources WHERE id=?",
            [k],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO sources VALUES(?,?,?,?,?)",
            params![k, title, remote, now(), secret],
        )?;
        {
            let mut insert = tx.prepare("INSERT INTO nodes VALUES(?,?,?,?)")?;
            for (key, label, kind) in summaries {
                insert.execute(params![key, k, label, kind])?;
            }
        }
        tx.execute("DELETE FROM obsolete_keys WHERE key=?", [secret])?;
        tx.commit()?;
        Ok(())
    }

    // Do not report a failed import after the new source has already committed.
    // Pending cleanup will be attempted again by periodic maintenance.
    fn retry_key_cleanup(&self) {
        if self.cleanup_keys().is_err() {
            eprintln!("节点凭据清理将在下次维护时重试");
        }
    }
    pub fn remove_source(&mut self, k: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO obsolete_keys SELECT secret FROM sources WHERE id=?",
            [k],
        )?;
        tx.execute("DELETE FROM sources WHERE id=?", [k])?;
        tx.commit()?;
        self.retry_key_cleanup();
        Ok(())
    }
    pub fn event(&self, id: &str, text: &str) {
        let _ = self
            .db
            .execute("INSERT INTO events VALUES(?,?,?)", params![now(), id, text]);
    }
    pub fn setting(&self, k: &str, default: &str) -> Result<String> {
        use rusqlite::OptionalExtension;
        self.db
            .query_row("SELECT value FROM settings WHERE key=?", [k], |r| r.get(0))
            .optional()
            .context("无法读取运行设置")
            .map(|value| value.unwrap_or_else(|| default.into()))
    }
    pub fn setting_set(&self, k: &str, v: &str) -> Result<()> {
        self.db
            .execute("INSERT OR REPLACE INTO settings VALUES(?,?)", [k, v])?;
        Ok(())
    }
    pub fn set_echo_urls(&mut self, echo: &str, fallback: &str) -> Result<()> {
        checked_url(echo)?;
        if !fallback.is_empty() {
            checked_url(fallback)?;
        }
        self.db.execute(
            "INSERT INTO settings(key,value) VALUES('echo',?),('fallback',?)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [echo, fallback],
        )?;
        Ok(())
    }
    pub fn history(&self, kind: &str, profile: &str) -> Result<Vec<Value>> {
        let select = match kind {
            "launches" => {
                "SELECT profile,started,ready_ms,verify_ms,ip,country,slot,end_reason FROM launches"
            }
            "events" => "SELECT ts,profile,detail FROM events",
            _ => anyhow::bail!("未知的记录类型"),
        };
        if profile.is_empty() {
            self.records(&format!("{select} ORDER BY rowid DESC LIMIT 80"))
        } else {
            valid_id(profile)?;
            self.records_with(
                &format!("{select} WHERE profile=? ORDER BY rowid DESC LIMIT 80"),
                [profile],
            )
        }
    }
    pub fn records(&self, sql: &str) -> Result<Vec<Value>> {
        self.records_with(sql, [])
    }
    pub fn records_with(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Value>> {
        use rusqlite::types::ValueRef;
        let mut stmt = self.db.prepare_cached(sql)?;
        let names = stmt
            .column_names()
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>();
        let mut rows = stmt.query(args)?;
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            let mut obj = serde_json::Map::new();
            for (i, k) in names.iter().enumerate() {
                let v = match r.get_ref(i)? {
                    ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Real(f) => json!(f),
                    _ => Value::Null,
                };
                obj.insert(k.clone(), v);
            }
            out.push(Value::Object(obj));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_existing_store_repairs_permissions_and_removes_transient_nodes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let database = root.join("harbor.sqlite3");
        let provider = root.join("engine/nodes.yaml");
        drop(Store::open(root.to_owned())?);
        fs::set_permissions(root, Permissions::from_mode(0o755))?;
        fs::set_permissions(&database, Permissions::from_mode(0o644))?;
        atomic(&provider, b"temporary fixture")?;
        assert_eq!(provider.metadata()?.mode() & 0o777, 0o600);

        let store = Store::open(root.to_owned())?;
        assert!(!provider.exists());
        assert_eq!(root.metadata()?.mode() & 0o777, 0o700);
        assert_eq!(database.metadata()?.mode() & 0o777, 0o600);
        drop(store);

        let link = root.join("alias");
        std::os::unix::fs::symlink(root, &link)?;
        assert!(Store::open(link).is_err());
        Ok(())
    }

    #[test]
    fn replacing_source_switches_keychain_references_only_after_all_nodes_commit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path().to_owned())?;
        let source = id();
        let old = id();
        let pending = id();
        let node = (id(), "Node".to_owned(), "http".to_owned());
        store.replace_source(&source, "Old", true, &old, vec![node.clone()])?;
        store
            .db
            .execute("INSERT INTO obsolete_keys VALUES(?)", [&pending])?;
        let duplicate = vec![node.clone(), node.clone()];
        assert!(store
            .replace_source(&source, "New", true, &pending, duplicate)
            .is_err());
        assert_eq!(store.source_secret(&source)?, Some(old.clone()));
        assert!(store.has_node(&node.0)?);
        let queued = |store: &Store| -> Result<Vec<String>> {
            let mut statement = store.db.prepare("SELECT key FROM obsolete_keys")?;
            let rows = statement.query_map([], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        assert_eq!(queued(&store)?, vec![pending.clone()]);
        store.replace_source(&source, "New", true, &pending, vec![node])?;
        assert_eq!(store.source_secret(&source)?, Some(pending));
        assert_eq!(queued(&store)?, vec![old]);
        Ok(())
    }

    #[test]
    fn invalid_secondary_echo_preserves_both_urls() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path().to_owned())?;
        store.set_echo_urls("https://one.example", "https://two.example")?;
        assert!(store
            .set_echo_urls("https://new.example", "http://invalid.example")
            .is_err());
        assert_eq!(store.setting("echo", "")?, "https://one.example");
        assert_eq!(store.setting("fallback", "")?, "https://two.example");
        Ok(())
    }

    #[test]
    fn profile_history_filters_before_applying_the_row_limit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path().to_owned())?;
        let wanted = id();
        let other = id();
        for i in 0..90 {
            let profile = if i == 0 { &wanted } else { &other };
            store.db.execute(
                "INSERT INTO events VALUES(?,?,?)",
                params![i, profile, "test"],
            )?;
            store.db.execute(
                "INSERT INTO launches(id,profile,started) VALUES(?,?,?)",
                params![id(), profile, i],
            )?;
        }
        for kind in ["events", "launches"] {
            let all = store.history(kind, "")?;
            assert_eq!(all.len(), 80);
            assert!(all.iter().all(|row| row["profile"] == other));
            let selected = store.history(kind, &wanted)?;
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0]["profile"], wanted);
            assert!(store.history(kind, "invalid id").is_err());
        }
        Ok(())
    }
}
