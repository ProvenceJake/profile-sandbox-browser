//! Queue only a release-matched locale XPI for Firefox's own startup installer.
//! Firefox owns extensions.json and makes the signing / compatibility decision.
use crate::{
    browser::prepare_directory,
    locale_archive,
    proxy::Inbound,
    store::{atomic, private_directory, Store},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::{Duration, Instant},
};

const MAGIC: &[u8] = b"mozLz40\0";
const MAX_STATE: usize = 32 * 1024 * 1024;

// Mozilla's optimized omni.ja has its directory at the front. Look for the
// uncompressed default.locale local header in its startup region, only after
// codesign verified the enclosing application. Never assume an en-US build.
fn bundled_locale(exe: &Path) -> Result<String> {
    let resources = exe
        .parent()
        .and_then(Path::parent)
        .context("Firefox 资源目录缺失")?;
    let mut data = Vec::new();
    File::open(resources.join("Resources/omni.ja"))?
        .take(2 * 1024 * 1024)
        .read_to_end(&mut data)?;
    let name = b"default.locale";
    for (offset, _) in data
        .windows(name.len())
        .enumerate()
        .filter(|(_, w)| *w == name)
    {
        let Some(h) = offset.checked_sub(30).and_then(|i| data.get(i..offset)) else {
            continue;
        };
        if !h.starts_with(b"PK\x03\x04")
            || h[8..10] != [0, 0]
            || h[26..30] != [name.len() as u8, 0, 0, 0]
        {
            continue;
        }
        let size = u32::from_le_bytes(h[22..26].try_into()?) as usize;
        ensure!(
            (2..=37).contains(&size) && h[18..22] == h[22..26],
            "Firefox 内置语言长度异常"
        );
        let start = offset + name.len();
        let locale = std::str::from_utf8(
            data.get(start..start + size)
                .context("Firefox 语言条目不完整")?,
        )?
        .trim();
        ensure!(locale_archive::valid_tag(locale), "Firefox 内置语言无效");
        return Ok(locale.into());
    }
    anyhow::bail!("无法确认 Firefox 内置语言，已阻止出网")
}

fn read(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        f => f.context("无法安全读取 Firefox 语言包状态")?,
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.len() <= limit as u64,
        "Firefox 语言包文件类型、所有者或大小异常"
    );
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len(),
        "读取期间 Firefox 文件发生变化"
    );
    Ok(Some(bytes))
}

fn startup(path: &Path) -> Result<Value> {
    let Some(data) = read(path, MAX_STATE)? else {
        return Ok(json!({}));
    };
    let block = data
        .strip_prefix(MAGIC)
        .context("Firefox 扩展启动文件格式无效")?;
    let size =
        u32::from_le_bytes(block.get(..4).context("扩展启动文件不完整")?.try_into()?) as usize;
    ensure!((1..=MAX_STATE).contains(&size), "Firefox 扩展启动文件过大");
    let plain = lz4_flex::block::decompress(&block[4..], size)?;
    ensure!(plain.len() == size, "Firefox 扩展启动文件长度异常");
    Ok(serde_json::from_slice(&plain)?)
}

fn stage(dir: &Path, id: &str, bytes: &[u8]) -> Result<()> {
    // Recheck the profile lock after the potentially slow download.
    prepare_directory(dir)?;
    let extensions = dir.join("extensions");
    private_directory(&extensions)?;
    let pending = extensions.join("staged");
    private_directory(&pending)?;
    let state = dir.join("addonStartup.json.lz4");
    let mut doc = startup(&state).context("无法读取 Firefox 扩展启动状态，已保留原文件")?;
    let location = doc
        .as_object_mut()
        .context("Firefox 扩展目录索引无效")?
        .entry("app-profile")
        .or_insert_with(|| json!({"path":extensions,"addons":{}}));
    let staged = location
        .as_object_mut()
        .context("Firefox 配置扩展索引无效")?
        .entry("staged")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("Firefox 安装队列无效")?;
    staged.insert(id.into(), json!({"userDisabled":false}));
    let plain = serde_json::to_vec(&doc)?;
    ensure!(plain.len() <= MAX_STATE, "Firefox 扩展启动索引过大");
    let mut out = MAGIC.to_vec();
    out.extend(lz4_flex::compress_prepend_size(&plain));
    ensure!(out.len() <= MAX_STATE, "Firefox 扩展启动索引过大");
    atomic(&pending.join(format!("{id}.xpi")), bytes)?;
    atomic(&state, &out)
}

pub struct Language {
    version: String,
    locale: String,
    digest: Option<String>,
}
impl Language {
    pub fn prepare(
        store: &Store,
        dir: &Path,
        exe: &Path,
        version: &str,
        desired: &str,
        inbound: &Inbound,
    ) -> Result<Self> {
        prepare_directory(dir)?;
        let bundled = bundled_locale(exe)?;
        if desired.eq_ignore_ascii_case(&bundled) {
            return Ok(Self {
                version: version.into(),
                locale: bundled,
                digest: None,
            });
        }
        private_directory(&dir.join("extensions"))?;
        if let Some((locale, digest)) = locale_archive::cached_digest(store, version, desired)? {
            let installed = Self {
                version: version.into(),
                locale,
                digest: Some(digest),
            };
            if installed.active(dir)? {
                return Ok(installed);
            }
        }
        let pack = locale_archive::obtain(store, version, desired, inbound.proxy()?)?;
        let language = Self {
            version: version.into(),
            locale: pack.locale,
            digest: Some(pack.digest),
        };
        stage(dir, &language.id(), &pack.bytes)?;
        Ok(language)
    }

    fn id(&self) -> String {
        format!("langpack-{}@firefox.mozilla.org", self.locale)
    }
    pub fn current(&self, dir: &Path, version: &str) -> Result<bool> {
        Ok(self.version == version && self.active(dir)?)
    }
    fn active(&self, dir: &Path) -> Result<bool> {
        let Some(digest) = &self.digest else {
            return Ok(true);
        };
        let id = self.id();
        let name = format!("{id}.xpi");
        let ext = dir.join("extensions");
        if ext.join("staged").join(&name).try_exists()? {
            return Ok(false);
        }
        // The extension database can report active before Firefox saves the
        // next-start registry. Closing a preparation window then loses the locale.
        let index = startup(&dir.join("addonStartup.json.lz4"))?;
        let profile = &index["app-profile"];
        let entry = &profile["addons"][&id];
        if !profile["staged"][&id].is_null()
            || entry["type"] != "locale"
            || entry["enabled"] != true
            || entry["path"] != name
            || !matches!(entry["signedState"].as_i64(), Some(2..=4))
            || entry["blocklistState"] != 0
            || !entry["version"].is_string()
        {
            return Ok(false);
        }
        let Some(data) = read(&dir.join("extensions.json"), MAX_STATE)? else {
            return Ok(false);
        };
        let state: Value = serde_json::from_slice(&data).context("Firefox 扩展状态无法解析")?;
        let Some(addon) = state["addons"].as_array().and_then(|list| {
            list.iter()
                .find(|a| a["id"] == id && a["location"] == "app-profile")
        }) else {
            return Ok(false);
        };
        if addon["type"] != "locale"
            || addon["active"] != true
            || addon["visible"] != true
            || addon["version"] != entry["version"]
            || addon["signedState"] != entry["signedState"]
            || !matches!(addon["signedState"].as_i64(), Some(2..=4))
            || addon["blocklistState"] != 0
            || [
                "userDisabled",
                "appDisabled",
                "softDisabled",
                "embedderDisabled",
            ]
            .iter()
            .any(|k| addon[k] != false)
            || addon["pendingUninstall"] == true
        {
            return Ok(false);
        }
        let file = ext.join(name);
        let Some(bytes) = read(&file, locale_archive::XPI_LIMIT)? else {
            return Ok(false);
        };
        let reported = Path::new(addon["path"].as_str().context("语言包安装位置缺失")?);
        // A copied profile may still name its old absolute directory.
        // An absent path requires restaging, never an affirmative check.
        let reported = match fs::canonicalize(reported) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            path => path?,
        };
        Ok(
            reported == fs::canonicalize(file)?
                && format!("{:x}", Sha256::digest(bytes)) == *digest,
        )
    }
    pub fn verify(&self, dir: &Path) -> Result<()> {
        // Firefox flushes its extension database asynchronously on first install.
        let deadline = Instant::now() + Duration::from_secs(4);
        while !self.active(dir)? {
            ensure!(
                Instant::now() < deadline,
                "Firefox {} 未确认 {} 官方语言包已签名并启用，已阻止出网",
                self.version,
                self.locale
            );
            std::thread::sleep(Duration::from_millis(125));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn write_registry(dir: &Path, value: Value) -> Result<()> {
        let mut data = MAGIC.to_vec();
        data.extend(lz4_flex::compress_prepend_size(&serde_json::to_vec(
            &value,
        )?));
        atomic(&dir.join("addonStartup.json.lz4"), &data)
    }

    #[test]
    fn staging_preserves_unrelated_addons_and_does_not_write_firefox_trust() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("firefox");
        prepare_directory(&dir)?;
        let other = json!({"custom":{"keep":true}});
        write_registry(
            &dir,
            json!({"app-profile":{"addons":other,"staged":{"another":{}}},"app-system-defaults":other}),
        )?;
        let id = "langpack-en-GB@firefox.mozilla.org";
        stage(&dir, id, b"one")?;
        stage(&dir, id, b"two")?;
        let doc = startup(&dir.join("addonStartup.json.lz4"))?;
        assert_eq!(doc["app-profile"]["addons"], other);
        assert_eq!(doc["app-system-defaults"], other);
        assert_eq!(doc["app-profile"]["staged"]["another"], json!({}));
        assert_eq!(
            doc["app-profile"]["staged"][id],
            json!({"userDisabled":false})
        );
        assert!(!dir.join("extensions.json").exists());
        assert_eq!(
            fs::read(dir.join(format!("extensions/staged/{id}.xpi")))?,
            b"two"
        );
        Ok(())
    }

    #[test]
    fn invalid_or_redirected_startup_state_remains_untouched() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("firefox");
        prepare_directory(&dir)?;
        let state = dir.join("addonStartup.json.lz4");
        for data in [b"invalid".as_slice(), b"mozLz40\0\xff\xff\xff\xff"] {
            fs::write(&state, data)?;
            assert!(stage(&dir, "test", b"untrusted").is_err());
            assert_eq!(fs::read(&state)?, data);
        }
        fs::remove_file(&state)?;
        symlink(root.path().join("absent"), &state)?;
        assert!(stage(&dir, "test", b"untrusted").is_err());
        assert!(!dir.join("extensions/staged/test.xpi").exists());
        Ok(())
    }

    #[test]
    fn requires_two_matching_enabled_records_and_release_bytes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let bytes = b"original";
        let lang = Language {
            version: "162.0".into(),
            locale: "en-GB".into(),
            digest: Some(format!("{:x}", Sha256::digest(bytes))),
        };
        let id = lang.id();
        let name = format!("{id}.xpi");
        let path = dir.join("extensions").join(&name);
        private_directory(path.parent().unwrap())?;
        atomic(&path, bytes)?;
        let addon = json!({"id":id,"type":"locale","location":"app-profile","visible":true,"active":true,
            "userDisabled":false,"appDisabled":false,"embedderDisabled":false,"softDisabled":false,
            "blocklistState":0,"signedState":2,"version":"162.0.1","path":path});
        let write_db = |record: &Value| -> Result<()> {
            atomic(
                &dir.join("extensions.json"),
                &serde_json::to_vec(&json!({"addons":[record]}))?,
            )
        };
        write_db(&addon)?;
        assert!(!lang.active(dir)?);
        let mut doc = json!({"app-profile":{"addons":{(id.clone()):{"type":"locale","path":name,"blocklistState":0,"enabled":true,"signedState":2,"version":"162.0.1"}}}});
        write_registry(dir, doc.clone())?;
        assert!(lang.current(dir, "162.0")?);
        assert!(!lang.current(dir, "162.0.1")?);
        for (key, value) in [
            ("active", json!(false)),
            ("path", json!(dir.join("moved.xpi"))),
            ("userDisabled", json!(true)),
            ("signedState", json!(0)),
            ("blocklistState", json!(1)),
            ("version", json!("161.0.1")),
        ] {
            let mut changed = addon.clone();
            changed[key] = value;
            write_db(&changed)?;
            assert!(!lang.active(dir)?);
        }
        write_db(&addon)?;
        doc["app-profile"]["addons"][&id]["enabled"] = json!(false);
        write_registry(dir, doc.clone())?;
        assert!(!lang.active(dir)?);
        doc["app-profile"]["addons"][&id]["enabled"] = json!(true);
        write_registry(dir, doc)?;
        atomic(&path, b"tampered")?;
        assert!(!lang.active(dir)?);
        Ok(())
    }
}
