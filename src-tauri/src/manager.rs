pub mod activity;
#[cfg(test)]
mod language_tests;
pub mod sources;

use crate::{
    browser::Browser,
    gate::Gate,
    language::Language,
    proxy::{Core, NET, SLOT_COUNT},
    runtime,
    store::{self, Profile, Store},
    supervisor::{self, Sampler},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use rusqlite::params;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::mpsc::Sender,
    time::{Duration, Instant},
};
const SAMPLE_PERIOD: Duration = Duration::from_secs(10);
const HEALTH_PERIOD: Duration = Duration::from_secs(30);
const CORE_IDLE: Duration = Duration::from_secs(300);
const MAINTENANCE_PERIOD: Duration = Duration::from_secs(3600);

pub enum Update {
    None,
    State,
    Metrics(Value),
}

struct Live {
    browser: Browser,
    language: Language,
    gate: Gate,
    slot: usize,
    launch: String,
    sample: Sampler,
    stats: Value,
    paused: bool,
}
pub struct Manager {
    pub store: Store,
    core: Option<Core>,
    live: HashMap<String, Live>,
    wake: Sender<()>,
    health: Instant,
    recheck_period: Duration,
    pub warn: Box<dyn Fn(&str) + Send + Sync>,
    sampled: Instant,
    maintenance_due: Instant,
    engine: PathBuf,
    pub phase: Box<dyn Fn(&str, &str) + Send + Sync>,
}
pub fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().with_context(|| format!("缺少字段 {k}"))
}
impl Manager {
    pub fn new(store: Store, wake: Sender<()>, engine: PathBuf) -> Result<Self> {
        supervisor::recover(&store.root.join("children"))?;
        for f in ["config.yaml", "api.sock"] {
            let _ = fs::remove_file(store.root.join("engine").join(f));
        }
        store.db.execute(
            "UPDATE launches SET end_reason='管理器异常退出' WHERE end_reason IS NULL",
            [],
        )?;
        Ok(Self {
            store,
            core: None,
            live: HashMap::new(),
            wake,
            health: Instant::now(),
            recheck_period: Duration::from_secs(60),
            warn: Box::new(|_| {}),
            sampled: Instant::now(),
            maintenance_due: Instant::now() + MAINTENANCE_PERIOD,
            engine,
            phase: Box::new(|_, _| {}),
        })
    }
    fn track(
        &self,
        pid: u32,
        marker: &Path,
        dead: Option<tokio::sync::watch::Sender<bool>>,
    ) -> Result<()> {
        supervisor::register(
            &self.store.root.join("children"),
            pid,
            &marker.to_string_lossy(),
            self.wake.clone(),
            dead,
        )
    }
    fn forget(&self, pid: u32) {
        let _ = fs::remove_file(self.store.root.join("children").join(pid.to_string()));
    }
    fn ensure_core(&mut self) -> Result<()> {
        if self.core.is_none() {
            let core = Core::launch(&self.store, &self.engine)?;
            self.track(
                core.child.id(),
                &self.store.root.join("engine"),
                Some(core.exited.clone()),
            )?;
            self.core = Some(core);
            self.health = Instant::now();
        }
        Ok(())
    }
    fn close_core(&mut self) {
        if let Some(core) = self.core.take() {
            let pid = core.child.id();
            drop(core);
            self.forget(pid)
        }
    }
    fn end(&mut self, key: &str, reason: &str) {
        if let Some(l) = self.live.remove(key) {
            l.gate.close();
            if let Some(c) = self.core.as_mut() {
                let _ = c.reject(l.slot);
                c.idle = Instant::now();
            }
            let pid = l.browser.child.id();
            let _ = self.store.db.execute(
                "UPDATE launches SET end_reason=? WHERE id=?",
                params![reason, l.launch],
            );
            drop(l);
            self.forget(pid);
            self.store.event(key, reason);
        }
    }
    pub fn shutdown(&mut self) {
        // Revoke every route before waiting on the first browser or controller.
        for l in self.live.values() {
            l.gate.close();
        }
        for k in self.live.keys().cloned().collect::<Vec<_>>() {
            self.end(&k, "管理器退出");
        }
        self.close_core();
    }
    fn idle(&self, k: &str) -> Result<()> {
        ensure!(!self.live.contains_key(k), "请先停止此 Profile");
        Ok(())
    }
    fn record_error(&self, k: &str, e: &anyhow::Error) {
        if let Ok(mut p) = self.store.profile(k) {
            p.error = e.to_string();
            let _ = self.store.save(&p);
        }
        self.store.event(k, &e.to_string());
    }
    pub fn save_profile(&self, v: &Value) -> Result<Profile> {
        let key = v["id"].as_str().unwrap_or("");
        let node = field(v, "node")?;
        ensure!(self.store.has_node(node)?, "请先添加并选择一个节点");
        let mut p = if key.is_empty() {
            Profile {
                id: store::id(),
                name: String::new(),
                node: String::new(),
                auto: true,
                env: Default::default(),
                ip: String::new(),
                country: String::new(),
                version: String::new(),
                expected_ip: None,
                error: String::new(),
                used: 0,
            }
        } else {
            self.idle(key)?;
            self.store.profile(key)?
        };
        p.name = store::name(field(v, "name")?)?;
        p.node = node.into();
        if let Some(expected) = v["expectedIp"].as_str() {
            p.expected_ip = if expected.trim().is_empty() {
                None
            } else {
                Some(expected.trim().parse().context("固定出口 IP 无效")?)
            };
        }
        p.auto = v["auto"].as_bool().context("请选择环境模式")?;
        if !p.auto {
            p.env = serde_json::from_value(v["env"].clone())?;
            p.env.validate()?;
        }
        p.error.clear();
        self.store.save(&p)?;
        Ok(p)
    }

    // The database and Firefox installers run outside the manager lock.
    // Never apply a delayed preparation to a profile edited in the meantime.
    pub fn prepare_created(&mut self, p: &Profile, installed: Result<()>) -> Result<Value> {
        if self.store.profile(&p.id).as_ref().ok() != Some(p) || self.live.contains_key(&p.id) {
            return Ok(
                json!({"ok":true,"id":p.id,"prepared":false,"warning":"配置已更改，已取消本次准备"}),
            );
        }
        match installed.and_then(|()| self.transition(&p.id, &p.node, "", "", true)) {
            Ok(result) => Ok(result),
            Err(error) => {
                self.record_error(&p.id, &error);
                Ok(json!({"ok":true,"id":p.id,"prepared":false,"warning":error.to_string()}))
            }
        }
    }

    pub fn act(&mut self, op: &str, v: Value) -> Result<Value> {
        let key = v["id"].as_str().unwrap_or("");
        match op {
            #[cfg(test)]
            "snapshot" | "history" | "metrics" => {
                return self.sessions().query(&self.store, op, &v)
            }
            "save" => {
                self.save_profile(&v)?;
            }
            "clone" => {
                let mut p = self.store.profile(key)?;
                p.id = store::id();
                p.name = store::name(&format!(
                    "{} 副本",
                    p.name.chars().take(95).collect::<String>()
                ))?;
                p.ip.clear();
                p.country.clear();
                p.version.clear();
                p.error.clear();
                p.used = 0;
                self.store.save(&p)?;
            }
            "delete" => {
                self.idle(key)?;
                self.store.profile(key)?;
                self.store.db.execute(
                    "UPDATE profiles SET deleted=? WHERE id=?",
                    params![store::now(), key],
                )?;
                self.store.maintenance()?;
            }
            "restore" | "purge" => {
                store::valid_id(key)?;
                let exists: bool = self.store.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=? AND deleted IS NOT NULL)",
                    [key],
                    |r| r.get(0),
                )?;
                ensure!(exists, "回收目录中找不到此 Profile");
                self.store.maintenance()?;
                if op == "purge" {
                    self.store.db.execute(
                        "UPDATE profiles SET deleted=0 WHERE id=? AND deleted IS NOT NULL",
                        [key],
                    )?;
                    self.store.maintenance()?;
                } else {
                    let from = self.store.root.join("trash").join(key);
                    if from.exists() {
                        fs::rename(&from, self.store.root.join("profiles").join(key))?;
                    }
                    ensure!(
                        self.store.db.execute(
                            "UPDATE profiles SET deleted=NULL WHERE id=? AND deleted IS NOT NULL",
                            [key]
                        )? == 1,
                        "保留期限已过"
                    );
                }
            }
            #[cfg(test)]
            "source" | "refresh" | "removeSource" => {
                let prepared = sources::PreparedSource::prepare(&self.store, op, &v)?;
                return self.apply_source(prepared);
            }
            "start" | "switch" => {
                let p = self.store.profile(key)?;
                if op == "start" {
                    self.idle(key)?;
                } else {
                    ensure!(self.live.contains_key(key), "Profile 已停止");
                }
                let node = if op == "switch" {
                    field(&v, "node")?
                } else {
                    &p.node
                };
                let result = self.transition(
                    key,
                    node,
                    v["decision"].as_str().unwrap_or(""),
                    v["confirmed"].as_str().unwrap_or(""),
                    false,
                );
                match result {
                    Ok(value) => return Ok(value),
                    Err(e) => {
                        self.end(key, "校验失败");
                        self.record_error(key, &e);
                        return Err(e);
                    }
                }
            }
            "stop" => {
                self.end(key, "用户停止");
            }
            "systemFirefox" => {
                self.store.setting_set("firefox-runtime", "system")?;
            }
            "settings" => {
                let echo = field(&v, "echo")?;
                let fallback = field(&v, "fallback")?;
                self.store.set_echo_urls(echo, fallback)?;
            }
            _ => bail!("未知操作"),
        }
        Ok(json!({"ok":true}))
    }
    fn transition(
        &mut self,
        key: &str,
        node: &str,
        decision: &str,
        confirmed: &str,
        prepare_only: bool,
    ) -> Result<Value> {
        let started = Instant::now();
        (self.phase)(key, "正在校验代理出口");
        let mut p = self.store.profile(key)?;
        ensure!(self.store.has_node(node)?, "绑定节点不可用");
        if (p.auto || decision == "update") && !self.store.root.join("runtime/city.mmdb").is_file()
        {
            runtime::install_geo(&self.store.root)?
        }
        let slot = if let Some(l) = self.live.get_mut(key) {
            l.gate.close();
            l.paused = true;
            l.slot
        } else {
            (0..SLOT_COUNT)
                .find(|i| !self.live.values().any(|l| l.slot == *i))
                .context("最多可同时运行 5 个 Profile")?
        };
        self.ensure_core()?;
        let c = self.core.as_ref().unwrap();
        c.reject(slot)?;
        c.select(slot, node)?;
        let inbound = c.inbounds[slot].clone();
        let result = (|| -> Result<Value> {
            let probe = runtime::ExitProbe::new(&self.store, inbound.proxy()?)?;
            let (ip, hint) = NET.block_on(probe.check())?;
            ensure!(
                p.expected_ip.is_none_or(|expected| expected == ip),
                "实际出口与固定 IP 不一致，已阻止出网"
            );
            ensure!(
                decision != "recover" || p.ip == ip.to_string(),
                "内核恢复后出口已改变，已阻断"
            );
            let geo = runtime::locate(&self.store, ip);
            let (inferred, country) = if p.auto || decision == "update" {
                geo?
            } else {
                match geo {
                    Ok(pair) => pair,
                    Err(_) => (p.env.clone(), hint),
                }
            };
            let country_changed =
                !p.country.is_empty() && !country.is_empty() && country != p.country;
            let zone_changed = p.auto && !p.ip.is_empty() && inferred.zone != p.env.zone;
            let locale_changed = p.auto && !p.ip.is_empty() && inferred.locale != p.env.locale;
            let changed = country_changed || zone_changed || locale_changed;
            let fingerprint = if locale_changed {
                format!("{country}/{}/{}", inferred.zone, inferred.locale)
            } else if zone_changed {
                format!("{country}/{}", inferred.zone)
            } else {
                country.clone()
            };
            let confirmed_now = confirmed == fingerprint && matches!(decision, "update" | "keep");
            if changed && !confirmed_now {
                self.store.event(key, "出口地区变化，等待确认");
                return Ok(
                    json!({"confirm":true,"previous":p.country,"previousZone":p.env.zone,"newZone":inferred.zone,"newLocale":inferred.locale,"confirmed":fingerprint,"country":country,"ip":ip.to_string(),"node":node}),
                );
            }
            if (p.auto && decision != "keep") || (changed && decision == "update" && confirmed_now)
            {
                p.auto = true;
                p.env = inferred;
            }
            if changed && decision == "keep" {
                p.auto = false;
            }
            p.env.validate()?;
            let verify_ms = started.elapsed().as_millis() as i64;
            let exe = runtime::firefox(&self.store)?;
            if !exe.is_file() {
                runtime::install_firefox(&self.store.root)?;
            }
            (self.phase)(key, "正在验证浏览器签名及版本");
            let exe = runtime::firefox(&self.store)?;
            let ver = runtime::verify_firefox(&exe)?;
            if let Some(previous) = p.version.strip_prefix("firefox/") {
                ensure!(
                    runtime::version(&ver)? >= runtime::version(previous)?,
                    "此 Profile 曾使用较新的 Firefox，禁止降级"
                );
            }
            p.version = format!("firefox/{ver}");
            p.node = node.into();
            p.ip = ip.to_string();
            p.country = country;
            p.error.clear();
            if !prepare_only {
                p.used = store::now();
            }
            let dir = self.store.root.join("profiles").join(key).join("firefox");
            let needs_restart = match self.live.get(key) {
                Some(l) => l.browser.env != p.env || !l.language.current(&dir, &ver)?,
                None => false,
            };
            if needs_restart {
                self.end(key, "地区、Firefox 版本或语言包变更，重新启动浏览器");
                self.core.as_ref().unwrap().select(slot, node)?;
            }
            if let Some(l) = self.live.get_mut(key) {
                (self.phase)(key, "正在复核浏览器出口与语言包");
                l.gate.verify_exit(&probe, ip)?;
                self.store.db.execute(
                    "UPDATE launches SET ip=?,country=? WHERE id=?",
                    params![p.ip, p.country, l.launch],
                )?;
            } else {
                (self.phase)(
                    key,
                    &format!("正在准备 Firefox {ver} 官方语言包 · {}", p.env.locale),
                );
                let language =
                    Language::prepare(&self.store, &dir, &exe, &ver, &p.env.locale, &inbound)?;
                (self.phase)(key, "正在核对语言包、页面与 Worker 的地区设置");
                let gate = Gate::new(&self.store, key, self.wake.clone())?;
                // Pin only after the release download succeeded. Firefox may
                // migrate this profile as soon as the process starts.
                let mut guard = self.store.profile(key)?;
                guard.version = p.version.clone();
                self.store.save(&guard)?;
                let browser = Browser::launch(
                    &exe,
                    &dir,
                    &p,
                    &gate,
                    &self.engine.with_file_name("profile-harbor-guard"),
                    prepare_only,
                )?;
                gate.close();
                language.verify(&dir)?;
                (self.phase)(key, "正在复核代理出口");
                gate.verify_exit(&probe, ip)?;
                if prepare_only {
                    drop(browser);
                    self.store.save(&p)?;
                    self.store.event(
                        key,
                        &format!(
                            "Firefox {ver} · {} 语言与地区校验通过，配置已就绪",
                            p.env.locale
                        ),
                    );
                    return Ok(json!({"ok":true,"prepared":true,"id":key}));
                }
                let pid = browser.child.id();
                self.track(pid, &dir, None)?;
                let launch = store::id();
                let ms = started.elapsed().as_millis() as i64;
                self.store.db.execute("INSERT INTO launches(id,profile,started,ready_ms,verify_ms,ip,country,slot) VALUES(?,?,?,?,?,?,?,?)",params![launch,key,p.used,ms,verify_ms,p.ip,p.country,slot+1])?;
                let mut sample = Sampler::new();
                let (memory, _) = sample.sample(pid as i32);
                self.live.insert(
                    key.into(),
                    Live {
                        browser,
                        language,
                        gate,
                        slot,
                        launch,
                        sample,
                        stats: json!({"memory":memory,"cpu":0,"tabs":Value::Null,"ready":ms}),
                        paused: true,
                    },
                );
            }
            self.store.save(&p)?;
            let live = self.live.get_mut(key).context("Firefox 会话已结束")?;
            live.gate.open_verified(
                inbound,
                ip,
                p.expected_ip,
                probe,
                self.core.as_ref().unwrap().exited.subscribe(),
                self.wake.clone(),
                self.recheck_period,
            )?;
            live.paused = false;
            self.store.event(key, "出口与浏览器环境自检通过");
            Ok(json!({"ok":true}))
        })();
        if prepare_only || result.as_ref().map_or(true, |v| v["confirm"] == true) {
            if let Some(c) = self.core.as_mut() {
                let _ = c.reject(slot);
                c.idle = Instant::now();
            }
        }
        result
    }
    pub fn next_wait(&self) -> Duration {
        let maintenance = self
            .maintenance_due
            .saturating_duration_since(Instant::now());
        let Some(core) = &self.core else {
            return maintenance;
        };
        if self.live.is_empty() {
            return maintenance.min(CORE_IDLE.saturating_sub(core.idle.elapsed()));
        }
        maintenance
            .min(SAMPLE_PERIOD.saturating_sub(self.sampled.elapsed()))
            .min(HEALTH_PERIOD.saturating_sub(self.health.elapsed()))
    }

    pub fn wake_monitor(&self) {
        let _ = self.wake.send(());
    }

    pub fn tick(&mut self) -> Result<Update> {
        // Handle process and route failures before potentially expensive maintenance.
        let update = self.poll_sessions()?;
        if Instant::now() >= self.maintenance_due {
            let delay = if self.store.maintenance().is_ok() {
                MAINTENANCE_PERIOD
            } else {
                eprintln!("本地存储维护未完成，五分钟后重试");
                Duration::from_secs(300)
            };
            self.maintenance_due = Instant::now() + delay;
        }
        Ok(update)
    }

    fn poll_sessions(&mut self) -> Result<Update> {
        let mut changed = false;
        let ended = self
            .live
            .iter_mut()
            .filter_map(|(k, l)| {
                l.browser
                    .child
                    .try_wait()
                    .ok()
                    .flatten()
                    .map(|s| (k.clone(), s.success()))
            })
            .collect::<Vec<_>>();
        for (k, normal) in ended {
            let reason = if normal {
                "浏览器已关闭"
            } else {
                "浏览器异常退出"
            };
            self.end(&k, reason);
            if !normal {
                self.record_error(&k, &anyhow!(reason));
            }
            changed = true;
        }
        let Some(c) = self.core.as_mut() else {
            return Ok(if changed { Update::State } else { Update::None });
        };
        if self.live.is_empty() && c.idle.elapsed() >= CORE_IDLE {
            self.close_core();
            return Ok(Update::State);
        }
        let dead = *c.exited.borrow() || c.child.try_wait()?.is_some();
        let unhealthy = if !dead && !self.live.is_empty() && self.health.elapsed() >= HEALTH_PERIOD
        {
            self.health = Instant::now();
            c.api("GET", "/version", None).is_err()
        } else {
            false
        };
        let faults = self
            .live
            .iter()
            .filter(|(_, l)| !l.paused)
            .filter_map(|(k, l)| {
                l.gate
                    .fault()
                    .filter(|r| *r != crate::gate::Fault::CoreExited)
                    .map(|r| (k.clone(), r))
            })
            .collect::<Vec<_>>();
        for (k, reason) in faults {
            let live = self.live.get_mut(&k).unwrap();
            live.gate.close();
            live.paused = true;
            self.record_error(&k, &anyhow!(reason.message()));
            (self.warn)(reason.message());
            changed = true;
        }
        if dead || unhealthy {
            let keys = self
                .live
                .iter()
                .filter(|(_, l)| !l.paused)
                .map(|(k, _)| k.clone())
                .collect::<Vec<_>>();
            for l in self.live.values_mut() {
                l.gate.close();
                l.paused = true;
            }
            (self.warn)("代理内核中断，已阻断；恢复前将复核出口");
            self.close_core();
            self.store
                .event("", "代理内核中断，重新验证运行中的 Profile");
            for k in keys {
                let p = self.store.profile(&k)?;
                if let Err(e) = self.transition(&k, &p.node, "recover", "", false) {
                    (self.warn)("代理恢复复核失败，已阻断");
                    self.end(&k, "代理恢复失败");
                    self.record_error(&k, &e);
                }
            }
            return Ok(Update::State);
        }
        let sampled = !self.live.is_empty() && self.sampled.elapsed() >= SAMPLE_PERIOD;
        if sampled {
            self.sampled = Instant::now();
            self.collect_metrics()?;
        }
        if changed {
            Ok(Update::State)
        } else if sampled {
            let metrics = self
                .live
                .iter()
                .map(|(id, session)| (id.clone(), session.stats.clone()))
                .collect();
            Ok(Update::Metrics(Value::Object(metrics)))
        } else {
            Ok(Update::None)
        }
    }

    fn collect_metrics(&mut self) -> Result<()> {
        // Do not hold the SQLite writer during libproc calls or session file decompression.
        let sampled_at = store::now();
        let mut rows = Vec::with_capacity(self.live.len());
        for live in self.live.values_mut() {
            let (memory, cpu) = live.sample.sample(live.browser.child.id() as i32);
            let tabs = live.browser.tabs();
            live.stats["memory"] = json!(memory);
            live.stats["cpu"] = json!(cpu);
            live.stats["tabs"] = json!(tabs);
            rows.push((&live.launch, memory, cpu, tabs));
        }
        let tx = self.store.db.transaction()?;
        {
            let mut insert = tx.prepare_cached("INSERT INTO metrics VALUES(?,?,?,?,?)")?;
            for (launch, memory, cpu, tabs) in rows {
                insert.execute(params![launch, sampled_at, memory, cpu, tabs])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        self.shutdown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    #[test]
    fn idle_monitor_sleeps_until_maintenance_and_wakes_on_change() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (tx, rx) = mpsc::channel();
        let mut manager = Manager::new(Store::open(root.path().into())?, tx, PathBuf::new())?;
        manager.health -= HEALTH_PERIOD;
        manager.sampled -= SAMPLE_PERIOD;
        assert!(manager.next_wait() > Duration::from_secs(3500));
        manager.wake_monitor();
        rx.recv_timeout(Duration::from_secs(1))?;
        manager.maintenance_due = Instant::now();
        assert!(manager.next_wait().is_zero());
        assert!(matches!(manager.tick()?, Update::None));
        assert!(manager.next_wait() > Duration::from_secs(3500));
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn activity_reader_is_independent_and_does_not_publish_keychain_ids() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::open(root.path().into())?;
        let source = store::id();
        store.db.execute(
            "INSERT INTO sources VALUES(?, 'mock', 1, 0, 'private-revision')",
            [&source],
        )?;
        let activity = activity::Activity::new(root.path())?;
        store.event("", "committed");
        let writing = store.db.unchecked_transaction()?;
        store.event("", "pending");
        let request = json!({"kind":"events"});
        let rows = activity.read("history", &request)?;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["detail"], "committed");
        let snapshot = activity.read("snapshot", &json!({"includeHistory":false}))?;
        assert_eq!(snapshot["sources"][0]["id"], source);
        assert!(!snapshot.to_string().contains("private-revision"));
        assert!(activity::open_reader(root.path())?
            .setting_set("echo", "other")
            .is_err());
        writing.commit()?;
        assert_eq!(activity.read("history", &request)?[0]["detail"], "pending");
        Ok(())
    }

    #[test]
    fn late_subscription_result_cannot_overwrite_a_replacement() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::open(root.path().into())?;
        let id = store::id();
        let mut manager = Manager::new(store, mpsc::channel().0, PathBuf::new())?;
        manager.store.db.execute(
            "INSERT INTO sources VALUES(?, 'mock', 1, 0, 'first')",
            [&id],
        )?;
        let update = sources::PreparedSource::prepare(
            &activity::open_reader(root.path())?,
            "source",
            &json!({"id":id,"name":"mock","yaml":"{name: test, type: http, server: localhost, port: 8000}"}),
        )?;
        manager
            .store
            .db
            .execute("UPDATE sources SET secret='second' WHERE id=?", [&id])?;
        let error = manager.apply_source(update).unwrap_err();
        assert!(error.to_string().contains("来源已被更新"));
        assert_eq!(manager.store.source_secret(&id)?.as_deref(), Some("second"));
        Ok(())
    }

    fn check_entry_isolation(m: &Manager, k: &str, receipts: &Path) -> Result<()> {
        let live = &m.live[k];
        let core = m.core.as_ref().unwrap();
        let proof = receipts.join(format!("proof-{k}"));
        let expect_firefox = || -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(8);
            while !proof.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            ensure!(
                fs::read_to_string(&proof).context("Firefox 未经放行入口到达模拟节点")?
                    == "local-0"
            );
            Ok(())
        };
        expect_firefox()?;
        let pid = live
            .gate
            .last_peer
            .load(std::sync::atomic::Ordering::Relaxed);
        ensure!(pid > 0);
        crate::baseline_record(
            "peer",
            &json!(if pid as u32 == live.browser.child.id() {
                "Firefox 主进程"
            } else {
                "Firefox 子进程"
            }),
        )?;
        let inbound = &core.inbounds[live.slot];
        let response = std::process::Command::new("/usr/bin/curl")
            .args([
                "-q",
                "--silent",
                "--output",
                "/dev/null",
                "--write-out",
                "%{http_code}",
                "--max-time",
                "5",
                "--noproxy",
                "",
                "--proxy",
                &format!("http://127.0.0.1:{}", inbound.port),
                "http://gate.harbor-probe.invalid/echo",
            ])
            .output()?;
        ensure!(
            response.status.success() && response.stdout == b"407",
            "Mihomo 未返回 HTTP 407"
        );
        let mut raw = std::net::TcpStream::connect(("127.0.0.1", inbound.port))?;
        raw.set_read_timeout(Some(Duration::from_secs(2)))?;
        std::io::Write::write_all(&mut raw, &[5, 1, 0])?;
        let mut reply = [0; 2];
        std::io::Read::read_exact(&mut raw, &mut reply)?;
        if reply == [5, 2] {
            // Mihomo requests password auth even if the client offered only no-auth.
            std::io::Write::write_all(&mut raw, &[1, 1, b'x', 1, b'x'])?;
            std::io::Read::read_exact(&mut raw, &mut reply)?;
            ensure!(
                reply[0] == 1 && reply[1] != 0,
                "Mihomo 接受错误 SOCKS5 凭据"
            );
        } else {
            ensure!(reply == [5, 255], "Mihomo 接受未认证 SOCKS5");
        }
        crate::baseline_record("inbound", &json!(true))?;
        let mut forged = std::process::Command::new("/usr/bin/python3")
            .args([
                "-c",
                r#"
import socket,sys
with socket.socket(socket.AF_UNIX) as s:
    s.settimeout(2)
    s.connect(sys.argv[1])
    try:
        s.sendall(bytes([5,1,0]))
        if s.recv(2): sys.exit(1)
    except (BrokenPipeError, ConnectionResetError): pass
"#,
            ])
            .arg(&live.gate.path)
            .spawn()?;
        let pid = forged.id();
        ensure!(
            forged.wait()?.success(),
            "外部进程完成了 SOCKS5 协商或未实际连接"
        );
        let count = || -> Result<i64> {
            Ok(m.store.db.query_row(
                "SELECT COUNT(*) FROM events WHERE profile=? AND detail LIKE ?",
                rusqlite::params![k, format!("Unix 代理拒绝%PID {pid}")],
                |r| r.get(0),
            )?)
        };
        for _ in 0..40 {
            if count()? > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        ensure!(count()? > 0, "拒绝事件缺失");
        fs::remove_file(&proof)?;
        expect_firefox()?;
        crate::baseline_record("borrow", &json!(true))?;
        use std::os::unix::fs::PermissionsExt;
        ensure!(fs::metadata(&live.gate.path)?.permissions().mode() & 0o777 == 0o600);
        ensure!(
            fs::metadata(live.gate.path.parent().unwrap())?
                .permissions()
                .mode()
                & 0o777
                == 0o700
        );
        let pid = std::process::id().to_string();
        let unix = std::process::Command::new("/usr/sbin/lsof")
            .args(["-nP", "-a", "-p", &pid, "-U", "-Fn"])
            .output()?;
        ensure!(
            unix.status.success()
                && String::from_utf8_lossy(&unix.stdout).contains(live.gate.path.to_str().unwrap()),
            "lsof 未找到 Unix 入口"
        );
        let tcp = std::process::Command::new("/usr/sbin/lsof")
            .args(["-nP", "-a", "-p", &pid, "-iTCP", "-sTCP:LISTEN", "-Fn"])
            .output()?;
        ensure!(
            tcp.status.code() == Some(1) && tcp.stdout.is_empty() && tcp.stderr.is_empty(),
            "管理器持有 TCP 监听或 lsof 失败"
        );
        crate::baseline_record("listeners", &json!(true))?;
        Ok(())
    }
    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }
    fn observations(key: &str) -> Result<Vec<Value>> {
        let file =
            PathBuf::from(std::env::var("HARBOR_BASELINE_DIR")?).join(format!("proof-{key}.jsonl"));
        let text = match fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        };
        Ok(text
            .split_inclusive('\n')
            .filter(|s| s.ends_with('\n'))
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?)
    }
    fn expect_browser(key: &str, after: u64) -> Result<Value> {
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            if let Some(row) = observations(key)?
                .into_iter()
                .find(|r| r["at"].as_u64().unwrap() > after)
            {
                return Ok(row);
            }
            ensure!(Instant::now() < until, "Firefox 未抵达测试节点");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    fn expect_failed_probes(key: &str, start: u64, end: u64) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            if observations(key)?.iter().any(|r| {
                r["at"].as_u64().unwrap() >= end
                    && r["failed"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v.as_u64().is_some_and(|t| t >= start && t < end))
            }) {
                return Ok(());
            }
            ensure!(Instant::now() < until, "Firefox 未报告故障窗口内失败的请求");
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    fn descendants(pid: u32) -> Vec<u32> {
        let mut list = vec![pid];
        let mut i = 0;
        while i < list.len() {
            let mut kids = [0i32; 256];
            let n = unsafe {
                libc::proc_listchildpids(
                    list[i] as i32,
                    kids.as_mut_ptr().cast(),
                    std::mem::size_of_val(&kids) as i32,
                )
            };
            if n > 0 {
                list.extend(
                    kids[..(n as usize).min(kids.len())]
                        .iter()
                        .filter(|p| **p > 0)
                        .map(|p| *p as u32),
                );
            }
            i += 1;
        }
        list
    }
    fn arm_capture(name: &str, pids: &[u32]) -> Result<()> {
        crate::baseline_record(&format!("arm-{name}"), &json!(pids))?;
        let armed =
            PathBuf::from(std::env::var("HARBOR_BASELINE_DIR")?).join(format!("armed-{name}"));
        let until = Instant::now() + Duration::from_secs(10);
        while !armed.exists() {
            ensure!(Instant::now() < until, "故障抓包器未响应");
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }
    fn fault_mode(mode: &str) -> Result<u64> {
        let url = url::Url::parse(&std::env::var("HARBOR_TEST_SUB")?)?.join(mode)?;
        Ok(reqwest::blocking::Client::builder()
            .no_proxy()
            .build()?
            .post(url)
            .send()?
            .error_for_status()?
            .text()?
            .parse()?)
    }
    #[test]
    #[ignore = "requires local proxy and browser fixtures"]
    fn desktop_flow_session_faults() -> Result<()> {
        if std::env::var_os("HARBOR_BASELINE_DIR").is_none() {
            return Ok(());
        }
        let temp = tempfile::tempdir()?;
        let (tx, _) = mpsc::channel();
        let mut m = Manager::new(
            Store::open(temp.path().to_owned())?,
            tx,
            std::env::var("HARBOR_TEST_ENGINE")?.into(),
        )?;
        let source = store::id();
        let result = (|| -> Result<()> {
            m.act("source",json!({"id":source,"name":"Failure fixture","url":std::env::var("HARBOR_TEST_SUB")?}))?;
            let ports = std::env::var("HARBOR_TEST_PORTS")?;
            m.act("settings",json!({"echo":format!("http://localhost:{}/trace",ports.split(',').next().unwrap()),"fallback":""}))?;
            let node = m.store.nodes()?[0]["id"].clone();
            m.act("save",json!({"name":"Fault checks","node":node,"auto":false,"env":{"zone":"UTC","locale":"en-US","lat":0,"lng":0}}))?;
            let key = m.store.profiles()?[0].id.clone();
            m.act("start", json!({"id":key}))?;
            expect_browser(&key, now_ms())?;
            m.core.as_ref().unwrap().audit_listeners(&m.store)?;
            // Capture the browser independently of the proxy while the verified route is open.
            let browser_pids = descendants(m.live[&key].browser.child.id());
            arm_capture("healthy-firefox", &browser_pids)?;
            let start = now_ms();
            expect_browser(&key, start)?;
            std::thread::sleep(Duration::from_secs(4));
            expect_browser(&key, now_ms())?;
            crate::baseline_record("done-healthy-firefox", &json!(true))?;
            for mode in ["auth", "down"] {
                let previous = fault_mode(mode)?;
                let start = now_ms() + 200;
                std::thread::sleep(Duration::from_millis(3400));
                let end = now_ms();
                let count = fault_mode("normal")?;
                if mode == "auth" {
                    ensure!(count > previous, "节点未实际质询认证");
                }
                expect_failed_probes(&key, start, end)?;
                ensure!(
                    !observations(&key)?
                        .iter()
                        .any(|r| r["at"].as_u64().is_some_and(|t| t >= start && t < end)),
                    "其他节点或测试节点接到请求"
                );
            }
            crate::baseline_record("node-failure", &json!(true))?;
            let mut processes = descendants(m.live[&key].browser.child.id());
            processes.push(m.core.as_ref().unwrap().child.id());
            arm_capture("core-crash", &processes)?;
            let start = now_ms();
            m.core.as_mut().unwrap().child.kill()?;
            m.core.as_mut().unwrap().child.wait()?;
            let deadline = Instant::now() + Duration::from_secs(2);
            while m.live[&key].gate.fault().is_none() {
                ensure!(Instant::now() < deadline, "内核退出事件未独立阻断入口");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(2800));
            let end = now_ms();
            ensure!(!observations(&key)?
                .iter()
                .any(|r| r["at"].as_u64().is_some_and(|t| t > start && t < end)));
            crate::baseline_record("done-core-crash", &json!(true))?;
            m.tick()?;
            expect_failed_probes(&key, start, end)?;
            crate::baseline_record(
                "core-crash",
                &json!({"start":start,"end":end,"pids":processes}),
            )?;
            // Shorten only the test interval; exercise the production monitor and real echo service.
            m.recheck_period = Duration::from_secs(3);
            m.act("switch", json!({"id":key,"node":node}))?;
            let changed = Instant::now();
            fault_mode("rotate")?;
            while m.live[&key].gate.fault().is_none() {
                ensure!(
                    changed.elapsed() < Duration::from_secs(3),
                    "出口变化未按时阻断"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            m.tick()?;
            ensure!(m.live[&key].paused && m.store.profile(&key)?.error.contains("出口"));
            let blocked = now_ms() + 100;
            std::thread::sleep(Duration::from_millis(550));
            ensure!(!observations(&key)?
                .iter()
                .any(|r| r["at"].as_u64().unwrap() >= blocked));
            crate::baseline_record("rotation", &json!(true))?;

            // Recovery must also reject a changed exit when the profile has no fixed IP.
            fault_mode("normal")?;
            m.recheck_period = Duration::from_secs(60);
            m.act("switch", json!({"id":key,"node":node}))?;
            expect_browser(&key, now_ms())?;
            let verified_ip = m.store.profile(&key)?.ip;
            m.core.as_mut().unwrap().child.kill()?;
            m.core.as_mut().unwrap().child.wait()?;
            let offline = now_ms();
            fault_mode("rotate")?;
            m.tick()?;
            let profile = m.store.profile(&key)?;
            ensure!(profile.error.contains("内核恢复后出口已改变"));
            ensure!(profile.ip == verified_ip && !m.live.contains_key(&key));
            ensure!(!observations(&key)?
                .iter()
                .any(|r| r["at"].as_u64().unwrap() > offline));
            crate::baseline_record("recovery-mismatch", &json!(true))
        })();
        m.shutdown();
        fault_mode("normal")?;
        m.store.remove_source(&source)?;
        result
    }
    #[test]
    #[ignore = "requires macOS Firefox, Keychain, local fixture nodes and bundled Mihomo; run tests/desktop.mjs"]
    fn desktop_flow() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let retired = temp.path().join("runtime/obscura-0.2.7");
        fs::create_dir_all(&retired)?;
        fs::write(retired.join("obscura"), b"retired runtime fixture")?;
        let store = Store::open(temp.path().to_path_buf())?;
        assert!(!retired.exists());
        let (tx, _rx) = mpsc::channel();
        let engine = std::env::var("HARBOR_TEST_ENGINE").context("set HARBOR_TEST_ENGINE")?;
        let mut m = Manager::new(store, tx, engine.into())?;
        let source = store::id();
        let result = (|| -> Result<()> {
            let ports = std::env::var("HARBOR_TEST_PORTS")?
                .split(',')
                .map(|s| s.parse::<u16>())
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let echoes = format!("http://localhost:{}/trace", ports[0]);
            m.act("settings", json!({"echo":echoes,"fallback":""}))?;
            let mut proxies=ports.iter().enumerate().map(|(i,p)|json!({"name":format!("Node {i}"),"server":"127.0.0.1","port":p,"type":"http"})).collect::<Vec<_>>();
            m.act("source",json!({"id":source,"name":"Test subscription","url":std::env::var("HARBOR_TEST_SUB")?}))?;
            let first = m.store.nodes()?;
            m.act("refresh", json!({"id":source}))?;
            assert_eq!(first, m.store.nodes()?);
            crate::baseline_record("subscription", &json!(true))?;
            let nodes = m.store.nodes()?;
            let node = |i: usize| nodes[i]["id"].as_str().unwrap();
            let mut ids = vec![];
            let environments = [
                ("Asia/Tokyo", "en-US"),
                ("America/Toronto", "en-US"),
                ("Europe/Berlin", "en-US"),
                ("America/Sao_Paulo", "en-US"),
                ("America/New_York", "en-US"),
            ];
            // The test machine uses Mozilla’s en-US distribution. Exercise five distinct time zones.
            for (i, (zone, language)) in environments.into_iter().enumerate() {
                m.act("save",json!({"name":format!("Browser {i}"),"node":node(i),"auto":false,"env":{"zone":zone,"locale":language,"lat":35.68,"lng":139.69}}))?;
                let id = m.store.profiles()?.last().unwrap().id.clone();
                if i == 0 {
                    // Simulate an existing configuration saved by the two-engine preview.
                    m.store.db.execute(
                        "UPDATE profiles SET data=json_set(data,'$.browser','obscura') WHERE id=?",
                        [&id],
                    )?;
                }
                m.act("start", json!({"id":id}))?;
                assert!(m.live.contains_key(&id));
                if i == 0 {
                    let profile = m.store.profile(&id)?;
                    assert_eq!(profile.ip, "9.9.9.1");
                    crate::baseline_record("launch", &json!(true))?;
                }
                ids.push(id);
            }
            let k = &ids[0];
            if let Some(receipts) = std::env::var_os("HARBOR_BASELINE_DIR") {
                check_entry_isolation(&m, k, Path::new(&receipts))?;
            }
            m.act("clone", json!({"id":k}))?;
            let sixth = m.store.profiles()?.last().unwrap().id.clone();
            assert!(m.act("start", json!({"id":sixth})).is_err());
            assert_eq!(m.live.len(), 5);
            let original = m.live[k].browser.child.id();
            m.act("switch", json!({"id":k,"node":node(1)}))?;
            assert_eq!(original, m.live[k].browser.child.id());
            let confirm = m.act("switch", json!({"id":k,"node":node(2)}))?;
            assert_eq!(confirm["confirm"], true);
            assert!(m.live[k].paused);
            m.act(
                "switch",
                json!({"id":k,"node":node(2),"decision":"keep","confirmed":"FR"}),
            )?;
            assert!(!m.live[k].paused);
            m.sampled = Instant::now() - Duration::from_secs(11);
            let Update::Metrics(metrics) = m.tick()? else {
                bail!("采样未生成增量更新")
            };
            assert_eq!(metrics.as_object().unwrap().len(), 5);
            assert_eq!(metrics[k], m.live[k].stats);
            assert!(m.live[k].stats["memory"].as_f64().unwrap() > 10.);
            m.core.as_mut().unwrap().child.kill()?;
            m.core.as_mut().unwrap().child.wait()?;
            let v6 = std::env::var("HARBOR_TEST_V6")?;
            let direct = reqwest::blocking::Client::builder()
                .no_proxy()
                .build()?
                .get(format!("http://[::1]:{v6}/"))
                .send()?
                .text()?;
            assert_eq!(direct, "reachable direct IPv6 origin");
            let browser_proxy = reqwest::blocking::Client::builder()
                .no_proxy()
                .proxy(m.core.as_ref().unwrap().inbounds[m.live[k].slot].proxy()?)
                .timeout(Duration::from_secs(2))
                .build()?;
            assert!(browser_proxy
                .get(format!("http://[::1]:{v6}/"))
                .send()
                .is_err());
            assert!(browser_proxy.get(&echoes).send().is_err());
            m.tick()?;
            assert_eq!(m.live.len(), 5);
            assert!(!m.live[k].paused);
            proxies.retain(|v| v["name"] != "Node 2");
            m.act("source",json!({"id":source,"name":"Updated","yaml":serde_json::to_string(&json!({"proxies":proxies}))?}))?;
            assert!(!m.live.contains_key(k));
            assert!(m.live.contains_key(&ids[1]));
            m.shutdown();
            let mut pinned = m.store.profile(k)?;
            pinned.node = node(0).into();
            pinned.expected_ip = Some("9.9.9.99".parse()?);
            m.store.save(&pinned)?;
            let err = m.act("start", json!({"id":k})).unwrap_err();
            assert!(err.to_string().contains("固定 IP"));
            assert!(!m.live.contains_key(k));
            m.act("delete", json!({"id":k}))?;
            assert!(temp.path().join("trash").join(k).is_dir());
            m.act("restore", json!({"id":k}))?;
            assert!(temp.path().join("profiles").join(k).is_dir());
            m.act("delete", json!({"id":k}))?;
            m.act("purge", json!({"id":k}))?;
            assert!(!temp.path().join("trash").join(k).exists());
            let compact = m.act("snapshot", json!({"includeHistory":false}))?;
            assert!(compact.get("events").is_none() && compact.get("launches").is_none());
            assert!(
                m.act("snapshot", json!({}))?["launches"]
                    .as_array()
                    .unwrap()
                    .len()
                    >= 5
            );
            if let Some(database) = std::env::var_os("HARBOR_TEST_CITY") {
                std::os::unix::fs::symlink(database, temp.path().join("runtime/city.mmdb"))?;
                m.act(
                    "save",
                    json!({"name":"NY fixture","node":node(3),"auto":true}),
                )?;
                let id = m.store.profiles()?.last().unwrap().id.clone();
                m.act("start", json!({"id":id}))?;
                let profile = m.store.profile(&id)?;
                assert_eq!(
                    (profile.ip.as_str(), profile.country.as_str()),
                    ("128.59.1.1", "US")
                );
                assert_eq!(
                    (profile.env.locale.as_str(), profile.env.zone.as_str()),
                    ("en-US", "America/New_York")
                );
                crate::baseline_record("geo", &json!(true))?;
            }
            Ok(())
        })();
        m.shutdown();
        m.store.remove_source(&source)?;
        result
    }
    #[test]
    #[ignore = "invoked as an isolated child by desktop_flow_crash"]
    fn sacrificial_manager() -> Result<()> {
        let root = PathBuf::from(std::env::var("HARBOR_CRASH_ROOT")?);
        let (tx, _rx) = mpsc::channel();
        let mut m = Manager::new(
            Store::open(root.clone())?,
            tx,
            std::env::var("HARBOR_TEST_ENGINE")?.into(),
        )?;
        let p = m.store.profiles()?.remove(0);
        m.act("start", json!({"id":p.id}))?;
        let pids = [
            m.core.as_ref().unwrap().child.id(),
            m.live[&p.id].browser.child.id(),
        ];
        store::atomic(
            &root.join("entry"),
            m.live[&p.id].gate.path.as_os_str().as_encoded_bytes(),
        )?;
        store::atomic(&root.join("ready.json"), &serde_json::to_vec(&pids)?)?;
        std::thread::sleep(Duration::from_secs(60));
        bail!("fixture timed out")
    }
    #[test]
    #[ignore = "requires the local desktop fixtures"]
    fn desktop_flow_crash() -> Result<()> {
        use std::{
            process::{Command, Stdio},
            thread,
        };
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let source = store::id();
        let (tx, _rx) = mpsc::channel();
        let mut m = Manager::new(
            Store::open(root.into())?,
            tx,
            std::env::var("HARBOR_TEST_ENGINE")?.into(),
        )?;
        let port = std::env::var("HARBOR_TEST_PORTS")?
            .split(',')
            .next()
            .unwrap()
            .parse::<u16>()?;
        m.act("source",json!({"id":source,"name":"Guard test","yaml":serde_json::to_string(&json!({"name":"local","type":"http","server":"127.0.0.1","port":port}))?}))?;
        let result = (|| -> Result<()> {
            m.act(
                "settings",
                json!({"echo":format!("http://localhost:{port}/trace"),"fallback":""}),
            )?;
            m.act("save",json!({"name":"Crash fixture","node":m.store.nodes()?[0]["id"],"auto":false,"env":{"zone":"UTC","locale":"en-US","lat":0,"lng":0}}))?;
            let mut child = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "manager::tests::sacrificial_manager",
                    "--ignored",
                ])
                .env("HARBOR_CRASH_ROOT", root)
                .env("HARBOR_GUARD_TRACE", root.join("guard.trace"))
                .stdout(Stdio::null())
                .spawn()?;
            let deadline = Instant::now() + Duration::from_secs(25);
            while !root.join("ready.json").is_file() {
                if child.try_wait()?.is_some() {
                    bail!("临时管理器未启动")
                }
                if Instant::now() > deadline {
                    child.kill()?;
                    child.wait()?;
                    bail!("临时管理器启动超时")
                }
                thread::sleep(Duration::from_millis(50));
            }
            let pids: Vec<i32> = serde_json::from_slice(&fs::read(root.join("ready.json"))?)?;
            let key = m.store.profiles()?[0].id.clone();
            if std::env::var_os("HARBOR_BASELINE_DIR").is_some() {
                expect_browser(&key, now_ms())?;
            }
            let mut processes = descendants(pids[1] as u32);
            processes.push(pids[0] as u32);
            if std::env::var_os("HARBOR_BASELINE_DIR").is_some() {
                arm_capture("manager-crash", &processes)?;
            }
            let start = now_ms();
            child.kill()?;
            child.wait()?;
            for _ in 0..100 {
                if pids.iter().all(|p| supervisor::usage(*p).is_none()) {
                    if std::env::var_os("HARBOR_BASELINE_DIR").is_some() {
                        let events = fs::read_to_string(root.join("guard.trace"))?;
                        let expected = format!(
                            "{} entry-unlinked\n{} manager-exited\n{} sent-term",
                            pids[1], pids[1], pids[1]
                        );
                        let firefox = events
                            .lines()
                            .filter(|l| l.starts_with(&format!("{} ", pids[1])))
                            .collect::<Vec<_>>()
                            .join("\n");
                        ensure!(firefox == expected, "守护顺序异常: {firefox}");
                        ensure!(!Path::new(&fs::read_to_string(root.join("entry"))?).exists());
                        let end = now_ms();
                        std::thread::sleep(Duration::from_millis(200));
                        ensure!(!observations(&key)?
                            .iter()
                            .any(|r| r["at"].as_u64().unwrap() > start));
                        crate::baseline_record("done-manager-crash", &json!(true))?;
                        crate::baseline_record(
                            "manager-crash",
                            &json!({"start":start,"end":end,"pids":processes}),
                        )?;
                    }
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(50));
            }
            bail!("管理器被杀后仍有子进程")
        })();
        m.store.remove_source(&source)?;
        result
    }
}
