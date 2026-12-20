//! Mozilla's release manifest is the source of both the filename and digest.
//! Keep its small mac/xpi subset in SQLite, separate from the disposable XPI cache.
use crate::{
    runtime::read_response,
    store::{atomic, private_directory, Store},
};
use anyhow::{anyhow, ensure, Context, Result};
use reqwest::{blocking::Client, redirect::Policy, Proxy};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};

const SUMS_LIMIT: usize = 4 * 1024 * 1024;
pub(crate) const XPI_LIMIT: usize = 8 * 1024 * 1024;
type Index = BTreeMap<String, String>;

pub struct Pack {
    pub locale: String,
    pub bytes: Vec<u8>,
    pub digest: String,
}

pub(crate) fn valid_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let language = parts.next().unwrap_or_default();
    tag.len() <= 35
        && (2..=8).contains(&language.len())
        && language.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|s| (1..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn index_key(version: &str, locale: &str) -> Result<String> {
    ensure!(
        (2..=4).contains(&version.split('.').count())
            && version
                .split('.')
                .all(|s| (1..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())),
        "无法匹配此 Firefox 版本的官方语言包"
    );
    ensure!(valid_tag(locale), "语言包标签无效");
    Ok(format!("langpacks.sha256.{version}"))
}

fn parse_index(body: &[u8]) -> Result<Index> {
    let mut index = Index::new();
    let mut names = HashSet::new();
    for line in std::str::from_utf8(body)
        .context("Mozilla 校验清单编码无效")?
        .lines()
    {
        let Some((sum, path)) = line.split_once("  ") else {
            continue;
        };
        let Some(name) = path
            .strip_prefix("mac/xpi/")
            .and_then(|s| s.strip_suffix(".xpi"))
        else {
            continue;
        };
        ensure!(
            valid_tag(name)
                && names.insert(name.to_ascii_lowercase())
                && sum.len() == 64
                && sum.bytes().all(|b| b.is_ascii_hexdigit()),
            "Mozilla 语言包校验清单含无效或重复条目"
        );
        index.insert(name.to_owned(), sum.to_ascii_lowercase());
    }
    ensure!(!index.is_empty(), "Mozilla 校验清单缺少 macOS 语言包");
    Ok(index)
}

// A base language pack can provide translations. The caller must still check
// the original region-specific Intl locales in both the page and its Worker.
fn resolve(index: &Index, version: &str, locale: &str) -> Result<(String, String)> {
    let find = |tag: &str| {
        index
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(tag))
    };
    let (name, sum) = find(locale)
        .or_else(|| {
            if locale.eq_ignore_ascii_case("ja-JP") {
                find("ja-JP-mac")
            } else {
                None
            }
        })
        .or_else(|| {
            locale
                .split_once('-')
                .and_then(|(language, _)| find(language))
        })
        .with_context(|| {
            format!("Firefox {version} 没有适用于 {locale} 的官方 macOS 语言包，已阻止出网")
        })?;
    ensure!(
        valid_tag(name) && sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()),
        "语言包校验记录无效"
    );
    Ok((name.clone(), sum.to_ascii_lowercase()))
}

pub fn cached_digest(
    store: &Store,
    version: &str,
    locale: &str,
) -> Result<Option<(String, String)>> {
    let saved = store.setting(&index_key(version, locale)?, "")?;
    if saved.is_empty() {
        return Ok(None);
    }
    ensure!(saved.len() <= 128 * 1024, "语言包索引过大");
    let index: Index = serde_json::from_str(&saved).context("语言包校验索引损坏")?;
    resolve(&index, version, locale).map(Some)
}

fn cached_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result.context("无法安全读取语言包缓存")?,
    };
    let stat = file.metadata()?;
    ensure!(
        stat.is_file()
            && stat.nlink() == 1
            && stat.uid() == unsafe { libc::geteuid() }
            && stat.mode() & 0o077 == 0
            && stat.len() <= XPI_LIMIT as u64,
        "语言包缓存类型、权限或大小异常"
    );
    let mut data = Vec::with_capacity(stat.len() as usize);
    file.take(XPI_LIMIT as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 == stat.len(), "读取时语言包缓存发生变化");
    Ok(Some(data))
}

fn obtain_with(
    store: &Store,
    version: &str,
    locale: &str,
    mut download: impl FnMut(&str, usize) -> Result<Vec<u8>>,
) -> Result<Pack> {
    let (name, digest) = match cached_digest(store, version, locale)? {
        Some(found) => found,
        None => {
            let index = parse_index(&download("SHA256SUMS", SUMS_LIMIT)?)?;
            let found = resolve(&index, version, locale)?;
            store.setting_set(
                &index_key(version, locale)?,
                &serde_json::to_string(&index)?,
            )?;
            found
        }
    };
    let mut dir = store.root.clone();
    for component in ["runtime", "langpacks", version] {
        dir.push(component);
        private_directory(&dir).context("无法安全打开语言包目录")?;
    }
    let path = dir.join(format!("{name}.xpi"));
    let (bytes, cached) = match cached_bytes(&path)? {
        Some(data) => (data, true),
        None => (download(&format!("mac/xpi/{name}.xpi"), XPI_LIMIT)?, false),
    };
    if !bytes.starts_with(b"PK\x03\x04") || format!("{:x}", Sha256::digest(&bytes)) != digest {
        if cached {
            // Fail this launch. Allow a fresh download on the next explicit retry.
            let _ = fs::remove_file(&path);
        }
        anyhow::bail!("Firefox {version} 的 {name} 语言包校验失败，已阻止出网，请重试");
    }
    if !cached {
        atomic(&path, &bytes).context("无法保存已校验的语言包")?;
    }
    Ok(Pack {
        locale: name,
        bytes,
        digest,
    })
}

pub fn obtain(store: &Store, version: &str, locale: &str, proxy: Proxy) -> Result<Pack> {
    // Reuse the TLS client for both downloads and never build it on a cache hit.
    let mut client = None;
    obtain_with(store, version, locale, |relative, limit| {
        let client = match &client {
            Some(c) => c,
            None => client.insert(
                Client::builder()
                    .no_proxy()
                    .proxy(proxy.clone())
                    .https_only(true)
                    .redirect(Policy::none())
                    .connect_timeout(Duration::from_secs(6))
                    .timeout(Duration::from_secs(20))
                    .build()
                    .context("无法初始化语言包下载")?,
            ),
        };
        let url = format!("https://archive.mozilla.org/pub/firefox/releases/{version}/{relative}");
        let response = client.get(url).send().map_err(|_| {
            anyhow!("无法通过所选节点获取 Firefox {version} 的 {locale} 语言包或清单")
        })?;
        read_response(response.status(), response, limit)
            .with_context(|| format!("Firefox {version} 的 {locale} 语言包服务响应异常"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        os::unix::fs::symlink,
        thread,
        time::Instant,
    };

    const XPI: &[u8] = b"PK\x03\x04test";

    fn manifest() -> Vec<u8> {
        let digest = format!("{:x}", Sha256::digest(XPI));
        ["en-GB", "en-CA", "ms", "de", "ja-JP-mac", "pt", "pt-BR"]
            .iter()
            .map(|locale| format!("{digest}  mac/xpi/{locale}.xpi\n"))
            .collect::<String>()
            .into_bytes()
    }

    #[test]
    fn package_names_are_versioned_and_never_cross_regions() -> Result<()> {
        let index = parse_index(&manifest())?;
        for (input, name) in [
            ("en-gb", "en-GB"),
            ("ms-MY", "ms"),
            ("de-DE", "de"),
            ("ja-JP", "ja-JP-mac"),
            ("pt-BR", "pt-BR"),
        ] {
            assert_eq!(resolve(&index, "162.0", input)?.0, name);
        }
        assert!(resolve(&index, "162.0", "en-AU").is_err());
        for (version, language) in [
            ("../162.0", "en-GB"),
            ("162.0?x", "en-GB"),
            ("162.0", "../en-GB"),
            ("162.0", "en--GB"),
            ("162.0", "en/GB"),
        ] {
            assert!(index_key(version, language).is_err());
        }
        Ok(())
    }

    #[test]
    fn manifest_rejects_invalid_hashes_and_ambiguous_names() {
        assert!(parse_index(b"bad  mac/xpi/en-GB.xpi").is_err());
        let digest = "a".repeat(64);
        for name in ["en-GB", "EN-gb", "../en-GB"] {
            let mut bytes = manifest();
            bytes.extend(format!("{digest}  mac/xpi/{name}.xpi\n").bytes());
            assert!(parse_index(&bytes).is_err());
        }
        assert!(parse_index(format!("{digest}  win64/xpi/en-GB.xpi").as_bytes()).is_err());
    }

    #[test]
    fn cache_checks_the_pinned_hash_on_every_use_and_upgrades_separately() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::open(tmp.path().to_owned())?;
        let path = tmp.path().join("runtime/langpacks/162.0/en-GB.xpi");
        let mut requested = Vec::new();
        let pack = obtain_with(&store, "162.0", "en-GB", |path, _| {
            requested.push(path.to_owned());
            Ok(if path == "SHA256SUMS" {
                manifest()
            } else {
                XPI.to_vec()
            })
        })?;
        assert_eq!(requested, ["SHA256SUMS", "mac/xpi/en-GB.xpi"]);
        assert_eq!(pack.bytes, XPI);
        assert_eq!(path.metadata()?.mode() & 0o777, 0o600);
        assert_eq!(path.parent().unwrap().metadata()?.mode() & 0o777, 0o700);
        assert_eq!(
            cached_digest(&store, "162.0", "en-GB")?,
            Some((pack.locale, pack.digest))
        );
        assert!(cached_digest(&store, "162.0.1", "en-GB")?.is_none());
        let no_download = |_: &str, _: usize| -> Result<Vec<u8>> { panic!("unexpected download") };
        assert_eq!(
            obtain_with(&store, "162.0", "en-GB", no_download)?.bytes,
            XPI
        );
        atomic(&path, b"PK\x03\x04tampered")?;
        assert!(obtain_with(&store, "162.0", "en-GB", no_download).is_err());
        assert!(!path.exists());
        assert!(obtain_with(&store, "162.0", "en-GB", |_, _| Ok(
            b"PK\x03\x04wrong".to_vec()
        ))
        .is_err());
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn cache_rejects_redirected_directories_files_and_excess_size() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::open(tmp.path().to_owned())?;
        let other = tempfile::tempdir()?;
        let cache = tmp.path().join("runtime/langpacks");
        symlink(other.path(), &cache)?;
        assert!(obtain_with(&store, "162.0", "en-GB", |_, _| Ok(manifest())).is_err());
        assert!(!other.path().join("162.0").exists());
        let path = other.path().join("pack");
        atomic(&path, XPI)?;
        let link = other.path().join("alias");
        symlink(&path, &link)?;
        assert!(cached_bytes(&link).is_err());
        fs::OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_len(XPI_LIMIT as u64 + 1)?;
        assert!(cached_bytes(&path).is_err());
        Ok(())
    }

    #[test]
    fn a_rejected_proxy_cannot_create_a_trusted_manifest() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::open(tmp.path().to_owned())?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let proxy = Proxy::all(format!("http://{}", listener.local_addr()?))?;
        listener.set_nonblocking(true)?;
        let incoming = thread::spawn(move || -> Result<String> {
            let end = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < end => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request)?;
            stream.write_all(
                b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n",
            )?;
            Ok(request)
        });
        assert!(obtain(&store, "162.0", "en-GB", proxy).is_err());
        assert!(incoming
            .join()
            .unwrap()?
            .starts_with("CONNECT archive.mozilla.org:443 "));
        assert!(cached_digest(&store, "162.0", "en-GB")?.is_none());
        Ok(())
    }
}
