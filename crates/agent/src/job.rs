//! Windows Job Objects and process spawning.
//!
//! Every app runs in its own job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. The child is
//! created suspended, assigned to the job, then resumed, so no grandchild can escape the job.
//! Closing the job handle (or the agent exiting) kills the whole process tree.

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6TABLE_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
    TCP_TABLE_OWNER_PID_LISTENER,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
    PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::JobObjects::{
    JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList, QueryInformationJobObject,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_READ,
};
use windows::Win32::System::Threading::{
    OpenThread, ResumeThread, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, THREAD_SUSPEND_RESUME,
};

/// Owned job handle. Dropping it kills every process still in the job.
pub struct Job(HANDLE);

// A job handle is a kernel object handle, safe to use from any thread.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    pub fn new() -> Result<Self> {
        unsafe {
            let h = CreateJobObjectW(None, PCWSTR::null()).context("CreateJobObjectW failed")?;
            let job = Job(h);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .context("SetInformationJobObject failed")?;
            Ok(job)
        }
    }

    fn assign(&self, child: &Child) -> Result<()> {
        let Some(raw) = child.raw_handle() else {
            bail!("The process exited before it could be added to its job.");
        };
        unsafe {
            AssignProcessToJobObject(self.0, HANDLE(raw as _))
                .context("AssignProcessToJobObject failed")
        }
    }

    /// Kill every process in the job.
    pub fn terminate(&self, exit_code: u32) {
        unsafe {
            let _ = TerminateJobObject(self.0, exit_code);
        }
    }

    /// Ids of every process currently in the job.
    pub fn process_ids(&self) -> Vec<u32> {
        // Header is two u32 counters, then a ULONG_PTR array.
        let mut buf = vec![0usize; 2 + 1024];
        unsafe {
            let ok = QueryInformationJobObject(
                Some(self.0),
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr() as *mut _,
                (buf.len() * std::mem::size_of::<usize>()) as u32,
                None,
            );
            if ok.is_err() {
                return vec![];
            }
            let list = &*(buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST);
            let n = list.NumberOfProcessIdsInList as usize;
            let ids = std::slice::from_raw_parts(list.ProcessIdList.as_ptr(), n);
            ids.iter().map(|&p| p as u32).collect()
        }
    }

    /// Total user plus kernel CPU time of all processes ever in the job, in 100 ns units.
    pub fn cpu_time(&self) -> u64 {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            let ok = QueryInformationJobObject(
                Some(self.0),
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _,
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            );
            if ok.is_err() {
                return 0;
            }
        }
        (info.TotalUserTime + info.TotalKernelTime) as u64
    }
}

/// Working set of a process in bytes, or 0 when it cannot be read.
pub fn memory_of(pid: u32) -> u64 {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return 0;
        };
        let mut c = PROCESS_MEMORY_COUNTERS::default();
        let ok = GetProcessMemoryInfo(
            h,
            &mut c,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        );
        let _ = CloseHandle(h);
        if ok.is_ok() {
            c.WorkingSetSize as u64
        } else {
            0
        }
    }
}

/// User plus kernel CPU time of a process in 100 ns units, or None when it cannot be read.
pub fn cpu_time_of(pid: u32) -> Option<u64> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut created, mut exited, mut kernel, mut user) = Default::default();
        let ok = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user);
        let _ = CloseHandle(h);
        ok.ok()?;
        let ticks = |t: windows::Win32::Foundation::FILETIME| {
            ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
        };
        Some(ticks(kernel) + ticks(user))
    }
}

/// Executable file name of a process, e.g. "node.exe".
pub fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().map(str::to_string)
    }
}

/// Every process on the machine as (pid, parent pid, executable file name).
pub fn processes() -> Vec<(u32, u32, String)> {
    let mut out = vec![];
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            out.push((
                e.th32ProcessID,
                e.th32ParentProcessID,
                String::from_utf16_lossy(&e.szExeFile[..len]),
            ));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        info: *mut std::ffi::c_void,
        len: u32,
        ret: *mut u32,
    ) -> i32;
}

/// `ProcessCommandLineInformation`, Windows 8.1 and later.
const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;

/// What a process runs and from where.
#[derive(Clone)]
pub struct ProcInfo {
    pub cmd: String,
    /// Start time in FILETIME ticks.
    pub started: u64,
    /// Current folder, when it can be read.
    pub cwd: Option<String>,
}

/// Command line, start time and current folder of a process, or None when it cannot be read,
/// e.g. a protected system process.
pub fn process_info(pid: u32) -> Option<ProcInfo> {
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        max: u16,
        buffer: *const u16,
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut created, mut exited, mut kernel, mut user) = Default::default();
        let times = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user);
        // The longest command line is 32767 UTF-16 units, after a UNICODE_STRING header.
        let mut buf = vec![0u64; 8200];
        let mut ret = 0u32;
        let status = NtQueryInformationProcess(
            h,
            PROCESS_COMMAND_LINE_INFORMATION,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            &mut ret,
        );
        let _ = CloseHandle(h);
        if status < 0 || times.is_err() {
            return None;
        }
        let s = &*(buf.as_ptr() as *const UnicodeString);
        let cmd = if s.buffer.is_null() {
            String::new()
        } else {
            String::from_utf16_lossy(std::slice::from_raw_parts(s.buffer, s.length as usize / 2))
        };
        Some(ProcInfo {
            cmd,
            started: (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64,
            cwd: current_dir(pid),
        })
    }
}

/// `ProcessBasicInformation` and `ProcessWow64Information`.
const PROCESS_BASIC_INFORMATION: u32 = 0;
const PROCESS_WOW64_INFORMATION: u32 = 26;

/// Current folder of a 64-bit process, read from its process parameters. There is no API
/// for it: `npm start` runs `node server.js`, so this is how a relative script is placed.
fn current_dir(pid: u32) -> Option<String> {
    #[repr(C)]
    #[derive(Default)]
    struct BasicInfo {
        exit_status: isize,
        peb: usize,
        affinity: usize,
        base_priority: isize,
        pid: usize,
        parent: usize,
    }
    unsafe fn read<T: Default>(h: HANDLE, addr: usize) -> Option<T> {
        let mut v = T::default();
        ReadProcessMemory(
            h,
            addr as *const std::ffi::c_void,
            &mut v as *mut T as *mut std::ffi::c_void,
            std::mem::size_of::<T>(),
            None,
        )
        .ok()?;
        Some(v)
    }
    if cfg!(not(target_pointer_width = "64")) {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?;
        let dir = (|| {
            // A 32-bit process lays its parameters out differently.
            let mut wow = 0usize;
            let st = NtQueryInformationProcess(
                h,
                PROCESS_WOW64_INFORMATION,
                (&mut wow as *mut usize).cast(),
                std::mem::size_of::<usize>() as u32,
                std::ptr::null_mut(),
            );
            if st < 0 || wow != 0 {
                return None;
            }
            let mut bi = BasicInfo::default();
            let st = NtQueryInformationProcess(
                h,
                PROCESS_BASIC_INFORMATION,
                (&mut bi as *mut BasicInfo).cast(),
                std::mem::size_of::<BasicInfo>() as u32,
                std::ptr::null_mut(),
            );
            if st < 0 || bi.peb == 0 {
                return None;
            }
            // PEB.ProcessParameters, then its CurrentDirectory.DosPath (a UNICODE_STRING).
            // Every value read here comes from the other process's own memory, which it can
            // write: treat it as untrusted.
            let params: usize = read(h, bi.peb.checked_add(0x20)?)?;
            let len: u16 = read(h, params.checked_add(0x38)?)?;
            let buffer: usize = read(h, params.checked_add(0x40)?)?;
            if buffer == 0 || len == 0 || !len.is_multiple_of(2) {
                return None;
            }
            let mut text = vec![0u16; len as usize / 2];
            // Copy exactly the bytes the buffer holds, never the length the process claims.
            ReadProcessMemory(
                h,
                buffer as *const std::ffi::c_void,
                text.as_mut_ptr().cast(),
                text.len() * 2,
                None,
            )
            .ok()?;
            Some(String::from_utf16_lossy(&text))
        })();
        let _ = CloseHandle(h);
        dir
    }
}

/// End processes, then wait up to 3 seconds for each to exit so its ports are free.
pub fn kill(pids: &[u32]) {
    let mut handles = vec![];
    unsafe {
        for &pid in pids {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                let _ = TerminateProcess(h, 1);
                handles.push(h);
            }
        }
        for h in handles {
            WaitForSingleObject(h, 3000);
            let _ = CloseHandle(h);
        }
    }
}

/// Every listening TCP socket on the machine as (owning pid, port), IPv4 and IPv6.
pub fn listening_ports() -> Vec<(u32, u16)> {
    let mut out: Vec<(u32, u16)> = listeners().into_iter().map(|l| (l.pid, l.port)).collect();
    out.dedup();
    out
}

/// A listening TCP socket: the process that owns it, its port and the address it is bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Listener {
    pub pid: u32,
    pub port: u16,
    pub addr: std::net::IpAddr,
}

/// Every listening TCP socket on the machine, IPv4 and IPv6, sorted by pid and port.
pub fn listeners() -> Vec<Listener> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let mut out = vec![];
    for family in [AF_INET.0 as u32, AF_INET6.0 as u32] {
        let mut size = 0u32;
        unsafe {
            let _ = GetExtendedTcpTable(
                None,
                &mut size,
                false,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            );
            if size == 0 {
                continue;
            }
            let mut buf = vec![0u8; size as usize + 1024];
            size = buf.len() as u32;
            if GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
                false,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            ) != 0
            {
                continue;
            }
            let port = |p: u32| u16::from_be(p as u16);
            if family == AF_INET.0 as u32 {
                let t = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
                let rows = std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize);
                // The address is in network byte order, as the bytes lie in memory.
                out.extend(rows.iter().map(|r| Listener {
                    pid: r.dwOwningPid,
                    port: port(r.dwLocalPort),
                    addr: IpAddr::V4(Ipv4Addr::from(r.dwLocalAddr.to_ne_bytes())),
                }));
            } else {
                let t = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
                let rows = std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize);
                out.extend(rows.iter().map(|r| Listener {
                    pid: r.dwOwningPid,
                    port: port(r.dwLocalPort),
                    addr: IpAddr::V6(Ipv6Addr::from(r.ucLocalAddr)),
                }));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Resume every thread of a process that was created with `CREATE_SUSPENDED`.
fn resume_process(pid: u32) -> Result<()> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)
            .context("CreateToolhelp32Snapshot failed")?;
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = 0;
        let mut ok = Thread32First(snap, &mut entry).is_ok();
        while ok {
            if entry.th32OwnerProcessID == pid {
                if let Ok(t) = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) {
                    ResumeThread(t);
                    let _ = CloseHandle(t);
                    resumed += 1;
                }
            }
            ok = Thread32Next(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        if resumed == 0 {
            bail!("Could not resume process {pid}.");
        }
        Ok(())
    }
}

/// The app port from its PORT variable, if set to a valid number.
pub fn port_of(env: &BTreeMap<String, String>) -> Option<u16> {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PORT"))
        .and_then(|(_, v)| v.trim().parse().ok())
        .filter(|p| *p != 0)
}

/// TCP port ranges Windows keeps from every program: the excluded port ranges that Hyper-V,
/// WSL and WinNAT reserve, plus any an administrator added with `netsh ... add excludedportrange`.
/// Binding a port in one fails with WSAEACCES (10013), whatever the account. Read from netsh
/// and kept for 30 seconds: the ranges move when a virtual machine or WSL starts.
pub fn excluded_ranges() -> Vec<(u16, u16)> {
    /// The ranges, and when they were read.
    type Cached = Option<(std::time::Instant, Vec<(u16, u16)>)>;
    static CACHE: std::sync::Mutex<Cached> = std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    if let Some((_, ranges)) = cache
        .as_ref()
        .filter(|(at, _)| at.elapsed() < std::time::Duration::from_secs(30))
    {
        return ranges.clone();
    }
    let mut ranges = vec![];
    for family in ["ipv4", "ipv6"] {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new(system_tool("netsh.exe"))
            .args([
                "interface",
                family,
                "show",
                "excludedportrange",
                "protocol=tcp",
            ])
            .creation_flags(CREATE_NO_WINDOW.0)
            .output();
        if let Ok(out) = out {
            ranges.extend(parse_excluded_ranges(&String::from_utf8_lossy(&out.stdout)));
        }
    }
    ranges.sort_unstable();
    ranges.dedup();
    *cache = Some((std::time::Instant::now(), ranges.clone()));
    ranges
}

/// Parse `netsh interface ipv4 show excludedportrange protocol=tcp`: a header, then one
/// `start  end` line per range, with `*` after the ones an administrator added.
fn parse_excluded_ranges(text: &str) -> Vec<(u16, u16)> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let lo: u16 = it.next()?.parse().ok()?;
            let hi: u16 = it.next()?.parse().ok()?;
            (lo <= hi).then_some((lo, hi))
        })
        .collect()
}

/// The excluded range `port` falls in, if Windows reserves it.
pub fn reserved_range(port: u16) -> Option<(u16, u16)> {
    excluded_ranges()
        .into_iter()
        .find(|(lo, hi)| (*lo..=*hi).contains(&port))
}

/// A port for `PORT=auto`: `prefer`, the port of the last run, when it is still free, so URLs
/// and bookmarks keep working; else the first free port from 3000 up. Reserved ports, ports in
/// use and `avoid`, the ports other apps are set to, are skipped.
pub fn free_port(prefer: Option<u16>, avoid: &[u16]) -> Option<u16> {
    let listening: Vec<u16> = listening_ports().into_iter().map(|(_, p)| p).collect();
    let excluded = excluded_ranges();
    let free = |p: u16| {
        !avoid.contains(&p)
            && !listening.contains(&p)
            && !excluded.iter().any(|(lo, hi)| (*lo..=*hi).contains(&p))
            && std::net::TcpListener::bind(("0.0.0.0", p)).is_ok()
    };
    prefer
        .filter(|p| free(*p))
        .or_else(|| (3000..=65535).find(|p| free(*p)))
}

/// The full path of a program in the Windows system folder (System32). The agent runs as
/// LocalSystem and sets each child's PATH, which Windows searches before System32 for a bare
/// name: a `cmd.exe` placed in a tool or app folder would otherwise run instead.
pub fn system_tool(name: &str) -> std::path::PathBuf {
    let mut buf = [0u16; 260];
    // SAFETY: the buffer is valid for its length; the call writes at most that many units.
    let n =
        unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) }
            as usize;
    let dir = if n > 0 && n < buf.len() {
        std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]))
    } else {
        std::path::PathBuf::from(r"C:\Windows\System32")
    };
    dir.join(name)
}

const NO_CWD_IN_PATH: &str = "NoDefaultCurrentDirectoryInExePath";

/// npm settings that make installs ride out a flaky connection: more retries, with longer
/// waits between them, than npm's 2 retries of at most 60 seconds. Under the service the npm
/// cache starts empty, so a first `npm ci` downloads every package and one ECONNRESET late
/// in a long download used to fail the whole run. Only what the app's env and the agent's
/// own environment leave unset.
fn npm_retries(env: &BTreeMap<String, String>) -> Vec<(&'static str, &'static str)> {
    [
        ("npm_config_fetch_retries", "6"),
        ("npm_config_fetch_retry_mintimeout", "20000"),
        ("npm_config_fetch_retry_maxtimeout", "120000"),
    ]
    .into_iter()
    .filter(|(k, _)| {
        !env.keys().any(|e| e.eq_ignore_ascii_case(k)) && std::env::var_os(k).is_none()
    })
    .collect()
}

/// Asks a program that runs as another account to stop, by being dropped. The agent does not
/// share a console with it, so it cannot send Ctrl+Break itself: see `runas`.
pub type Stopper = tokio::sync::oneshot::Sender<()>;

/// Spawn `command` through `cmd.exe` inside a new job: as the agent's own account, or as
/// `run_as`. Keep the stopper for as long as the program should run.
pub fn spawn_in_job(
    cwd: &Path,
    command: &str,
    env: &BTreeMap<String, String>,
    run_as: Option<&str>,
) -> Result<(Child, Job, Option<Stopper>)> {
    if !cwd.is_dir() {
        bail!(
            "Folder {} does not exist. Check the app folder in Settings.",
            cwd.display()
        );
    }
    let job = Job::new()?;
    let mut vars = env.clone();
    // ASP.NET Core ignores PORT. Map it, unless the app sets its own URLs.
    if let Some(port) = port_of(env) {
        let has = |n: &str| env.keys().any(|k| k.eq_ignore_ascii_case(n));
        if ![
            "ASPNETCORE_URLS",
            "ASPNETCORE_HTTP_PORTS",
            "ASPNETCORE_HTTPS_PORTS",
            "URLS",
        ]
        .iter()
        .any(|n| has(n))
        {
            vars.insert("ASPNETCORE_URLS".into(), format!("http://*:{port}"));
        }
    }
    for (k, v) in npm_retries(env) {
        vars.insert(k.into(), v.into());
    }
    if let Some(path) = path_with_tool_dir(command, env) {
        vars.retain(|k, _| !k.eq_ignore_ascii_case("PATH"));
        vars.insert("PATH".into(), path);
    }
    // Hardened servers set this to stop cmd.exe finding programs in the current folder.
    // Commands like `start.bat` must resolve inside the app folder the admin chose.
    let no_cwd = !env.keys().any(|k| k.eq_ignore_ascii_case(NO_CWD_IN_PATH));
    let flags = CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
    let mut launch = None;
    let mut cmd;
    if let Some(account) = run_as {
        // The helper gets nothing of the app's: it runs with the agent's rights.
        cmd = Command::new(std::env::current_exe().context("Cannot find the agent's program")?);
        cmd.arg("exec-as")
            .current_dir(system_tool(""))
            .stdin(Stdio::piped())
            .creation_flags((flags | CREATE_NO_WINDOW).0);
        let mut line = serde_json::to_vec(&crate::runas::Launch {
            account: account.into(),
            cwd: cwd.into(),
            command: command.into(),
            vars,
            drop: no_cwd.then(|| NO_CWD_IN_PATH.into()).into_iter().collect(),
        })?;
        line.push(b'\n');
        launch = Some(line);
    } else {
        cmd = Command::new(system_tool("cmd.exe"));
        cmd.raw_arg(format!("/d /s /c \"{command}\""))
            .current_dir(cwd);
        if no_cwd {
            cmd.env_remove(NO_CWD_IN_PATH);
        }
        cmd.envs(vars).stdin(Stdio::null()).creation_flags(flags.0);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Cannot start \"{command}\""))?;
    let pid = child.id().unwrap_or(0);
    if let Err(e) = job.assign(&child).and_then(|_| resume_process(pid)) {
        // The child may not be in the job, so end it directly too.
        let _ = child.start_kill();
        job.terminate(1);
        return Err(e);
    }
    let stopper = launch.zip(child.stdin.take()).map(|(line, mut stdin)| {
        let (stopper, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            // When this fails the helper has ended, and its exit says so.
            if stdin.write_all(&line).await.is_ok() && stdin.flush().await.is_ok() {
                let _ = stopped.await;
            }
        });
        stopper
    });
    Ok((child, job, stopper))
}

/// When a command starts with an absolute executable path (as the detector writes them),
/// put that folder first on PATH. `npm.cmd` then finds `node.exe` even when the agent runs as
/// LocalSystem, whose PATH does not include per-user installs.
fn path_with_tool_dir(command: &str, env: &BTreeMap<String, String>) -> Option<String> {
    let first = command.trim_start();
    let exe = if let Some(rest) = first.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        first.split_whitespace().next()?
    };
    let dir = Path::new(exe)
        .parent()
        .filter(|d| d.is_absolute() && d.is_dir())?;
    let base = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    Some(format!("{};{base}", dir.display()))
}

/// Whether the agent, and so its apps, runs as LocalSystem, as the installed service does.
/// LocalSystem's profile is the system profile, which no other account has.
pub fn runs_as_local_system() -> bool {
    std::env::var("USERPROFILE").is_ok_and(|p| {
        p.trim_end_matches('\\')
            .to_ascii_lowercase()
            .ends_with(r"\config\systemprofile")
    })
}

/// A line a program printed. Most print UTF-8. What is not, such as the messages of cmd.exe on
/// a Windows in another language, is in the code page of the console.
pub fn output_text(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{
        MultiByteToWideChar, CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
    };
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let mut wide = vec![0u16; bytes.len()];
    // SAFETY: the buffers are valid for their lengths; one byte never gives more than one unit.
    let n = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut wide),
        )
    };
    if n <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&wide[..n as usize])
}

/// Ask the process group to stop, like pressing Ctrl+Break in its console.
pub fn send_ctrl_break(pid: u32) -> bool {
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid).is_ok() }
}

/// Services have no console, so Ctrl+Break cannot be delivered. Give the agent a hidden one
/// that child processes share.
pub fn ensure_hidden_console() {
    use windows::Win32::System::Console::{AllocConsole, GetConsoleWindow, SetConsoleCtrlHandler};
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    // Every app on this console can send it a Ctrl+C or Ctrl+Break that reaches the agent too,
    // as `uvicorn --reload` does on each code change. Without a handler it would end the agent.
    unsafe extern "system" fn ignore(_: u32) -> windows::core::BOOL {
        true.into()
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ignore), true);
        if AllocConsole().is_ok() {
            let w = GetConsoleWindow();
            if !w.is_invalid() {
                let _ = ShowWindow(w, SW_HIDE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[test]
    fn parses_netsh_excluded_ranges() {
        let text = "\nProtocol tcp Port Exclusion Ranges\n\nStart Port    End Port\n----------    --------\n      1026        1125\n      5357        5357     *\n     49152       49251\n\n* - Administered port exclusions.\n";
        assert_eq!(
            parse_excluded_ranges(text),
            vec![(1026, 1125), (5357, 5357), (49152, 49251)]
        );
        assert!(parse_excluded_ranges("").is_empty());
    }

    #[test]
    fn output_that_is_not_utf8_has_no_replacement_characters() {
        assert_eq!(output_text("שלום é".as_bytes()), "שלום é");
        let s = output_text(b"caf\x82 ok");
        assert!(s.starts_with("caf") && s.ends_with(" ok"), "{s}");
        assert!(!s.contains('\u{fffd}'), "{s}");
    }

    #[test]
    fn free_port_prefers_the_last_one_and_skips_avoided() {
        let p = free_port(None, &[]).unwrap();
        assert!(p >= 3000);
        assert_eq!(free_port(Some(p), &[]), Some(p));
        assert_ne!(free_port(Some(p), &[p]), Some(p));
        // A port that is held is not offered.
        let held = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let taken = held.local_addr().unwrap().port();
        assert_ne!(free_port(Some(taken), &[]), Some(taken));
    }

    /// A script in the app folder runs even when the agent inherited
    /// NoDefaultCurrentDirectoryInExePath (set on hardened servers and some shells).
    #[tokio::test]
    async fn port_is_passed_to_aspnet_core() {
        let env = BTreeMap::from([("PORT".to_string(), "4567".to_string())]);
        let (mut child, _job, _) =
            spawn_in_job(&std::env::temp_dir(), "echo %ASPNETCORE_URLS%", &env, None).unwrap();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .await
            .unwrap();
        child.wait().await.unwrap();
        assert_eq!(out.trim(), "http://*:4567");
    }

    #[test]
    fn npm_retries_leave_the_apps_own_settings() {
        let none = npm_retries(&BTreeMap::new());
        if std::env::var_os("npm_config_fetch_retries").is_none() {
            assert!(none.contains(&("npm_config_fetch_retries", "6")));
        }
        let env = BTreeMap::from([("NPM_CONFIG_FETCH_RETRIES".to_string(), "1".to_string())]);
        assert!(!npm_retries(&env)
            .iter()
            .any(|(k, _)| *k == "npm_config_fetch_retries"));
    }

    #[tokio::test]
    async fn runs_script_from_app_folder() {
        let dir = std::env::temp_dir().join(format!("keeprun-job-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("run.cmd"), "@echo from-folder\r\n").unwrap();
        let (mut child, _job, _) = spawn_in_job(&dir, "run.cmd", &BTreeMap::new(), None).unwrap();
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .await
            .unwrap();
        let status = child.wait().await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(status.success(), "exit {status:?}");
        assert!(out.contains("from-folder"), "output: {out}");
    }
}
