//! The adapter's only unsafe code: process limits applied between fork and exec, and the user
//! identity and process census the limits are sized from. Each call passes plain integers.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// A kernel limit this adapter sets. The platform constants differ in type, so they are named
/// where they are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    CpuSeconds,
    DataBytes,
    OpenFiles,
    Tasks,
}

/// The ceiling and "no limit" both read as the largest value.
pub const UNLIMITED: u64 = u64::MAX;

/// The most `resource` can be set to without privilege.
pub fn ceiling(resource: Resource) -> io::Result<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let status = match resource {
        Resource::CpuSeconds => unsafe { libc::getrlimit(libc::RLIMIT_CPU, &mut limit) },
        Resource::DataBytes => unsafe { libc::getrlimit(libc::RLIMIT_DATA, &mut limit) },
        Resource::OpenFiles => unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        Resource::Tasks => unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &mut limit) },
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(if limit.rlim_max == libc::RLIM_INFINITY {
        UNLIMITED
    } else {
        limit.rlim_max
    })
}

fn set(resource: Resource, value: u64) -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: value,
        rlim_max: value,
    };
    let status = match resource {
        Resource::CpuSeconds => unsafe { libc::setrlimit(libc::RLIMIT_CPU, &limit) },
        Resource::DataBytes => unsafe { libc::setrlimit(libc::RLIMIT_DATA, &limit) },
        Resource::OpenFiles => unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) },
        Resource::Tasks => unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &limit) },
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Set each limit, soft and hard, in the child before it runs the command. A failure stops the
/// spawn, so a limit that was promised is never silently missing.
pub fn limit_child(command: &mut Command, limits: Vec<(Resource, u64)>) {
    // SAFETY: the closure runs between fork and exec and only calls `setrlimit` on values it
    // already holds: no allocation, no locks.
    unsafe {
        command.pre_exec(move || {
            for (resource, value) in &limits {
                set(*resource, *value)?;
            }
            Ok(())
        });
    }
}

pub fn real_uid() -> u32 {
    // SAFETY: takes no arguments and cannot fail.
    unsafe { libc::getuid() }
}

pub fn effective_uid() -> u32 {
    // SAFETY: takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// The processes `uid` runs, as the kernel counts them against `RLIMIT_NPROC`.
#[cfg(target_os = "macos")]
pub fn user_processes(uid: u32) -> Option<u64> {
    // sys/proc_info.h
    const PROC_RUID_ONLY: u32 = 5;
    let pids = |buffer: *mut libc::c_void, bytes: libc::c_int| {
        // SAFETY: the buffer is null with size 0, or `bytes` long.
        unsafe { libc::proc_listpids(PROC_RUID_ONLY, uid, buffer, bytes) }
    };
    let wanted = pids(std::ptr::null_mut(), 0);
    if wanted <= 0 {
        return None;
    }
    // Processes may start between the two calls.
    let room = usize::try_from(wanted).ok()? / size_of::<libc::pid_t>() + 64;
    let mut buffer = vec![0 as libc::pid_t; room];
    let bytes = libc::c_int::try_from(room * size_of::<libc::pid_t>()).ok()?;
    let filled = pids(buffer.as_mut_ptr().cast(), bytes);
    u64::try_from(filled)
        .ok()
        .map(|filled| filled / size_of::<libc::pid_t>() as u64)
}

#[cfg(not(target_os = "macos"))]
pub fn user_processes(_uid: u32) -> Option<u64> {
    None
}
