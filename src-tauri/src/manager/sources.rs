//! Fetch subscriptions before entering the manager lock. Check the keychain
//! reference again at commit time so a slow download cannot revive an old node.
use super::{field, Manager};
use crate::store::{self, NodeImport, Store};
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::{json, Value};

enum SourceChange {
    Remove,
    Import(NodeImport),
}

pub struct PreparedSource {
    id: String,
    previous: Option<String>,
    change: SourceChange,
}

impl PreparedSource {
    pub fn prepare(store: &Store, op: &str, request: &Value) -> Result<Self> {
        let key = request["id"].as_str().unwrap_or("");
        let id = if key.is_empty() && op == "source" {
            store::id()
        } else {
            store::valid_id(key)?.to_owned()
        };
        let (previous, change) = match op {
            "refresh" => {
                let (name, url, previous) = store.refresh_info(&id)?;
                let body = store::fetch_source(&url)?;
                (
                    Some(previous),
                    SourceChange::Import(NodeImport::parse(&id, &name, Some(&url), &body)?),
                )
            }
            "source" => {
                let previous = store.source_secret(&id)?;
                let name = store::name(field(request, "name")?)?;
                let url = request["url"].as_str().filter(|s| !s.trim().is_empty());
                let downloaded;
                let body = match url {
                    Some(address) => {
                        downloaded = store::fetch_source(address)?;
                        &downloaded
                    }
                    None => field(request, "yaml")?,
                };
                (
                    previous,
                    SourceChange::Import(NodeImport::parse(&id, &name, url, body)?),
                )
            }
            "removeSource" => (store.source_secret(&id)?, SourceChange::Remove),
            _ => bail!("未知的节点操作"),
        };
        Ok(Self {
            id,
            previous,
            change,
        })
    }
}

impl Manager {
    pub fn apply_source(&mut self, update: PreparedSource) -> Result<Value> {
        let PreparedSource {
            id,
            previous,
            change,
        } = update;
        ensure!(
            self.store.source_secret(&id)? == previous,
            "来源已被更新，请重新操作"
        );
        let mut affected = Vec::new();
        for key in self.live.keys() {
            let profile = self.store.profile(key)?;
            let belongs: bool = self.store.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM nodes WHERE id=? AND source=?)",
                [&profile.node, &id],
                |row| row.get(0),
            )?;
            if belongs {
                affected.push(key.clone());
            }
        }
        match change {
            SourceChange::Import(import) => self.store.import(&id, import)?,
            SourceChange::Remove => self.store.remove_source(&id)?,
        }
        for key in &affected {
            if let Some(live) = self.live.get_mut(key) {
                live.gate.close();
                live.paused = true;
            }
        }
        if let Some(core) = &self.core {
            let empty: bool =
                self.store
                    .db
                    .query_row("SELECT NOT EXISTS(SELECT 1 FROM nodes)", [], |row| {
                        row.get(0)
                    })?;
            if empty {
                self.shutdown();
            } else if let Err(error) = core.refresh(&self.store) {
                self.shutdown();
                bail!("节点已保存。内核刷新失败，已关闭会话：{error}")
            }
        }
        for key in affected {
            let profile = self.store.profile(&key)?;
            if !self.store.has_node(&profile.node)? {
                self.end(&key, "绑定节点已从来源移除");
                self.record_error(&key, &anyhow!("绑定节点已移除，请重新选择"));
            } else if let Err(error) = self.transition(&key, &profile.node, "", "", false) {
                self.end(&key, "更新后校验失败");
                self.record_error(&key, &error);
            }
        }
        Ok(json!({"ok": true}))
    }
}
