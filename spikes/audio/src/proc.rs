use std::collections::HashSet;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::*;

#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub exe: String, // lowercase
}

pub fn snapshot() -> Vec<Proc> {
    let mut out = Vec::new();
    unsafe {
        let Ok(h) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(h, &mut e).is_ok() {
            loop {
                let n = e
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(e.szExeFile.len());
                out.push(Proc {
                    pid: e.th32ProcessID,
                    ppid: e.th32ParentProcessID,
                    exe: String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase(),
                });
                if Process32NextW(h, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(h);
    }
    out
}

/// Root processes for an exe name: matches whose parent is not itself a match.
pub fn roots_for_exes(procs: &[Proc], exes: &[String]) -> Vec<u32> {
    let m: Vec<&Proc> = procs.iter().filter(|p| exes.contains(&p.exe)).collect();
    let pids: HashSet<u32> = m.iter().map(|p| p.pid).collect();
    m.iter()
        .filter(|p| !pids.contains(&p.ppid))
        .map(|p| p.pid)
        .collect()
}

pub fn alive(procs: &[Proc], pid: u32) -> bool {
    procs.iter().any(|p| p.pid == pid)
}

/// pid plus all descendants.
pub fn tree(procs: &[Proc], root: u32) -> HashSet<u32> {
    let mut set = HashSet::from([root]);
    loop {
        let before = set.len();
        for p in procs {
            if set.contains(&p.ppid) && p.pid != p.ppid {
                set.insert(p.pid);
            }
        }
        if set.len() == before {
            break;
        }
    }
    set
}
