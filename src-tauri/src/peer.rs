//! macOS local socket credentials and live Firefox ancestry.
use std::{mem, os::fd::RawFd};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AuditToken([u32; 8]);

#[link(name = "bsm")]
extern "C" {
    fn audit_token_to_pid(token: AuditToken) -> libc::pid_t;
    fn audit_token_to_euid(token: AuditToken) -> libc::uid_t;
}
extern "C" {
    fn proc_pidpath_audittoken(token: *mut AuditToken, buffer: *mut libc::c_void, size: u32)
        -> i32;
}

#[derive(Clone, Copy)]
pub struct Owner {
    pid: i32,
    start: u64,
}
impl Owner {
    pub fn new(pid: u32) -> Option<Self> {
        let pid = i32::try_from(pid).ok()?;
        Some(Self {
            pid,
            start: crate::supervisor::usage(pid)?.ri_proc_start_abstime,
        })
    }

    pub fn permits(&self, mut token: AuditToken) -> bool {
        if unsafe { audit_token_to_euid(token) != libc::geteuid() } {
            return false;
        }
        let peer = token.pid();
        let mut pid = peer;
        // Retain each generation until the chain has been checked. A PID reused
        // while walking parent links must not splice unrelated processes together.
        let mut chain = Vec::new();
        while pid != self.pid {
            if pid <= 1 || chain.len() >= 32 {
                return false;
            }
            let Some(start) = crate::supervisor::usage(pid) else {
                return false;
            };
            let mut info: libc::proc_bsdinfo = unsafe { mem::zeroed() };
            let bytes = mem::size_of_val(&info) as i32;
            if unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    (&mut info as *mut libc::proc_bsdinfo).cast(),
                    bytes,
                )
            } != bytes
            {
                return false;
            }
            chain.push((pid, start.ri_proc_start_abstime));
            pid = info.pbi_ppid as i32;
        }
        chain.push((self.pid, self.start));
        if !chain.into_iter().all(|(p, start)| {
            crate::supervisor::usage(p).is_some_and(|u| u.ri_proc_start_abstime == start)
        }) {
            return false;
        }
        // libproc matches the audit token's PID *and pidversion* in the kernel.
        let mut path = [0u8; 4096];
        unsafe {
            proc_pidpath_audittoken(&mut token, path.as_mut_ptr().cast(), path.len() as u32) > 0
        }
    }
}

impl AuditToken {
    pub fn read(fd: RawFd) -> Option<Self> {
        let mut token = Self([0; 8]);
        let mut size = mem::size_of_val(&token) as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERTOKEN,
                (&mut token as *mut Self).cast(),
                &mut size,
            )
        };
        (rc == 0 && size as usize == mem::size_of_val(&token)).then_some(token)
    }
    pub fn pid(self) -> i32 {
        unsafe { audit_token_to_pid(self) }
    }
}
