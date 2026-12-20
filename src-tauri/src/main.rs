#[cfg(test)]
fn baseline_record(name: &str, value: &serde_json::Value) -> anyhow::Result<()> {
    if let Some(dir) = std::env::var_os("HARBOR_BASELINE_DIR") {
        store::atomic(
            &std::path::Path::new(&dir).join(name),
            &serde_json::to_vec(value)?,
        )?;
    }
    Ok(())
}

mod browser;
mod gate;
mod language;
mod locale_archive;
mod manager;
mod peer;
mod proxy;
mod runtime;
mod store;
mod supervisor;

use fs2::FileExt;
use manager::{
    activity::{open_reader, Activity},
    sources::PreparedSource,
    Manager as Harbor, Update,
};
use serde_json::Value;
use std::{
    fs::File,
    os::unix::fs::OpenOptionsExt,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder,
};
type Shared = Arc<Mutex<Harbor>>;
struct Downloads(Mutex<()>);
struct Instance {
    _file: File,
}

#[tauri::command]
async fn operate(
    app: AppHandle,
    window: tauri::WebviewWindow,
    op: String,
    payload: Value,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("窗口无权限".into());
    }
    let state = app.state::<Shared>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let read_only = matches!(op.as_str(), "snapshot" | "history" | "metrics");
        let result = if read_only {
            app.state::<Activity>().read(&op, &payload)
        } else {
            let result = mutate(&app, &state, &op, payload);
            let _ = app.emit("harbor-updated", ());
            result
        };
        result.map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "后台任务未能完成".to_string())?
}

fn lock_manager(state: &Shared) -> anyhow::Result<std::sync::MutexGuard<'_, Harbor>> {
    state.lock().map_err(|_| anyhow::anyhow!("管理器不可用"))
}

fn prepare_runtime(
    app: &AppHandle,
    state: &Shared,
    op: &str,
    payload: &Value,
) -> anyhow::Result<()> {
    let reader = open_reader(&app.path().app_data_dir()?)?;
    let auto = matches!(op, "start" | "switch")
        && (reader.profile(manager::field(payload, "id")?)?.auto
            || payload["decision"] == "update");
    let city = reader.root.join("runtime/city.mmdb");
    if matches!(op, "start" | "switch")
        && (!auto || city.is_file())
        && runtime::firefox(&reader)?.is_file()
    {
        return Ok(());
    }
    // Recheck the paths once serialized. Another start may have finished installing.
    let downloads = app.state::<Downloads>();
    let _serial = downloads
        .0
        .lock()
        .map_err(|_| anyhow::anyhow!("运行时安装器不可用"))?;
    if op == "geo" || (auto && !city.is_file()) {
        let _ = app.emit("harbor-phase", "正在下载并校验离线城市库");
        runtime::install_geo(&reader.root)?;
    }
    if op == "firefox" || (op != "geo" && !runtime::firefox(&reader)?.is_file()) {
        let _ = app.emit("harbor-phase", "正在安装并验证 Firefox");
        runtime::install_firefox(&reader.root)?;
    }
    if op == "firefox" {
        lock_manager(state)?
            .store
            .setting_set("firefox-runtime", "managed")?;
    }
    Ok(())
}

fn mutate(app: &AppHandle, state: &Shared, op: &str, payload: Value) -> anyhow::Result<Value> {
    if matches!(op, "start" | "switch" | "geo" | "firefox") {
        prepare_runtime(app, state, op, &payload)?;
        if matches!(op, "geo" | "firefox") {
            return Ok(serde_json::json!({"ok":true}));
        }
    }
    let creation = if op == "save"
        && payload["prepare"] == true
        && payload["id"].as_str().unwrap_or("").is_empty()
    {
        let profile = lock_manager(state)?.save_profile(&payload)?;
        let request = serde_json::json!({"id":profile.id});
        let ready = prepare_runtime(app, state, "start", &request);
        Some((profile, ready))
    } else {
        None
    };
    // Slow subscription downloads must not serialize reads, process exits or stops.
    let source = if matches!(op, "source" | "refresh" | "removeSource") {
        let reader = open_reader(&app.path().app_data_dir()?)?;
        Some(PreparedSource::prepare(&reader, op, &payload)?)
    } else {
        None
    };
    let mut manager = lock_manager(state)?;
    let result = if let Some((profile, ready)) = creation {
        manager.prepare_created(&profile, ready)
    } else if let Some(update) = source {
        manager.apply_source(update)
    } else {
        manager.act(op, payload)
    };
    // A failed transition can also change session state.
    app.state::<Activity>().publish(&manager);
    manager.wake_monitor();
    result
}

fn monitor(app: AppHandle, state: std::sync::Weak<Mutex<Harbor>>, rx: mpsc::Receiver<()>) {
    let mut delay = Duration::ZERO;
    loop {
        match rx.recv_timeout(delay) {
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(()) => {
                rx.try_iter().take(64).for_each(drop);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let Some(shared) = state.upgrade() else { break };
        let Ok(mut manager) = shared.lock() else {
            break;
        };
        let result = manager.tick();
        delay = if result.is_err() {
            Duration::from_secs(5)
        } else {
            manager.next_wait().max(Duration::from_millis(50))
        };
        if !matches!(result, Ok(Update::None)) {
            app.state::<Activity>().publish(&manager);
        }
        drop(manager);
        match result {
            Ok(Update::Metrics(metrics)) => {
                let _ = app.emit("harbor-metrics", metrics);
            }
            Ok(Update::State) => {
                let _ = app.emit("harbor-updated", ());
            }
            Ok(Update::None) => {}
            Err(_) => {
                eprintln!("后台维护未完成，将重试");
                let _ = app.emit("harbor-updated", ());
            }
        }
    }
}

fn show(app: &AppHandle) -> tauri::Result<()> {
    if let Some(w) = app.get_webview_window("main") {
        w.unminimize()?;
        w.show()?;
        w.set_focus()?;
        return Ok(());
    }
    WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Profile Harbor")
        .inner_size(1040., 710.)
        .min_inner_size(770., 530.)
        .on_navigation(|u| {
            u.scheme() == "tauri" && u.host_str() == Some("localhost")
                || u.as_str() == "about:blank"
        })
        .build()?;
    Ok(())
}
fn main() {
    unsafe {
        libc::umask(0o077);
    }
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![operate])
        .setup(|app| {
            let root = app.path().app_data_dir()?;
            store::private_directory(&root)?;
            let lock = File::options()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(root.join("manager.lock"))?;
            lock.try_lock_exclusive()
                .map_err(|_| std::io::Error::other("应用已运行，请从菜单栏打开"))?;
            app.manage(Instance { _file: lock });
            let (tx, rx) = mpsc::channel();
            let mut manager =
                Harbor::new(store::Store::open(root.clone())?, tx, runtime::engine()?)?;
            let phase_handle = app.handle().clone();
            manager.phase = Box::new(move |_, message| {
                let _ = phase_handle.emit("harbor-phase", message);
            });
            let warning_handle = app.handle().clone();
            manager.warn = Box::new(move |message| {
                let handle = warning_handle.clone();
                let tooltip = format!("Profile Harbor · 最近告警：{message}");
                let _ = warning_handle.run_on_main_thread(move || {
                    if let Some(tray) = handle.tray_by_id("harbor") {
                        let _ = tray.set_title(Some("网络告警"));
                        let _ = tray.set_tooltip(Some(tooltip));
                    }
                });
            });
            app.manage(Activity::new(&root)?);
            app.manage(Downloads(Mutex::new(())));
            let state = Arc::new(Mutex::new(manager));
            app.manage(state.clone());
            let handle = app.handle().clone();
            let weak = Arc::downgrade(&state);
            std::thread::Builder::new()
                .name("harbor-monitor".into())
                .spawn(move || monitor(handle, weak, rx))?;
            let open = MenuItem::with_id(app, "open", "打开 Profile Harbor", true, None::<&str>)?;
            let quit =
                MenuItem::with_id(app, "quit", "停止所有 Profile 并退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;
            TrayIconBuilder::with_id("harbor")
                .icon(tauri::include_image!("icons/tray.png"))
                .icon_as_template(true)
                .tooltip("Profile Harbor")
                .menu(&menu)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "open" => {
                        let _ = show(app);
                    }
                    "quit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app)?;
            show(app.handle())?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("无法启动 Profile Harbor");
    app.run(|handle, event| match event {
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            if handle.webview_windows().is_empty() {
                api.prevent_exit();
            }
        }
        RunEvent::Reopen { .. } => {
            let _ = show(handle);
        }
        RunEvent::Exit => {
            if let Some(s) = handle.try_state::<Shared>() {
                if let Ok(mut manager) = s.lock() {
                    manager.shutdown();
                }
            }
        }
        _ => {}
    });
}
