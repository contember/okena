//! macOS process introspection via `libproc` and `sysctl` syscalls.
//!
//! Replaces fork+exec of `pgrep` / `lsof` / `ps` used for child-process
//! detection, dtach socket → pid resolution and port detection. Each external
//! command spawn costs tens of ms on macOS (dyld + AMFI/codesign checks), and
//! they used to sit on hot/UI paths. Linux reads `/proc` directly for the same
//! data; this is the in-process equivalent for macOS.
//!
//! Everything here is best-effort: a libproc error for one pid (e.g. a process
//! that exited mid-scan, or one we lack permission to inspect) is skipped, not
//! propagated — mirroring how the `pgrep`/`lsof` fallbacks silently ignored
//! such cases.

use libproc::libproc::bsd_info::BSDInfo;
use libproc::libproc::file_info::{ListFDs, ProcFDType, pidfdinfo};
use libproc::libproc::net_info::{SocketFDInfo, SocketInfoKind, TcpSIState};
use libproc::libproc::proc_pid::{listpidinfo, name, pidinfo, pidpath};
use libproc::processes::{ProcFilter, pids_by_type};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

/// Every process currently visible to libproc.
pub fn all_pids() -> Option<Vec<u32>> {
    pids_by_type(ProcFilter::All).ok()
}

/// Direct child pids of `ppid` — equivalent to `pgrep -P <ppid>`.
pub fn child_pids(ppid: u32) -> Vec<u32> {
    pids_by_type(ProcFilter::ByParentProcess { ppid }).unwrap_or_default()
}

/// Direct child pids of `ppid`, `None` when libproc fails.
pub fn checked_child_pids(ppid: u32) -> Option<Vec<u32>> {
    pids_by_type(ProcFilter::ByParentProcess { ppid }).ok()
}

/// Whether `ppid` has any direct child process.
pub fn has_children(ppid: u32) -> bool {
    !child_pids(ppid).is_empty()
}

/// The first direct child pid of `ppid` (lowest pid, for determinism). Used to
/// walk from a dtach daemon down to the actual shell process.
pub fn first_child_pid(ppid: u32) -> Option<u32> {
    child_pids(ppid).into_iter().min()
}

/// Best-effort short accounting name of a process (e.g. "make", "vim"): the
/// file name of its executable, symlinks resolved. For what the user ran, see
/// `terminal::process_name`.
pub fn process_name(pid: u32) -> Option<String> {
    name(pid as i32).ok().filter(|s| !s.is_empty())
}

/// Real user id `pid` runs as, `None` when the process is gone.
pub fn process_uid(pid: u32) -> Option<u32> {
    pidinfo::<BSDInfo>(pid as i32, 0)
        .ok()
        .map(|info| info.pbi_uid)
}

/// Path of the executable `pid` runs, symlinks resolved.
pub fn process_path(pid: u32) -> Option<String> {
    pidpath(pid as i32).ok().filter(|path| !path.is_empty())
}

/// `argv[0]` of `pid` (via `sysctl` `KERN_PROCARGS2`), `None` when the kernel
/// refuses (another user's process) or the arguments are unreadable.
pub fn process_arg0(pid: u32) -> Option<String> {
    arg0_from_procargs2(&procargs2(pid)?)
}

/// Full `argv` of `pid` (via `sysctl` `KERN_PROCARGS2`), `None` when the kernel
/// refuses (another user's process) or the arguments are unreadable.
pub fn process_args(pid: u32) -> Option<Vec<std::ffi::OsString>> {
    args_from_procargs2(&procargs2(pid)?)
}

/// Full `argv` of `pid` like [`process_args`], reading into `buf` so a caller
/// scanning every process does not allocate (and zero) a `KERN_ARGMAX`-sized
/// buffer per pid.
pub fn process_args_with(pid: u32, buf: &mut Vec<u8>) -> Option<Vec<std::ffi::OsString>> {
    let size = procargs2_into(pid, buf)?;
    args_from_procargs2(&buf[..size])
}

/// The raw `KERN_PROCARGS2` buffer of `pid`.
fn procargs2(pid: u32) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    let size = procargs2_into(pid, &mut buf)?;
    buf.truncate(size);
    Some(buf)
}

/// Read `pid`'s `KERN_PROCARGS2` into `buf`, returning how many bytes are
/// valid. `buf` keeps its full `KERN_ARGMAX` length for reuse, so later calls
/// neither reallocate nor re-zero it.
fn procargs2_into(pid: u32, buf: &mut Vec<u8>) -> Option<usize> {
    // Cached once read; a failed read is retried on the next call.
    static ARG_MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let arg_max = match ARG_MAX.get() {
        Some(&known) => known,
        None => {
            let read = arg_max()?;
            *ARG_MAX.get_or_init(|| read)
        }
    };
    if buf.len() < arg_max {
        buf.resize(arg_max, 0);
    }
    let mut size = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    // SAFETY: `buf` is writable for `size` bytes; the kernel writes at most that.
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } == 0;
    ok.then_some(size)
}

/// The kernel's limit on a process's arguments (`KERN_ARGMAX`), the buffer
/// `KERN_PROCARGS2` needs.
fn arg_max() -> Option<usize> {
    let mut arg_max: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `mib` names an int-sized value and `size` holds its size.
    let ok = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&mut arg_max as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } == 0;
    (ok && arg_max > 0).then_some(arg_max as usize)
}

/// `argv[0]` from a `KERN_PROCARGS2` buffer: `argc` (a C int), the executable
/// path, NUL padding, then `argv` as NUL-terminated strings.
fn arg0_from_procargs2(buf: &[u8]) -> Option<String> {
    const ARGC: usize = std::mem::size_of::<libc::c_int>();
    let argc = libc::c_int::from_ne_bytes(buf.get(..ARGC)?.try_into().ok()?);
    if argc < 1 {
        return None;
    }
    let rest = &buf[ARGC..];
    let rest = &rest[rest.iter().position(|&b| b == 0)?..];
    let rest = &rest[rest.iter().position(|&b| b != 0)?..];
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    String::from_utf8(rest[..end].to_vec()).ok()
}

/// Every `argv` entry from a `KERN_PROCARGS2` buffer (layout as in
/// [`arg0_from_procargs2`]). `None` when the buffer holds fewer than `argc`
/// arguments.
fn args_from_procargs2(buf: &[u8]) -> Option<Vec<std::ffi::OsString>> {
    const ARGC: usize = std::mem::size_of::<libc::c_int>();
    let argc = libc::c_int::from_ne_bytes(buf.get(..ARGC)?.try_into().ok()?);
    let argc = usize::try_from(argc).ok()?;
    let rest = &buf[ARGC..];
    let mut rest = &rest[rest.iter().position(|&b| b == 0)?..];
    let mut args = Vec::with_capacity(argc);
    for _ in 0..argc {
        rest = &rest[rest.iter().position(|&b| b != 0)?..];
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        args.push(OsStr::from_bytes(&rest[..end]).to_os_string());
        rest = &rest[end..];
    }
    Some(args)
}

/// pid → direct-children map for every process on the system — equivalent to a
/// single `ps -eo pid,ppid` building a process tree.
pub fn process_tree() -> HashMap<u32, Vec<u32>> {
    let mut tree: HashMap<u32, Vec<u32>> = HashMap::new();
    for pid in all_pids().unwrap_or_default() {
        if let Ok(info) = pidinfo::<BSDInfo>(pid as i32, 0) {
            tree.entry(info.pbi_ppid).or_default().push(pid);
        }
    }
    tree
}

/// Stable process birth marker used to revalidate a PID before signalling it.
pub fn process_start_time(pid: u32) -> Option<(u64, u64)> {
    let info = pidinfo::<BSDInfo>(pid as i32, 0).ok()?;
    Some((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

/// The BSD process-table fields the process sweep reads for every process.
#[derive(Clone, Copy, Debug)]
pub struct BsdProcessInfo {
    pub ppid: u32,
    pub pgid: u32,
    pub uid: u32,
    /// Start time, seconds since the Unix epoch.
    pub start_secs: u64,
    pub zombie: bool,
    /// The process has a controlling terminal (`e_tdev` is not `NODEV`).
    /// Measured: a job whose session leader exited reports none.
    pub has_tty: bool,
}

/// One `proc_pidinfo(PROC_PIDTBSDINFO)` call, `None` when the process is gone
/// or not inspectable.
pub fn process_bsd_info(pid: u32) -> Option<BsdProcessInfo> {
    let info = pidinfo::<BSDInfo>(pid as i32, 0).ok()?;
    Some(BsdProcessInfo {
        ppid: info.pbi_ppid,
        pgid: info.pbi_pgid,
        uid: info.pbi_uid,
        start_secs: info.pbi_start_tvsec,
        zombie: info.pbi_status == libc::SZOMB,
        // `NODEV` is `(dev_t)-1`.
        has_tty: info.e_tdev != u32::MAX,
    })
}

/// A process's current working directory as the kernel reports it.
///
/// Measured on macOS (see `process_sweep`'s deleted-cwd test): after the
/// directory is `rmdir`ed the kernel keeps reporting its last path, and the
/// vnode's `vst_nlink` stays at its old value, so neither tells a deleted cwd
/// apart. A rename is followed (the new path is reported). What does tell is the
/// path: it no longer exists, or it now names another directory (different
/// `dev`/`ino`).
#[derive(Clone, Debug)]
pub struct ProcessCwd {
    /// The path the directory vnode was last reachable at.
    pub path: PathBuf,
    /// Device of the cwd vnode.
    pub dev: u32,
    /// Inode of the cwd vnode.
    pub ino: u64,
}

/// Working directory of `pid` via `proc_pidinfo(PROC_PIDVNODEPATHINFO)`
/// (`libproc`'s `pidcwd` is unimplemented on macOS). `None` for another user's
/// process, a gone one, or an empty path.
pub fn process_cwd(pid: u32) -> Option<ProcessCwd> {
    // SAFETY: an all-zero `proc_vnodepathinfo` is a valid value of this plain
    // C struct.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: `info` is writable for `size` bytes; the kernel writes at most that.
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&mut info as *mut libc::proc_vnodepathinfo).cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    let cdir = &info.pvi_cdir;
    // SAFETY: `vip_path` is a `[[c_char; 32]; 32]`, i.e. 1024 contiguous bytes.
    let raw: &[u8] = unsafe {
        std::slice::from_raw_parts(
            cdir.vip_path.as_ptr().cast::<u8>(),
            std::mem::size_of_val(&cdir.vip_path),
        )
    };
    let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    if len == 0 {
        return None;
    }
    Some(ProcessCwd {
        path: PathBuf::from(OsStr::from_bytes(&raw[..len])),
        dev: cdir.vip_vi.vi_stat.vst_dev,
        ino: cdir.vip_vi.vi_stat.vst_ino,
    })
}

/// Whether the process is dead and waiting for its parent to reap it.
pub fn process_is_zombie(pid: u32) -> bool {
    pidinfo::<BSDInfo>(pid as i32, 0).is_ok_and(|info| info.pbi_status == libc::SZOMB)
}

/// Map each given unix-socket path to the pids that have it open — equivalent to
/// `lsof <paths>`. Scans every process's socket fds and matches the bound
/// unix-domain address against the requested paths (exact match, like the lsof
/// fallback).
pub fn pids_holding_unix_sockets(socket_paths: &[PathBuf]) -> HashMap<PathBuf, Vec<u32>> {
    let mut result: HashMap<PathBuf, Vec<u32>> = HashMap::new();
    if socket_paths.is_empty() {
        return result;
    }
    for pid in pids_by_type(ProcFilter::All).unwrap_or_default() {
        for socket in socket_fds(pid) {
            if !matches!(
                SocketInfoKind::from(socket.psi.soi_kind),
                SocketInfoKind::Un
            ) {
                continue;
            }
            // SAFETY: `soi_kind == Un` means `pri_un` is the active union arm.
            let un = unsafe { socket.psi.soi_proto.pri_un };
            // SAFETY: `ua_sun` is the active arm of the bound-address union for a
            // unix-domain socket.
            let path = unsafe { sun_path(&un.unsi_addr.ua_sun) };
            if let Some(path) = path
                && let Some(target) = socket_paths.iter().find(|p| **p == path)
            {
                result.entry(target.clone()).or_default().push(pid);
            }
        }
    }
    result
}

/// All `(pid, local_port)` pairs for TCP sockets in the LISTEN state —
/// equivalent to the `lsof -iTCP -sTCP:LISTEN` scan used for port detection.
pub fn listening_port_pairs() -> Vec<(u32, u16)> {
    let mut pairs = Vec::new();
    for pid in pids_by_type(ProcFilter::All).unwrap_or_default() {
        for socket in socket_fds(pid) {
            if !matches!(
                SocketInfoKind::from(socket.psi.soi_kind),
                SocketInfoKind::Tcp
            ) {
                continue;
            }
            // SAFETY: `soi_kind == Tcp` means `pri_tcp` is the active union arm.
            let tcp = unsafe { socket.psi.soi_proto.pri_tcp };
            if !matches!(TcpSIState::from(tcp.tcpsi_state), TcpSIState::Listen) {
                continue;
            }
            // insi_lport is the port in network byte order, in the low 16 bits.
            let port = u16::from_be(tcp.tcpsi_ini.insi_lport as u16);
            if port != 0 {
                pairs.push((pid, port));
            }
        }
    }
    pairs
}

/// All open socket fds of `pid`, decoded. Best-effort: empty on any libproc
/// error (process gone, permission denied, …).
fn socket_fds(pid: u32) -> Vec<SocketFDInfo> {
    let pid = pid as i32;
    let Ok(info) = pidinfo::<BSDInfo>(pid, 0) else {
        return Vec::new();
    };
    let Ok(fds) = listpidinfo::<ListFDs>(pid, info.pbi_nfiles as usize) else {
        return Vec::new();
    };
    fds.into_iter()
        .filter(|fd| matches!(ProcFDType::from(fd.proc_fdtype), ProcFDType::Socket))
        .filter_map(|fd| pidfdinfo::<SocketFDInfo>(pid, fd.proc_fd).ok())
        .collect()
}

/// Decode a bound `sockaddr_un.sun_path` into a filesystem path. Returns `None`
/// for empty / abstract sockets.
///
/// SAFETY: caller must ensure `sun` is the active arm of the address union.
unsafe fn sun_path(sun: &libc::sockaddr_un) -> Option<PathBuf> {
    let raw = &sun.sun_path;
    let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    if len == 0 {
        return None;
    }
    // c_char is i8 on macOS; reinterpret the NUL-terminated path bytes as u8.
    let bytes = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), len) };
    Some(PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(test)]
mod procargs_tests {
    use super::{arg0_from_procargs2, args_from_procargs2};

    fn procargs(argc: i32, rest: &[u8]) -> Vec<u8> {
        let mut buf = argc.to_ne_bytes().to_vec();
        buf.extend_from_slice(rest);
        buf
    }

    #[test]
    fn arg0_is_the_first_argument_after_the_executable_path() {
        let buf = procargs(
            2,
            b"/Users/u/.local/share/claude/versions/2.1.316\0\0\0claude\0--resume\0HOME=/x\0",
        );
        assert_eq!(arg0_from_procargs2(&buf).as_deref(), Some("claude"));
        assert_eq!(arg0_from_procargs2(&procargs(0, b"/bin/x\0\0")), None);
        assert_eq!(arg0_from_procargs2(&procargs(1, b"/bin/x")), None);
        assert_eq!(arg0_from_procargs2(&[1, 0]), None);
    }

    #[test]
    fn args_are_every_argument_up_to_argc() {
        let buf = procargs(
            3,
            b"/opt/homebrew/bin/dtach\0\0\0dtach\0-A\0/tmp/okena-501/tm-1.sock\0HOME=/x\0",
        );
        let args = args_from_procargs2(&buf).unwrap();
        assert_eq!(args, ["dtach", "-A", "/tmp/okena-501/tm-1.sock"]);
        assert_eq!(args_from_procargs2(&procargs(2, b"/bin/x\0\0x\0")), None);
        assert_eq!(args_from_procargs2(&procargs(-1, b"/bin/x\0\0")), None);
    }
}
