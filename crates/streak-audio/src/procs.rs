//! Process table (one ToolHelp snapshot per scan) and the pure planning rules deciding which
//! process trees to capture.

use anyhow::{Result, bail};
use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

/// Maximum ancestor chain length we follow (guards against PID-reuse cycles).
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone)]
pub struct ProcInfo {
    pub ppid: u32,
    /// Executable file name, original case (`Discord.exe`).
    pub exe: String,
}

/// Snapshot of running processes keyed by PID.
#[derive(Debug, Default, Clone)]
pub struct ProcTable {
    by_pid: HashMap<u32, ProcInfo>,
}

impl ProcTable {
    #[cfg(test)]
    pub fn from_entries(entries: &[(u32, u32, &str)]) -> Self {
        Self {
            by_pid: entries
                .iter()
                .map(|&(p, pp, e)| {
                    (
                        p,
                        ProcInfo {
                            ppid: pp,
                            exe: e.to_string(),
                        },
                    )
                })
                .collect(),
        }
    }

    /// Takes one ToolHelp snapshot.
    pub fn snapshot() -> Result<Self> {
        let mut by_pid = HashMap::with_capacity(512);
        // SAFETY: standard ToolHelp enumeration; the handle is closed before returning.
        unsafe {
            let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
            let mut e = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(h, &mut e).is_err() {
                let _ = CloseHandle(h);
                bail!("Process32FirstW failed");
            }
            loop {
                let n = e
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(e.szExeFile.len());
                by_pid.insert(
                    e.th32ProcessID,
                    ProcInfo {
                        ppid: e.th32ParentProcessID,
                        exe: String::from_utf16_lossy(&e.szExeFile[..n]),
                    },
                );
                if Process32NextW(h, &mut e).is_err() {
                    break;
                }
            }
            let _ = CloseHandle(h);
        }
        Ok(Self { by_pid })
    }

    pub fn contains(&self, pid: u32) -> bool {
        self.by_pid.contains_key(&pid)
    }

    pub fn get(&self, pid: u32) -> Option<&ProcInfo> {
        self.by_pid.get(&pid)
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.by_pid.is_empty()
    }

    /// Strict ancestors of `pid`, nearest first.
    pub fn ancestors(&self, pid: u32) -> impl Iterator<Item = u32> + '_ {
        let mut cur = pid;
        let mut depth = 0;
        std::iter::from_fn(move || {
            if depth >= MAX_DEPTH {
                return None;
            }
            let ppid = self.by_pid.get(&cur)?.ppid;
            if ppid == 0 || ppid == cur || !self.by_pid.contains_key(&ppid) {
                return None;
            }
            depth += 1;
            cur = ppid;
            Some(ppid)
        })
    }

    /// True if `pid` is `root` or a descendant of it.
    pub fn in_tree(&self, pid: u32, root: u32) -> bool {
        pid == root || self.ancestors(pid).any(|a| a == root)
    }

    /// Root processes whose exe satisfies `matches`: matches whose parent is not itself a match.
    /// INCLUDE of a root captures its helpers too (Discord, Spotify, browsers spawn child processes).
    pub fn roots_for(&self, matches: impl Fn(&str) -> bool) -> Vec<u32> {
        let m: HashSet<u32> = self
            .by_pid
            .iter()
            .filter(|(_, p)| matches(&p.exe))
            .map(|(pid, _)| *pid)
            .collect();
        let mut roots: Vec<u32> = m
            .iter()
            .copied()
            .filter(|pid| {
                self.by_pid
                    .get(pid)
                    .is_some_and(|p| !m.contains(&p.ppid) || p.ppid == *pid)
            })
            .collect();
        roots.sort_unstable();
        roots
    }
}

/// An audio session found on the default render endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionPid {
    pub pid: u32,
    pub active: bool,
}

/// Chooses the "Rest" capture PIDs.
///
/// INCLUDE always captures a whole process tree, so: skip sessions inside a mapped tree (already
/// captured), skip sessions whose tree *contains* a mapped root (would leak the mapped app into Rest,
/// e.g. `steam.exe` above `cs2.exe`), skip Streak itself, and of the remainder keep only top-most PIDs
/// (a descendant is inside its ancestor's tree). Active sessions win when the `cap` is exceeded.
///
/// `excluded_roots` (apps the user leaves out) get the same two rules as mapped roots: nothing inside
/// their tree and nothing above them is captured. Mapped apps are unaffected.
pub fn plan_system(
    procs: &ProcTable,
    sessions: &[SessionPid],
    mapped_roots: &[u32],
    excluded_roots: &[u32],
    own_pid: u32,
    cap: usize,
) -> Vec<u32> {
    let skipped = || mapped_roots.iter().chain(excluded_roots);
    let mut leaky: HashSet<u32> = HashSet::new(); // ancestors of mapped or excluded roots
    for r in skipped() {
        leaky.extend(procs.ancestors(*r));
    }
    let cand: HashMap<u32, bool> = sessions
        .iter()
        .filter(|s| s.pid != own_pid && procs.contains(s.pid))
        .filter(|s| !leaky.contains(&s.pid))
        .filter(|s| !skipped().any(|r| procs.in_tree(s.pid, *r)))
        .fold(HashMap::new(), |mut m, s| {
            *m.entry(s.pid).or_insert(false) |= s.active;
            m
        });
    let mut out: Vec<(u32, bool)> = cand
        .iter()
        .filter(|(pid, _)| !procs.ancestors(**pid).any(|a| cand.contains_key(&a)))
        .map(|(p, a)| (*p, *a))
        .collect();
    out.sort_by_key(|&(pid, active)| (!active, pid));
    out.into_iter().take(cap).map(|(p, _)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use streak_core::config::exe_matches;

    fn sess(pids: &[u32]) -> Vec<SessionPid> {
        pids.iter()
            .map(|&pid| SessionPid { pid, active: true })
            .collect()
    }

    #[test]
    fn snapshot_sees_self() {
        let t = ProcTable::snapshot().unwrap();
        assert!(t.contains(std::process::id()));
        assert!(!t.is_empty());
    }

    #[test]
    fn roots_skip_children_of_matches() {
        // 10 discord -> 11 discord (helper); 20 discord (second instance)
        let t = ProcTable::from_entries(&[
            (1, 0, "explorer.exe"),
            (10, 1, "Discord.exe"),
            (11, 10, "Discord.exe"),
            (20, 1, "discord.EXE"),
            (30, 1, "cs2.exe"),
        ]);
        let r = t.roots_for(|e| e.eq_ignore_ascii_case("discord.exe"));
        assert_eq!(r, vec![10, 20]);
    }

    #[test]
    fn tree_membership() {
        let t = ProcTable::from_entries(&[(1, 0, "a"), (2, 1, "b"), (3, 2, "c"), (4, 1, "d")]);
        assert!(t.in_tree(3, 1));
        assert!(t.in_tree(3, 3));
        assert!(!t.in_tree(4, 2));
        assert_eq!(t.ancestors(3).collect::<Vec<_>>(), vec![2, 1]);
    }

    #[test]
    fn cycles_terminate() {
        let t = ProcTable::from_entries(&[(2, 3, "a"), (3, 2, "b")]);
        assert!(t.ancestors(2).count() <= MAX_DEPTH);
    }

    #[test]
    fn rest_rules() {
        // steam(5) -> cs2(6) -> cs2 helper(7);  chrome(8) -> chrome helper(9);  streak(50);  other(60)
        let t = ProcTable::from_entries(&[
            (1, 0, "explorer.exe"),
            (5, 1, "steam.exe"),
            (6, 5, "cs2.exe"),
            (7, 6, "cs2helper.exe"),
            (8, 1, "chrome.exe"),
            (9, 8, "chrome.exe"),
            (50, 1, "streak.exe"),
            (60, 1, "other.exe"),
        ]);
        let plan = plan_system(&t, &sess(&[5, 6, 7, 8, 9, 50, 60, 999]), &[6], &[], 50, 24);
        // steam leaks cs2 -> skipped; 6/7 mapped; 9 nested in 8; 50 is us; 999 dead
        assert_eq!(plan, vec![8, 60]);
    }

    #[test]
    fn rest_cap_prefers_active() {
        let t = ProcTable::from_entries(&[(1, 0, "x"), (2, 1, "a"), (3, 1, "b"), (4, 1, "c")]);
        let s = vec![
            SessionPid {
                pid: 2,
                active: false,
            },
            SessionPid {
                pid: 3,
                active: true,
            },
            SessionPid {
                pid: 4,
                active: false,
            },
        ];
        // process 1 has no session, so 2/3/4 are all top-most
        assert_eq!(plan_system(&t, &s, &[], &[], 0, 2), vec![3, 2]);
    }

    /// explorer(1) -> launcher(2) -> mixer(3) -> mixer helper(4); other(5); discord(6) -> plugin(7)
    fn exclude_table() -> ProcTable {
        ProcTable::from_entries(&[
            (1, 0, "explorer.exe"),
            (2, 1, "launcher.exe"),
            (3, 2, "Mixer.exe"),
            (4, 3, "mixerhelper.exe"),
            (5, 1, "other.exe"),
            (6, 1, "discord.exe"),
            (7, 6, "plugin.exe"),
        ])
    }

    fn roots(t: &ProcTable, names: &[&str]) -> Vec<u32> {
        let list: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
        t.roots_for(|e| exe_matches(&list, e))
    }

    #[test]
    fn excluded_app_and_its_children_are_left_out() {
        let t = exclude_table();
        let ex = roots(&t, &["mixer.exe"]);
        assert_eq!(ex, vec![3]);
        let plan = plan_system(&t, &sess(&[3, 4, 5]), &[], &ex, 0, 24);
        assert_eq!(plan, vec![5]);
        // the helper is left out even if only it has a session
        assert_eq!(plan_system(&t, &sess(&[4]), &[], &ex, 0, 24), vec![]);
    }

    #[test]
    fn ancestors_of_an_excluded_app_are_not_captured() {
        let t = exclude_table();
        let ex = roots(&t, &["mixer.exe"]);
        // capturing 1 or 2 would include the excluded tree; their other children still count
        let plan = plan_system(&t, &sess(&[1, 2, 5]), &[], &ex, 0, 24);
        assert_eq!(plan, vec![5]);
    }

    #[test]
    fn mapped_app_keeps_its_track_when_also_excluded() {
        let t = exclude_table();
        let mapped = roots(&t, &["discord.exe"]);
        let ex = roots(&t, &["discord.exe", "plugin.exe"]);
        // discord's root stays a mapped root (the manager captures those), nothing of it is in Rest
        assert_eq!(mapped, vec![6]);
        let plan = plan_system(&t, &sess(&[5, 6, 7]), &mapped, &ex, 0, 24);
        assert_eq!(plan, vec![5]);
    }

    #[test]
    fn excluding_an_app_that_is_not_running_changes_nothing() {
        let t = exclude_table();
        let ex = roots(&t, &["absent.exe"]);
        let s = sess(&[2, 4, 5]);
        assert_eq!(
            plan_system(&t, &s, &[], &ex, 0, 24),
            plan_system(&t, &s, &[], &[], 0, 24)
        );
    }
}
