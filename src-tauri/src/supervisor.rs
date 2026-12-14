use crate::store::atomic;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{mpsc::Sender, LazyLock},
    thread,
    time::{Duration, Instant},
};

pub fn usage(pid: i32) -> Option<libc::rusage_info_v0> {
    let mut u: libc::rusage_info_v0 = unsafe { mem::zeroed() };
    let result =
        unsafe { libc::proc_pid_rusage(pid, 0, (&mut u as *mut libc::rusage_info_v0).cast()) };
    (result == 0).then_some(u)
}

// A dedicated kqueue becomes readable when this exact process instance exits.
fn exit_queue(pid: i32) -> io::Result<OwnedFd> {
    let raw = unsafe { libc::kqueue() };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let queue = unsafe { OwnedFd::from_raw_fd(raw) };
    if unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let ev = libc::kevent {
        ident: pid as usize,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    if unsafe { libc::kevent(raw, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(queue)
}

fn wait_readable(fd: &impl AsRawFd, timeout: Option<Duration>) -> io::Result<bool> {
    let mut event = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let started = Instant::now();
    loop {
        let ms = timeout.map_or(-1, |limit| {
            limit
                .saturating_sub(started.elapsed())
                .as_millis()
                .min(i32::MAX as u128) as i32
        });
        let result = unsafe { libc::poll(&mut event, 1, ms) };
        if result >= 0 {
            return Ok(result > 0 && event.revents & libc::POLLIN != 0);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

pub fn guard(exe: &Path, pid: u32, entry: Option<&Path>) -> Result<Child> {
    let start = usage(pid as i32)
        .context("无法校验子进程身份")?
        .ri_proc_start_abstime;
    let mut command = Command::new(exe);
    command.arg(pid.to_string()).arg(start.to_string());
    if let Some(entry) = entry {
        command.arg(entry);
    }
    let mut guard = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("无法启动进程守护")?;
    let mut ready = [0];
    let mut pipe = guard.stdout.take().expect("guard stdout is piped");
    if !wait_readable(&pipe, Some(Duration::from_secs(3))).unwrap_or(false)
        || pipe.read_exact(&mut ready).is_err()
        || ready != [b'R']
    {
        let _ = guard.kill();
        let _ = guard.wait();
        anyhow::bail!("进程守护未就绪")
    }
    Ok(guard)
}

pub fn stop_guard(mut guard: Child) {
    if let Some(mut pipe) = guard.stdin.take() {
        let _ = pipe.write_all(b"S");
    }
    // The native helper allows the managed process one second for a graceful exit.
    // A stalled helper must not block the manager or prevent its own child cleanup.
    if guard.try_wait().ok().flatten().is_none() {
        let exited = exit_queue(guard.id() as i32)
            .and_then(|queue| wait_readable(&queue, Some(Duration::from_secs(2))));
        if !matches!(exited, Ok(true)) {
            let _ = guard.kill();
        }
        let _ = guard.wait();
    }
}

pub fn register(
    dir: &Path,
    pid: u32,
    marker: &str,
    wake: Sender<()>,
    dead: Option<tokio::sync::watch::Sender<bool>>,
) -> Result<()> {
    fs::create_dir_all(dir)?;
    let start = usage(pid as i32)
        .context("无法确认子进程身份")?
        .ri_proc_start_abstime;
    let queue = exit_queue(pid as i32).context("无法注册进程退出监控")?;
    let record = dir.join(pid.to_string());
    atomic(
        &record,
        &serde_json::to_vec(&json!({"start":start,"marker":marker}))?,
    )?;
    if let Err(err) = thread::Builder::new()
        .name("child-exit".into())
        .spawn(move || {
            // A permanent monitoring error must also revoke the current route.
            let _ = wait_readable(&queue, None);
            if let Some(dead) = dead {
                dead.send_replace(true);
            }
            let _ = wake.send(());
        })
    {
        let _ = fs::remove_file(record);
        return Err(err).context("无法启动进程退出监控");
    }
    Ok(())
}
pub fn recover(dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let root = dir.parent().context("进程记录目录无效")?;
    for f in fs::read_dir(dir)? {
        let f = f?;
        let Ok(pid) = f.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        ensure!(
            f.file_type()?.is_file() && f.metadata()?.len() < 8192,
            "进程记录无效"
        );
        let record: Value = serde_json::from_slice(&fs::read(f.path())?)?;
        let same_process = || {
            pid > 1
                && usage(pid)
                    .is_some_and(|u| Some(u.ri_proc_start_abstime) == record["start"].as_u64())
        };
        if same_process() {
            let marker = record["marker"].as_str().context("进程标识缺失")?;
            let path = Path::new(marker);
            ensure!(
                path == root.join("engine")
                    || (path.starts_with(root.join("profiles")) && path.ends_with("firefox")),
                "进程标识与本地运行目录不符"
            );
            let cmd = Command::new("/bin/ps")
                .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
                .output()?;
            if cmd.status.success() && String::from_utf8_lossy(&cmd.stdout).contains(marker) {
                let queue = exit_queue(pid);
                if same_process() {
                    let queue = queue.context("无法确认上一次会话已结束")?;
                    unsafe {
                        libc::kill(pid, libc::SIGTERM);
                    }
                    if !wait_readable(&queue, Some(Duration::from_millis(1500)))? && same_process()
                    {
                        unsafe {
                            libc::kill(pid, libc::SIGKILL);
                        }
                    }
                }
            }
        }
        fs::remove_file(f.path())?;
    }
    Ok(())
}
pub struct Sampler {
    last: Instant,
    times: HashMap<i32, (u64, u64)>,
    pending: Vec<i32>,
}
impl Sampler {
    pub fn new() -> Self {
        Self {
            last: Instant::now(),
            times: HashMap::new(),
            pending: Vec::new(),
        }
    }
    #[allow(deprecated)]
    pub fn sample(&mut self, pid: i32) -> (f64, f64) {
        static SECONDS_PER_TICK: LazyLock<f64> = LazyLock::new(|| {
            let mut scale = libc::mach_timebase_info { numer: 1, denom: 1 };
            unsafe { libc::mach_timebase_info(&mut scale) };
            scale.numer as f64 / scale.denom as f64 / 1e9
        });
        self.pending.push(pid);
        let mut memory = 0;
        let mut delta = 0;
        let mut next = HashMap::with_capacity(self.times.len());
        let mut children = [0i32; 256];
        while let Some(p) = self.pending.pop() {
            if next.contains_key(&p) {
                continue;
            }
            let Some(u) = usage(p) else { continue };
            let total = u.ri_user_time + u.ri_system_time;
            memory += u.ri_phys_footprint;
            if let Some(&(start, last)) = self.times.get(&p) {
                if start == u.ri_proc_start_abstime {
                    delta += total.saturating_sub(last);
                }
            }
            next.insert(p, (u.ri_proc_start_abstime, total));
            let count = unsafe {
                libc::proc_listchildpids(
                    p,
                    children.as_mut_ptr().cast(),
                    mem::size_of_val(&children) as i32,
                )
            };
            if count > 0 {
                self.pending.extend(
                    children
                        .iter()
                        .take((count as usize).min(children.len()))
                        .copied()
                        .filter(|p| *p > 1),
                );
            }
        }
        let pct =
            delta as f64 * *SECONDS_PER_TICK * 100. / self.last.elapsed().as_secs_f64().max(0.001);
        self.times = next;
        self.last = Instant::now();
        (memory as f64 / 1048576., pct)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_queue_only_wakes_for_process_exit() -> Result<()> {
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let queue = exit_queue(child.id() as i32)?;
        assert!(!wait_readable(&queue, Some(Duration::from_millis(10)))?);
        drop(child.stdin.take());
        assert!(wait_readable(&queue, Some(Duration::from_secs(3)))?);
        assert!(child.wait()?.success());
        Ok(())
    }
}
