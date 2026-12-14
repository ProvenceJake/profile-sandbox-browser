use crate::store::{checked_url, Environment, Store};
use anyhow::{anyhow, ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
    time::Duration,
};

pub const TRACE: &str = "https://www.cloudflare.com/cdn-cgi/trace";
pub const IPIFY: &str = "https://api64.ipify.org";
pub const FIREFOX_VERSION: &str = "161.0.1";
const SYSTEM_FIREFOX: &str = "/Applications/Firefox.app/Contents/MacOS/firefox";
const FIREFOX_REL: &str = "Firefox.app/Contents/MacOS/firefox";
pub fn firefox(store: &Store) -> Result<PathBuf> {
    let installed = store
        .root
        .join("runtime")
        .join(FIREFOX_VERSION)
        .join(FIREFOX_REL);
    let user = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|root| root.join("Applications").join(FIREFOX_REL));
    let system = [Some(PathBuf::from(SYSTEM_FIREFOX)), user]
        .into_iter()
        .flatten()
        .find(|p| p.is_file());
    if installed.is_file()
        && (system.is_none() || store.setting("firefox-runtime", "system")? == "managed")
    {
        Ok(installed)
    } else {
        Ok(system.unwrap_or_else(|| SYSTEM_FIREFOX.into()))
    }
}
pub fn engine() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let bundled = exe.parent().context("运行时目录无效")?.join("mihomo");
    if bundled.is_file() {
        return Ok(bundled);
    }

    anyhow::bail!("应用包缺少 Mihomo，请重新安装")
}
fn fetch(url: &str, digest: &str, dir: &Path, max: u64) -> Result<tempfile::NamedTempFile> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()?;
    let mut reader = client
        .get(url)
        .send()
        .map_err(|_| anyhow!("运行时下载连接失败"))?;
    ensure!(
        reader.status() == reqwest::StatusCode::OK,
        "运行时下载失败（HTTP {}）",
        reader.status().as_u16()
    );
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 65536];
    let mut count = 0;
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|_| anyhow!("运行时下载中断"))?;
        if n == 0 {
            break;
        }
        count += n as u64;
        ensure!(count <= max, "下载超过预期限额");
        hasher.update(&buffer[..n]);
        tmp.write_all(&buffer[..n])?;
    }
    ensure!(
        format!("{:x}", hasher.finalize()) == digest,
        "下载文件校验失败"
    );
    tmp.flush()?;
    Ok(tmp)
}
pub fn install_geo(root: &Path) -> Result<()> {
    let dir = root.join("runtime");
    let archive = fetch(
        "https://download.db-ip.com/free/dbip-city-lite-2026-11.mmdb.gz",
        "b69c625515f636ac92112b71df26bb92a5748f648c79bad124ecd9ba1c97bf4a",
        &dir,
        160_000_000,
    )?;
    let mut target = tempfile::NamedTempFile::new_in(&dir)?;
    io::copy(
        &mut flate2::read::GzDecoder::new(File::open(archive.path())?),
        &mut target,
    )?;
    maxminddb::Reader::open_mmap(target.path())?;
    target.persist(dir.join("city.mmdb"))?;
    Ok(())
}
pub fn install_firefox(root: &Path) -> Result<()> {
    let dir = root.join("runtime");
    let dest = dir.join(FIREFOX_VERSION);
    if dest.join(FIREFOX_REL).is_file() {
        verify_firefox(&dest.join(FIREFOX_REL))?;
        return Ok(());
    }
    let archive = fetch(
        "https://archive.mozilla.org/pub/firefox/releases/161.0.1/mac/en-US/Firefox%20161.0.1.dmg",
        "ca0d765e5c4bbf95015aafedafcbfb3a5dfd610cbf3287d84f84e82812e48956",
        &dir,
        450_000_000,
    )?;
    install_image(archive.path(), &dir, &dest)
}
fn install_image(archive: &Path, dir: &Path, dest: &Path) -> Result<()> {
    let stage = tempfile::tempdir_in(dir)?;
    let mount = tempfile::tempdir_in(dir)?;
    ensure!(
        Command::new("/usr/bin/hdiutil")
            .args(["attach", "-readonly", "-nobrowse", "-mountpoint"])
            .arg(mount.path())
            .arg(archive)
            .output()?
            .status
            .success(),
        "无法挂载 Firefox 安装映像"
    );
    let copied = Command::new("/usr/bin/ditto")
        .args(["--norsrc", "--noextattr"])
        .arg(mount.path().join("Firefox.app"))
        .arg(stage.path().join("Firefox.app"))
        .output();
    let detached = Command::new("/usr/bin/hdiutil")
        .arg("detach")
        .arg(mount.path())
        .output()?;
    if !detached.status.success() {
        Command::new("/usr/bin/hdiutil")
            .args(["detach", "-force"])
            .arg(mount.path())
            .output()?
            .status
            .success()
            .then_some(())
            .context("只读安装映像未能卸载")?;
    }
    ensure!(copied?.status.success(), "复制 Firefox 失败");
    ensure!(
        verify_firefox(&stage.path().join(FIREFOX_REL))? == FIREFOX_VERSION,
        "浏览器版本与签名清单不一致"
    );
    fs::rename(stage.path(), dest)?;
    Ok(())
}
pub fn verify_firefox(binary: &Path) -> Result<String> {
    let app = binary
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .context("Firefox 应用包缺失")?;
    ensure!(
        Command::new("/usr/bin/codesign")
            .args([
                "--verify",
                "--strict",
                "-R",
                "=anchor apple generic and certificate leaf[subject.OU] = \"43AQ936H96\" and identifier \"org.mozilla.firefox\""
            ])
            .arg(app)
            .output()?
            .status
            .success(),
        "Firefox 签名验证失败"
    );
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"))
        .output()?;
    ensure!(output.status.success(), "读取 Firefox 版本失败");
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
pub fn version(v: &str) -> Result<Vec<u32>> {
    v.split('.').map(|s| Ok(s.parse()?)).collect()
}

// Reading one byte beyond the cap distinguishes a complete response from a
// truncated prefix that happens to contain a valid address or JSON document.
pub(crate) fn read_response(
    status: reqwest::StatusCode,
    reader: impl Read,
    limit: usize,
) -> Result<Vec<u8>> {
    ensure!(
        status == reqwest::StatusCode::OK,
        "服务响应异常（HTTP {}）",
        status.as_u16()
    );
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("服务响应读取失败"))?;
    ensure!(bytes.len() <= limit, "服务响应过大");
    Ok(bytes)
}

#[derive(Deserialize)]
struct Echo {
    ip: String,
    // Some JSON providers use "loc" for coordinates, not a country code.
    #[serde(default)]
    country: Option<String>,
}

fn parse_echo(raw: &str) -> Result<Echo> {
    let text = raw.trim();
    if text.starts_with('{') {
        // Typed deserialization rejects repeated keys instead of silently
        // accepting the last IP or country in the response.
        return serde_json::from_str(text).map_err(|_| anyhow!("回显 JSON 格式无效"));
    }
    if !text.contains('=') {
        return Ok(Echo {
            ip: text.into(),
            country: None,
        });
    }
    let mut ip = None;
    let mut country = None;
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let (key, value) = line.split_once('=').context("回显格式无效")?;
        match key.trim() {
            "ip" => ensure!(ip.replace(value).is_none(), "回显中包含多个 IP"),
            "loc" | "country" => ensure!(country.replace(value).is_none(), "回显中包含多个地区"),
            _ => {}
        }
    }
    Ok(Echo {
        ip: ip.context("回显缺少 IP")?.into(),
        country: country.map(str::to_owned),
    })
}

pub fn extract(raw: &str) -> Result<(IpAddr, String)> {
    let echo = parse_echo(raw)?;
    let addr = echo
        .ip
        .trim()
        .parse::<IpAddr>()
        .context("回显未返回有效 IP")?;
    let cc = echo.country.as_deref().unwrap_or("").trim();
    ensure!(
        cc.is_empty() || (cc.len() == 2 && cc.bytes().all(|b| b.is_ascii_alphabetic())),
        "回显地区代码无效"
    );
    let public = match addr {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && a != 0
                && a < 224
                && !(a == 100 && (64..=127).contains(&b))
                && !(a == 198 && matches!(b, 18 | 19))
                && !(a == 192 && b == 0 && c == 0)
        }
        IpAddr::V6(v) => {
            let h = v.segments();
            h[0] & 0xe000 == 0x2000 && !(h[0] == 0x2001 && h[1] == 0xdb8)
        }
    };
    ensure!(public, "回显未返回公网地址");
    Ok((addr, cc.to_ascii_uppercase()))
}
/// Bind the client to a single verified slot. Every check needs a fresh
/// connection so a reused keep-alive cannot mask a changed egress address.
pub struct ExitProbe {
    client: reqwest::Client,
    endpoints: Vec<url::Url>,
}

impl ExitProbe {
    pub fn new(store: &Store, proxy: reqwest::Proxy) -> Result<Self> {
        let mut endpoints = vec![checked_url(&store.setting("echo", TRACE)?)?];
        let fallback = store.setting("fallback", IPIFY)?;
        if !fallback.is_empty() {
            endpoints.push(checked_url(&fallback)?);
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .proxy(proxy)
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .context("无法创建出口校验客户端")?;
        Ok(Self { client, endpoints })
    }

    async fn request(&self, endpoint: &url::Url) -> Result<(IpAddr, String)> {
        const LIMIT: usize = 16 * 1024;
        let mut response = self.client.get(endpoint.clone()).send().await?;
        ensure!(response.status() == reqwest::StatusCode::OK, "回显状态异常");
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(chunk.len() <= LIMIT - body.len(), "回显过大");
            body.extend_from_slice(&chunk);
        }
        extract(std::str::from_utf8(&body)?)
    }

    pub async fn check(&self) -> Result<(IpAddr, String)> {
        for endpoint in &self.endpoints {
            if let Ok(result) = self.request(endpoint).await {
                return Ok(result);
            }
        }
        // Do not pass reqwest errors containing the endpoint to logs or UI.
        Err(anyhow!("节点出口校验失败，已阻止浏览器出网"))
    }
}
pub fn locate(store: &Store, ip: IpAddr) -> Result<(Environment, String)> {
    let db = maxminddb::Reader::open_mmap(store.root.join("runtime/city.mmdb"))
        .context("请先在运行时页面下载离线城市库，或选择手动环境")?;
    let row: Value = db
        .lookup(ip)?
        .context("离线库未收录该地址，请使用手动环境")?;
    let country = row["country"]["iso_code"]
        .as_str()
        .context("缺少出口国家")?;
    let lat = row["location"]["latitude"]
        .as_f64()
        .context("缺少出口纬度")?;
    let lng = row["location"]["longitude"]
        .as_f64()
        .context("缺少出口经度")?;
    static ZONES: LazyLock<tzf_rs::EmbeddedFinder> = LazyLock::new(tzf_rs::EmbeddedFinder::new);
    static LANGS: LazyLock<Value> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../resources/locales.json")).unwrap()
    });
    let zone = ZONES.get_tz_name(lng, lat);
    let locale = LANGS[country]
        .as_str()
        .context("无法推导当地语言，请使用手动环境")?;
    let env = Environment {
        zone: zone.into(),
        locale: locale.into(),
        lat,
        lng,
    };
    env.validate()?;
    Ok((env, country.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_require_complete_successful_bodies() -> Result<()> {
        use reqwest::StatusCode;
        let ip = b"8.8.8.8";
        assert_eq!(read_response(StatusCode::OK, &ip[..], ip.len())?, ip);
        assert!(read_response(StatusCode::OK, &b"8.8.8.8!"[..], ip.len()).is_err());
        for status in [
            StatusCode::FOUND,
            StatusCode::NOT_MODIFIED,
            StatusCode::PARTIAL_CONTENT,
            StatusCode::PROXY_AUTHENTICATION_REQUIRED,
        ] {
            assert!(read_response(status, &ip[..], ip.len()).is_err());
        }
        Ok(())
    }

    #[test]
    fn exit_echo_must_identify_one_public_address() -> Result<()> {
        assert_eq!(extract(" 9.9.9.9\n")?, ("9.9.9.9".parse()?, String::new()));
        assert_eq!(
            extract("fl=abc\nip=9.9.9.9\nloc=us\n")?,
            ("9.9.9.9".parse()?, "US".into())
        );
        assert_eq!(
            extract(r#"{"ip":"2606:4700:4700::1111","country":"GB"}"#)?.1,
            "GB"
        );
        assert_eq!(
            extract(r#"{"ip":"9.9.9.9","country":"GB","loc":"51.5,0.1"}"#)?.1,
            "GB"
        );
        for invalid in [
            "ip=9.9.9.9\nip=8.8.8.8",
            "ip=9.9.9.9\nloc=US\nloc=GB",
            "ip=9.9.9.9\n8.8.8.8",
            "ip=9.9.9.9\nloc=<token>",
            r#"{"ip":"8.8.8.8","ip":"9.9.9.9"}"#,
            r#"{"ip":"8.8.8.8","country":"US","country":"GB"}"#,
            "127.0.0.1",
            "::1",
            "192.0.2.1",
        ] {
            assert!(extract(invalid).is_err(), "{invalid}");
        }
        Ok(())
    }
    #[test]
    #[ignore = "requires the pinned Firefox DMG"]
    fn signed_install_image() -> Result<()> {
        let image = std::env::var("HARBOR_TEST_DMG")?;
        let stage = tempfile::tempdir()?;
        let target = stage.path().join(FIREFOX_VERSION);
        install_image(Path::new(&image), stage.path(), &target)?;
        assert_eq!(verify_firefox(&target.join(FIREFOX_REL))?, FIREFOX_VERSION);
        Ok(())
    }
}
