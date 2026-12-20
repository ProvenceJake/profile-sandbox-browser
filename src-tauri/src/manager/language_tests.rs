use super::*;
use std::os::unix::fs::symlink;

fn prepare(m: &mut Manager, fields: Value) -> Result<Value> {
    let profile = m.save_profile(&fields)?;
    m.prepare_created(&profile, Ok(()))
}

#[test]
fn delayed_runtime_setup_cannot_overwrite_newer_profile_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut manager = Manager::new(
        Store::open(root.path().into())?,
        std::sync::mpsc::channel().0,
        PathBuf::new(),
    )?;
    let id = store::id();
    let mut p = Profile {
        id: id.clone(),
        name: "original".into(),
        node: store::id(),
        auto: true,
        env: Default::default(),
        ip: String::new(),
        country: String::new(),
        error: String::new(),
        version: String::new(),
        expected_ip: None,
        used: 0,
    };
    manager.store.save(&p)?;
    let failed = manager.prepare_created(&p, Err(anyhow!("offline")))?;
    assert_eq!(failed["prepared"], false);
    assert_eq!(manager.store.profile(&id)?.error, "offline");
    p.name = "edited".into();
    manager.store.save(&p)?;
    let mut old = p.clone();
    old.name = "original".into();
    let stale = manager.prepare_created(&old, Err(anyhow!("stale")))?;
    assert_eq!(stale["prepared"], false);
    assert!(manager.store.profile(&id)? == p);
    Ok(())
}

// The public test addresses are only lookup keys. Browser traffic stays
// inside the local node fixtures. The test's separate archive proxy is explicit.
#[test]
#[ignore = "run node tests/desktop.mjs --languages with signed Firefox builds, city database and an archive proxy"]
fn language_flow() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path().into())?;
    let old = runtime::FIREFOX_VERSION;
    let new = runtime::verify_firefox(&runtime::firefox(&store)?)?;
    ensure!(
        runtime::version(&new)? > runtime::version(old)?,
        "需要较新的系统版 Firefox"
    );
    let managed = root.path().join("runtime").join(old);
    fs::create_dir(&managed)?;
    symlink(
        std::env::var("HARBOR_TEST_OLD_FIREFOX")?,
        managed.join("Firefox.app"),
    )?;
    symlink(
        std::env::var("HARBOR_TEST_CITY")?,
        root.path().join("runtime/city.mmdb"),
    )?;
    store.setting_set("firefox-runtime", "managed")?;
    let mut m = Manager::new(
        store,
        std::sync::mpsc::channel().0,
        std::env::var("HARBOR_TEST_ENGINE")?.into(),
    )?;
    m.phase = Box::new(|_, message| println!("{message}"));
    let source = store::id();
    let result = (|| -> Result<()> {
        let ports = std::env::var("HARBOR_TEST_PORTS")?;
        let echo = format!(
            "http://localhost:{}/trace",
            ports.split(',').next().unwrap()
        );
        m.act("settings", json!({"echo":echo,"fallback":""}))?;
        m.act(
            "source",
            json!({"id":source,"name":"Locale fixture","url":std::env::var("HARBOR_TEST_SUB")?}),
        )?;
        let nodes = m.store.nodes()?;
        let uk = &nodes[4]["id"];
        let us = &nodes[3]["id"];
        let create = json!({"auto":true,"node":uk,"name":"Locale test","prepare":true});
        let mut offline = create.clone();
        offline["node"] = nodes[2]["id"].clone();
        let cold = prepare(&mut m, offline)?;
        ensure!(
            cold["prepared"] == false
                && cold["warning"]
                    .as_str()
                    .is_some_and(|s| s.contains("en-GB")),
            "离线节点未阻断下载：{cold}"
        );
        assert!(m.live.is_empty());
        let retry = field(&cold, "id")?;
        ensure!(!m.store.profile(retry)?.error.is_empty());
        ensure!(m.store.profile(retry)?.version.is_empty());
        println!("PASS creation saved and stayed closed with archive blocked");

        let cached = |version: &str| {
            root.path()
                .join("runtime/langpacks")
                .join(version)
                .join("en-GB.xpi")
        };
        let ready = prepare(&mut m, create)?;
        ensure!(ready["prepared"] == true, "创建准备失败：{ready}");
        let id = field(&ready, "id")?;
        assert!(m.live.is_empty());
        let profile = m.store.profile(id)?;
        assert_eq!(
            (&*profile.env.locale, &*profile.env.zone),
            ("en-GB", "Europe/London")
        );
        let installed = root
            .path()
            .join("profiles")
            .join(id)
            .join("firefox/extensions/langpack-en-GB@firefox.mozilla.org.xpi");
        let first = fs::read(cached(old))?;
        ensure!(fs::read(&installed)? == first);
        println!("PASS {old} en-GB activated on create without opening a route");
        m.act("start", json!({"id":retry}))?;
        assert!(m.store.profile(retry)?.error.is_empty());
        m.act("stop", json!({"id":retry}))?;
        m.act("start", json!({"id":id}))?;
        ensure!(m.live.contains_key(id));
        m.act("stop", json!({"id":id}))?;
        m.act("systemFirefox", json!({}))?;
        let unavailable = m.act("start", json!({"id":retry})).unwrap_err();
        ensure!(unavailable.to_string().contains("en-GB") && m.live.is_empty());
        ensure!(m.store.profile(retry)?.version == format!("firefox/{old}"));
        println!("PASS failed download never advances the Firefox downgrade guard");
        ensure!(!cached(&new).exists());
        m.act("start", json!({"id":id}))?;
        let next = fs::read(cached(&new))?;
        ensure!(first != next);
        ensure!(fs::read(&installed)? == next);
        println!("PASS {old} -> {new} replaced the XPI and passed page + worker checks");
        for (node, tag) in [(us, "en-US"), (uk, "en-GB")] {
            let confirmation = m.act("switch", json!({"id":id,"node":node}))?;
            ensure!(confirmation["confirm"] == true && m.live[id].paused);
            if tag == "en-GB" {
                fs::remove_file(&installed)?
            }
            m.act("switch",json!({"id":id,"node":node,"decision":"update","confirmed":confirmation["confirmed"]}))?;
            ensure!(!m.live[id].paused && m.live[id].browser.env.locale == tag);
            println!("PASS switched to {tag} after exit and environment checks");
        }
        ensure!(fs::read(&installed)? == next);
        m.act("stop", json!({"id":id}))?;
        let my = prepare(
            &mut m,
            json!({"name":"Malaysia","auto":true,"node":nodes[1]["id"],"prepare":true}),
        )?;
        ensure!(my["prepared"] == true, "马来语自动配置失败：{my}");
        let malaysia = m.store.profile(field(&my, "id")?)?;
        ensure!(malaysia.country == "MY" && malaysia.env.locale == "ms");
        println!("PASS Malaysia uses the signed ms pack with both Intl regions checked");
        fs::remove_file(&installed)?;
        fs::write(
            root.path()
                .join("runtime/langpacks")
                .join(&new)
                .join("en-GB.xpi"),
            b"PK\x03\x04damaged",
        )?;
        let e = m.act("start", json!({"id":id})).unwrap_err();
        ensure!(
            e.to_string().contains("语言包校验失败") && m.live.is_empty(),
            "{e}"
        );
        m.store.setting_set("firefox-runtime", "managed")?;
        let e = m.act("start", json!({"id":id})).unwrap_err();
        ensure!(e.to_string().contains("禁止降级") && m.live.is_empty());
        println!("PASS corrupt cache and Firefox downgrade both blocked");
        Ok(())
    })();
    m.shutdown();
    m.store.remove_source(&source)?;
    result
}
