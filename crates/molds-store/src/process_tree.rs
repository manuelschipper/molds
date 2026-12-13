//! Finding the processes a profile subprocess started that left its process
//! group, by `setsid` or `setpgid`, so stopping the group can reach them too.
//!
//! Descent is followed through parent process IDs in a snapshot of this
//! machine's process table. Unsupported: a process whose parent ended before
//! the snapshot. The system adopted it, and nothing links it back to the
//! subprocess any more.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

/// A process as one snapshot saw it: its ID with its start time, so a later
/// process given the same ID once it ended is not taken for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ProcessIdentity {
    pub pid: libc::pid_t,
    /// In units the platform chooses; only compared for equality.
    started: u64,
}

/// One row of the process table: a process, its parent, and its group.
#[derive(Debug, Clone, Copy)]
struct ProcessEntry {
    identity: ProcessIdentity,
    parent: libc::pid_t,
    group: libc::pid_t,
}

/// The live processes outside `group` that descend, through live parents,
/// from a member of `group` or from a still-live process in `known`. This
/// process is never among them.
pub(crate) fn escaped_group_descendants(
    group: libc::pid_t,
    known: &BTreeSet<ProcessIdentity>,
) -> io::Result<BTreeSet<ProcessIdentity>> {
    let table = process_table()?;
    let mut children: BTreeMap<libc::pid_t, Vec<ProcessEntry>> = BTreeMap::new();
    for entry in &table {
        children.entry(entry.parent).or_default().push(*entry);
    }
    let mut pending = table
        .iter()
        .filter(|entry| entry.group == group || known.contains(&entry.identity))
        .copied()
        .collect::<Vec<_>>();
    let mut seen = pending
        .iter()
        .map(|entry| entry.identity.pid)
        .collect::<BTreeSet<_>>();
    let mut escaped = BTreeSet::new();
    let own = std::process::id() as libc::pid_t;
    while let Some(entry) = pending.pop() {
        if entry.group != group && entry.identity.pid != own {
            escaped.insert(entry.identity);
        }
        for child in children.get(&entry.identity.pid).into_iter().flatten() {
            if seen.insert(child.identity.pid) {
                pending.push(*child);
            }
        }
    }
    Ok(escaped)
}

#[cfg(target_os = "macos")]
fn process_table() -> io::Result<Vec<ProcessEntry>> {
    // Room for processes started between sizing and listing.
    // SAFETY: a null buffer asks only for the number of processes.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut pids = vec![0 as libc::pid_t; count as usize + 64];
    let bytes = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
    // SAFETY: `pids` holds `bytes` bytes of writable process IDs.
    let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if listed < 0 {
        return Err(io::Error::last_os_error());
    }
    pids.truncate(listed as usize);
    let mut table = Vec::with_capacity(pids.len());
    for pid in pids.into_iter().filter(|pid| *pid > 0) {
        // SAFETY: proc_bsdinfo is plain data, valid when zeroed.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` holds `size` writable bytes.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        // A process that ended since the listing, or that this user may not
        // inspect, is not one this process started.
        if read == size {
            table.push(ProcessEntry {
                identity: ProcessIdentity {
                    pid,
                    started: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
                },
                parent: info.pbi_ppid as libc::pid_t,
                group: info.pbi_pgid as libc::pid_t,
            });
        }
    }
    Ok(table)
}

#[cfg(target_os = "linux")]
fn process_table() -> io::Result<Vec<ProcessEntry>> {
    let mut table = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<libc::pid_t>().ok())
        else {
            continue;
        };
        // A process that ended since the listing has no stat to read.
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // `pid (comm) state ppid pgrp ... starttime ...` (proc(5)); comm may
        // hold spaces and parentheses, so fields are counted from its last
        // `)`: state is field 3, ppid 4, pgrp 5, and starttime 22.
        let Some((_, fields)) = stat.rsplit_once(')') else {
            continue;
        };
        let fields = fields.split_whitespace().collect::<Vec<_>>();
        let field = |number: usize| fields.get(number - 3).and_then(|value| value.parse().ok());
        let (Some(parent), Some(group), Some(started)) = (field(4), field(5), field(22)) else {
            continue;
        };
        table.push(ProcessEntry {
            identity: ProcessIdentity { pid, started },
            parent: parent as libc::pid_t,
            group: group as libc::pid_t,
        });
    }
    Ok(table)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_table() -> io::Result<Vec<ProcessEntry>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Unsupported: reading the process table on this platform",
    ))
}
