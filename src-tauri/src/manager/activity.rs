//! Read-only UI commands share a separate WAL reader. Long-running Firefox
//! starts and subscription downloads must not hold the activity reader's lock.
use super::{field, Manager};
use crate::{
    runtime,
    store::{self, Store},
};
use anyhow::{bail, Context, Result};
use rusqlite::{params, OpenFlags};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path, sync::Mutex};

#[derive(Default, Clone)]
pub struct Sessions {
    core: bool,
    live: HashMap<String, Session>,
}

#[derive(Clone)]
struct Session {
    paused: bool,
    slot: usize,
    stats: Value,
}

impl Manager {
    pub fn sessions(&self) -> Sessions {
        let live = self
            .live
            .iter()
            .map(|(id, session)| {
                let info = Session {
                    paused: session.paused || session.gate.fault().is_some(),
                    slot: session.slot + 1,
                    stats: session.stats.clone(),
                };
                (id.clone(), info)
            })
            .collect();
        Sessions {
            core: self.core.is_some(),
            live,
        }
    }
}

pub struct Activity {
    reader: Mutex<Store>,
    latest: Mutex<Sessions>,
}

pub fn open_reader(root: &Path) -> Result<Store> {
    let root = root.to_owned();
    let db = store::open_database(&root, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(Store { root, db })
}

impl Activity {
    pub fn new(root: &Path) -> Result<Self> {
        Ok(Self {
            reader: Mutex::new(open_reader(root)?),
            latest: Mutex::default(),
        })
    }

    pub fn publish(&self, manager: &Manager) {
        let sessions = manager.sessions();
        *self.latest.lock().unwrap_or_else(|err| err.into_inner()) = sessions;
    }

    pub fn read(&self, op: &str, request: &Value) -> Result<Value> {
        let store = self
            .reader
            .lock()
            .map_err(|_| anyhow::anyhow!("运行记录读取器不可用"))?;
        let transaction = store.db.unchecked_transaction()?;
        let data = self
            .latest
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        let result = data.query(&store, op, request)?;
        transaction.commit()?;
        Ok(result)
    }
}

impl Sessions {
    pub fn query(&self, store: &Store, op: &str, request: &Value) -> Result<Value> {
        let key = request["id"].as_str().unwrap_or("");
        match op {
            "snapshot" => self.snapshot(store, request["includeHistory"].as_bool().unwrap_or(true)),
            "history" => Ok(Value::Array(store.history(field(request, "kind")?, key)?)),
            "metrics" => metrics(store, key),
            _ => bail!("未知的查询"),
        }
    }

    fn snapshot(&self, store: &Store, include_history: bool) -> Result<Value> {
        let mut profiles = vec![];
        for profile in store.profiles()? {
            let mut row = serde_json::to_value(&profile)?;
            let state = match self.live.get(&profile.id) {
                Some(session) => {
                    row["metrics"] = session.stats.clone();
                    row["slot"] = json!(session.slot);
                    if session.paused {
                        "Paused"
                    } else {
                        "Running"
                    }
                }
                None if profile.error.is_empty() => "Stopped",
                None => "Error",
            };
            row["state"] = json!(state);
            profiles.push(row);
        }
        let firefox = runtime::firefox(store)?;
        let mut result = json!({
            "profiles": profiles,
            "appVersion": env!("CARGO_PKG_VERSION"),
            "trash": store.records("SELECT id,json_extract(data,'$.name') AS name,deleted FROM profiles WHERE deleted IS NOT NULL ORDER BY deleted DESC")?,
            "nodes": store.nodes()?,
            "sources": store.sources()?,
            "firefox": firefox.is_file(),
            "firefoxPath": firefox,
            "managed": store.setting("firefox-runtime", "system")? == "managed",
            "geo": store.root.join("runtime/city.mmdb").is_file(),
            "core": self.core,
            "echo": store.setting("echo", runtime::TRACE)?,
            "fallback": store.setting("fallback", runtime::IPIFY)?,
        });
        if include_history {
            result["events"] = Value::Array(store.history("events", "")?);
            result["launches"] = Value::Array(store.history("launches", "")?);
        }
        Ok(result)
    }
}

fn metrics(store: &Store, key: &str) -> Result<Value> {
    const SAMPLES: &str = "SELECT m.ts,m.memory_mb,m.cpu,m.tabs,l.profile FROM metrics m
        JOIN launches l ON m.launch=l.id";
    let (samples, condition) = if key.is_empty() {
        (
            store.records(&format!("{SAMPLES} ORDER BY m.ts DESC LIMIT 200"))?,
            "",
        )
    } else {
        store::valid_id(key)?;
        (
            store.records_with(
                &format!("{SAMPLES} WHERE l.profile=? ORDER BY m.ts DESC LIMIT 200"),
                [key],
            )?,
            "AND profile=?2",
        )
    };
    let mut query = store.db.prepare_cached(&format!(
        "SELECT ready_ms FROM launches WHERE started>=?1 AND ready_ms IS NOT NULL {condition} ORDER BY ready_ms"
    ))?;
    let cutoff = store::now() - 30 * 86400;
    let mut rows = if key.is_empty() {
        query.query([cutoff])?
    } else {
        query.query(params![cutoff, key])?
    };
    let mut times = Vec::<i64>::new();
    while let Some(row) = rows.next()? {
        times.push(row.get(0).context("启动耗时记录无效")?);
    }
    let rank = |percent: usize| times.get((times.len() * percent).div_ceil(100).saturating_sub(1));
    Ok(json!({"samples": samples, "n": times.len(), "p50": rank(50), "p95": rank(95)}))
}
