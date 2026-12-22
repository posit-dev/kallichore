//
// process_tree.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//

//! Enumeration and naming of the processes belonging to a kernel session.
//!
//! Each implementation walks only the session's own process tree; none of them
//! enumerate the system process table.
//!
//! - Linux: reads `/proc/[pid]/task/[tid]/children`, which the kernel maintains
//! - macOS: `proc_listchildpids()`
//! - Windows: the membership list of the session's job object

use std::collections::HashSet;
use std::path::PathBuf;

/// Ceiling on how many processes we track per session, so a pathological
/// process tree can't make us do unbounded work.
pub const MAX_TRACKED_PROCESSES: usize = 4096;

/// Get the root PID and all of its descendants.
///
/// `session_id` identifies the kernel session the root process belongs to; it
/// is how Windows finds the session's job object.
#[allow(unused_variables)]
pub fn get_process_tree(session_id: &str, root_pid: u32) -> HashSet<u32> {
    // On Windows, job object membership is inherited by child processes, so
    // the job already knows the whole tree and there is nothing to walk.
    #[cfg(target_os = "windows")]
    {
        let mut tree =
            crate::kernel_session::job_object::session_process_ids(session_id).unwrap_or_default();
        tree.insert(root_pid);
        tree
    }

    #[cfg(not(target_os = "windows"))]
    {
        let mut visited = HashSet::new();
        let mut to_visit = vec![root_pid];

        while let Some(pid) = to_visit.pop() {
            if visited.len() >= MAX_TRACKED_PROCESSES {
                log::trace!(
                    "Process tree of {} exceeds {} processes; truncating",
                    root_pid,
                    MAX_TRACKED_PROCESSES
                );
                break;
            }
            if !visited.insert(pid) {
                continue;
            }
            to_visit.extend(child_pids(pid).into_iter().filter(|c| !visited.contains(c)));
        }

        visited
    }
}

/// Read the direct children of a process from `/proc/[pid]/task/[tid]/children`.
///
/// The kernel tracks children per thread, so we union the lists across the
/// process's threads. This needs `CONFIG_PROC_CHILDREN`, on by default since
/// Linux 3.5; if the file is missing we report no children.
#[cfg(target_os = "linux")]
fn child_pids(pid: u32) -> Vec<u32> {
    use std::fs;

    let task_dir = format!("/proc/{}/task", pid);
    let Ok(entries) = fs::read_dir(&task_dir) else {
        return Vec::new();
    };

    let mut children = Vec::new();
    for entry in entries.flatten() {
        let Ok(tid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(content) = fs::read_to_string(format!("{}/{}/children", task_dir, tid)) else {
            continue;
        };
        children.extend(
            content
                .split_whitespace()
                .filter_map(|pid| pid.parse::<u32>().ok()),
        );
    }

    children
}

/// Read the direct children of a process with `proc_listchildpids()`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn child_pids(pid: u32) -> Vec<u32> {
    /// Ceiling on how many children we will ask for, so a pathological process
    /// tree can't make us allocate without bound.
    const MAX_CHILDREN: usize = 4096;

    // proc_listchildpids() returns the number of PIDs it wrote, and silently
    // truncates if the buffer is too small, so we grow until a call comes back
    // short. Asking it to size the buffer is no help: given a null buffer it
    // reports the number of processes on the whole system.
    let mut capacity = 16usize;

    loop {
        let mut buffer: Vec<libc::c_int> = vec![0; capacity];
        // SAFETY: we tell the call the size of a buffer we just allocated, and
        // it writes at most that many entries.
        let written = unsafe {
            libc::proc_listchildpids(
                pid as libc::pid_t,
                buffer.as_mut_ptr() as *mut libc::c_void,
                (capacity * size_of::<libc::c_int>()) as libc::c_int,
            )
        };

        if written <= 0 {
            return Vec::new();
        }

        let written = written as usize;
        if written >= capacity && capacity < MAX_CHILDREN {
            // The list may have been truncated; retry with more room.
            capacity = (capacity * 2).min(MAX_CHILDREN);
            continue;
        }

        buffer.truncate(written);
        return buffer
            .into_iter()
            .filter(|&pid| pid > 0)
            .map(|pid| pid as u32)
            .collect();
    }
}

/// Get the file name of the executable a process is running, if it can be read.
pub fn process_name(pid: u32) -> Option<String> {
    let path = executable_path(pid)?;
    Some(path.file_name()?.to_string_lossy().into_owned())
}

/// Read the executable's path from `/proc/[pid]/exe`, or just its name from
/// `/proc/[pid]/comm` if the link isn't readable.
#[cfg(target_os = "linux")]
fn executable_path(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{}/exe", pid))
        .or_else(|_| {
            std::fs::read_to_string(format!("/proc/{}/comm", pid))
                .map(|name| PathBuf::from(name.trim_end()))
        })
        .ok()
}

/// Read the executable's path with `proc_pidpath()`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn executable_path(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: we tell the call the size of a buffer we just allocated, and it
    // writes at most that many bytes.
    let written = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buffer.as_mut_ptr() as *mut libc::c_void,
            buffer.len() as u32,
        )
    };
    if written <= 0 {
        return None;
    }
    buffer.truncate(written as usize);
    Some(std::ffi::OsString::from_vec(buffer).into())
}

/// Read the executable's path with `QueryFullProcessImageNameW()`.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn executable_path(pid: u32) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: OpenProcess returns either a live handle or an error.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // The longest path Windows supports
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    // SAFETY: the handle is live, and `length` is the size of the buffer.
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    // SAFETY: the handle came from OpenProcess and is not used again.
    let _ = unsafe { CloseHandle(handle) };
    result.ok()?;
    Some(std::ffi::OsString::from_wide(&buffer[..length as usize]).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_contains_root() {
        let pid = std::process::id();
        assert!(get_process_tree("test", pid).contains(&pid));
    }

    #[test]
    fn names_own_process() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            process_name(std::process::id()).as_deref(),
            exe.file_name().unwrap().to_str()
        );
    }

    /// Windows discovers the tree through a job object that only kernel
    /// sessions get, so this covers the platforms that walk the tree live.
    #[cfg(not(target_os = "windows"))]
    #[test]
    fn child_process_is_in_tree() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("failed to spawn test child");

        let tree = get_process_tree("test", std::process::id());
        let child_pid = child.id();

        let _ = child.kill();
        let _ = child.wait();

        assert!(
            tree.contains(&child_pid),
            "child {} missing from tree {:?}",
            child_pid,
            tree
        );
    }
}
