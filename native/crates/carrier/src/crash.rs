//! Crash reports, for Rainy and for the Host. The Host compiles this file as a module of its own (`#[path]` in
//! `host/src/main.rs`), so it uses nothing but std and windows-sys.
//!
//! The first panic of a run leaves `<folder>/<process>-<UTC yyyyMMdd-HHmmss>-<pid>.txt`: what it said, where, on
//! which thread, and the stack. On Windows a minidump of the process goes beside it (`.dmp`: every thread's stack and
//! the loaded modules, which a debugger reads with the build's symbols). A fault Rust never sees, such as an access
//! violation in a graphics driver, leaves the same two files through Windows' last-chance exception filter, which then
//! hands the fault on as before. Each process keeps its newest reports. Nothing is uploaded: the diagnostics zip packs
//! them when the user exports it.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// The folder of crash reports, in Rainy's user-data folder and in the Host's home.
pub const FOLDER: &str = "crashes";
/// Reports (with their dumps) each process keeps; writing one more removes the oldest.
const KEEP: usize = 8;
/// In the folder: the newest report the user was told about (`unseen`).
const SEEN: &str = "seen";

struct Reporter {
    folder: PathBuf,
    process: &'static str,
    version: &'static str,
    /// Also print each report on stderr, which the carrier keeps in `host.log` for every Host, local or not.
    echo: bool,
}

static REPORTER: OnceLock<Reporter> = OnceLock::new();
/// Set by the first crash of a run; another (a second thread's panic, a fault while writing) writes nothing.
static CRASHED: AtomicBool = AtomicBool::new(false);
static LAST: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Report the first panic of this run, before the panic hook installed earlier runs, and on Windows an unhandled native
/// exception. `process` begins the file names (`rainy`, `host`). Only the first call has an effect.
pub fn install(folder: PathBuf, process: &'static str, version: &'static str, echo: bool) {
    if REPORTER.set(Reporter { folder, process, version, echo }).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(reporter) = REPORTER.get()
            && !CRASHED.swap(true, Ordering::SeqCst)
        {
            let thread = std::thread::current();
            let stack = std::backtrace::Backtrace::force_capture();
            let crash = Crash::Panic {
                thread: thread.name().unwrap_or("<unnamed>"),
                message: info.payload_as_str().unwrap_or("Box<dyn Any>"),
                location: info.location().map(ToString::to_string),
                stack: format!("{stack:#}"),
            };
            reporter.write(&crash, std::ptr::null());
        }
        previous(info);
    }));
    #[cfg(windows)]
    windows::catch_faults();
}

/// The report this run's crash left, to name it where the crash is shown.
pub fn last_report() -> Option<PathBuf> {
    LAST.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The newest report of `process` in `folder` when the user has not been told about it yet, which this call records:
/// each crash is mentioned once, on the next start.
pub fn unseen(folder: &Path, process: &str) -> Option<PathBuf> {
    let newest = stems(folder, process).pop()?;
    let seen = std::fs::read_to_string(folder.join(SEEN)).unwrap_or_default();
    if newest.as_str() <= seen.trim() {
        return None;
    }
    let _ = std::fs::write(folder.join(SEEN), &newest);
    Some(folder.join(format!("{newest}.txt")))
}

/// What crashed.
enum Crash<'a> {
    Panic { thread: &'a str, message: &'a str, location: Option<String>, stack: String },
    /// An exception Windows raised (`code`, an NTSTATUS such as 0xC0000005) at `address`, on thread `thread`.
    #[cfg_attr(not(windows), allow(dead_code))]
    Fault { code: u32, address: usize, thread: u32 },
}

impl Reporter {
    /// Write the dump (first: it needs the least of a process in trouble), then the report; keep the newest.
    fn write(&self, crash: &Crash<'_>, exception: *const c_void) {
        let (stamp, time) = utc(SystemTime::now());
        let pid = std::process::id();
        let stem = format!("{}-{stamp}-{pid}", self.process);
        let _ = std::fs::create_dir_all(&self.folder);
        #[cfg(windows)]
        let dump = windows::write_dump(&self.folder.join(format!("{stem}.dmp")), exception).then(|| format!("{stem}.dmp"));
        #[cfg(not(windows))]
        let dump: Option<String> = {
            let _ = exception;
            None
        };
        let text = report_text(&Header { process: self.process, version: self.version, time: &time, pid, base: base() }, crash, dump.as_deref());
        if self.echo {
            eprintln!("{text}");
        }
        let path = self.folder.join(format!("{stem}.txt"));
        if std::fs::write(&path, &text).is_ok() {
            *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(path);
        }
        prune(&self.folder, self.process, KEEP);
    }
}

struct Header<'a> {
    process: &'a str,
    version: &'a str,
    time: &'a str,
    pid: u32,
    /// Where the executable is loaded, which turns the stack's addresses into offsets in it.
    base: Option<usize>,
}

fn report_text(header: &Header<'_>, crash: &Crash<'_>, dump: Option<&str>) -> String {
    let mut lines = vec![
        "Rainy crash report".to_owned(),
        format!("Process: {} {}, pid {} ({} {})", header.process, header.version, header.pid, std::env::consts::OS, std::env::consts::ARCH),
        format!("Time: {}", header.time),
    ];
    match crash {
        Crash::Panic { thread, message, location, .. } => {
            lines.push(format!("Thread: {thread}"));
            lines.push(format!("Panic: {message}"));
            if let Some(location) = location {
                lines.push(format!("At: {location}"));
            }
        }
        Crash::Fault { code, address, thread } => {
            lines.push(format!("Thread: id {thread}"));
            lines.push(format!("Fault: exception {code:#010X} at {address:#x}"));
        }
    }
    if let Some(dump) = dump {
        lines.push(format!("Minidump: {dump}"));
    }
    if let Some(base) = header.base {
        lines.push(format!("Executable base: {base:#x}"));
    }
    if let Crash::Panic { stack, .. } = crash {
        lines.push(String::new());
        lines.push("Stack:".to_owned());
        lines.push(stack.trim_end().to_owned());
    }
    lines.join("\n") + "\n"
}

/// The reports of `process` in `folder`, as file names without `.txt`, oldest first: the names sort by time.
fn stems(folder: &Path, process: &str) -> Vec<String> {
    let prefix = format!("{process}-");
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut stems: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter_map(|name| name.strip_prefix(&prefix).is_some().then(|| name.strip_suffix(".txt").map(str::to_owned)).flatten())
        .collect();
    stems.sort();
    stems
}

/// Remove all but the newest `keep` reports of `process`, each with its dump.
fn prune(folder: &Path, process: &str, keep: usize) {
    let stems = stems(folder, process);
    for stem in &stems[..stems.len().saturating_sub(keep)] {
        let _ = std::fs::remove_file(folder.join(format!("{stem}.txt")));
        let _ = std::fs::remove_file(folder.join(format!("{stem}.dmp")));
    }
}

/// `time` in UTC, for a file name (`20261128-130512`) and to read (`2026-11-28 13:05:12 UTC`).
fn utc(time: SystemTime) -> (String, String) {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let (days, rest) = ((seconds / 86_400) as i64, seconds % 86_400);
    let (hour, minute, second) = (rest / 3600, rest % 3600 / 60, rest % 60);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's `civil_from_days`).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (
        format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}"),
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC"),
    )
}

#[cfg(windows)]
fn base() -> Option<usize> {
    Some(windows::base())
}

#[cfg(not(windows))]
fn base() -> Option<usize> {
    None
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle as _;
    use std::path::Path;
    use std::sync::OnceLock;
    use std::sync::atomic::Ordering;

    use windows_sys::Win32::System::Diagnostics::Debug::{
        EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpNormal,
        MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules, MiniDumpWriteDump, SetUnhandledExceptionFilter,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId};

    use super::{CRASHED, Crash, REPORTER};

    /// The filter that was in place before ours, which ours hands each fault on to.
    static PREVIOUS: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();

    pub(super) fn catch_faults() {
        // SAFETY: the filter is a function that lives as long as the process.
        let previous = unsafe { SetUnhandledExceptionFilter(Some(filter)) };
        let _ = PREVIOUS.set(previous);
    }

    pub(super) unsafe extern "system" fn filter(pointers: *const EXCEPTION_POINTERS) -> i32 {
        if let Some(reporter) = REPORTER.get()
            && !CRASHED.swap(true, Ordering::SeqCst)
        {
            // SAFETY: Windows passes the fault's record and context, valid while the filter runs.
            let record = unsafe { pointers.as_ref().and_then(|pointers| pointers.ExceptionRecord.as_ref()) };
            let (code, address) = record.map_or((0, 0), |record| (record.ExceptionCode as u32, record.ExceptionAddress as usize));
            // SAFETY: no arguments; the calling thread's id.
            let thread = unsafe { GetCurrentThreadId() };
            reporter.write(&Crash::Fault { code, address, thread }, pointers.cast());
        }
        match PREVIOUS.get().copied().flatten() {
            // SAFETY: the filter installed before ours, called as Windows would have called it.
            Some(previous) => unsafe { previous(pointers) },
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }

    pub(super) fn base() -> usize {
        // SAFETY: a null name asks for the executable's own module, which stays loaded.
        unsafe { GetModuleHandleW(std::ptr::null()) as usize }
    }

    /// Write a minidump of this process to `path`: every thread's stack, the modules and, when `exception` is not
    /// null, the fault it is for (an `EXCEPTION_POINTERS`). A dump that could not be written is removed.
    pub(super) fn write_dump(path: &Path, exception: *const c_void) -> bool {
        let Ok(file) = std::fs::File::create(path) else { return false };
        let information = MINIDUMP_EXCEPTION_INFORMATION {
            // SAFETY: no arguments; the calling thread's id.
            ThreadId: unsafe { GetCurrentThreadId() },
            ExceptionPointers: exception.cast::<EXCEPTION_POINTERS>().cast_mut(),
            ClientPointers: 0,
        };
        let information = if exception.is_null() { std::ptr::null() } else { &raw const information };
        let kind = MiniDumpNormal | MiniDumpWithThreadInfo | MiniDumpWithUnloadedModules;
        // SAFETY: this process, an open file and exception information that lives through the call.
        let written = unsafe {
            MiniDumpWriteDump(GetCurrentProcess(), GetCurrentProcessId(), file.as_raw_handle(), kind, information, std::ptr::null(), std::ptr::null())
        } != 0;
        drop(file);
        if !written {
            let _ = std::fs::remove_file(path);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn dates_files_and_reports_in_utc() {
        let at = |seconds: u64| utc(UNIX_EPOCH + std::time::Duration::from_secs(seconds));
        assert_eq!(at(0).0, "19700101-000000");
        assert_eq!(at(951_782_400).0, "20000229-000000");
        assert_eq!(at(1_764_335_112), ("20251128-130512".to_owned(), "2025-11-28 13:05:12 UTC".to_owned()));
        assert_eq!(at(4_102_444_799).0, "20991231-235959");
    }

    #[test]
    fn a_report_says_what_crashed_where_and_how_to_read_its_stack() {
        let header = Header { process: "rainy", version: "5.0.4", time: "2025-11-28 13:05:12 UTC", pid: 42, base: Some(0x7ff6_0000_0000) };
        let panic = Crash::Panic { thread: "main", message: "index out of bounds", location: Some("src\\ui\\history.rs:420:17".into()), stack: "   0: frame\n".into() };
        let text = report_text(&header, &panic, Some("rainy-20251128-130512-42.dmp"));
        let expected = format!(
            "Rainy crash report\nProcess: rainy 5.0.4, pid 42 ({} {})\nTime: 2025-11-28 13:05:12 UTC\nThread: main\nPanic: index out of bounds\n\
             At: src\\ui\\history.rs:420:17\nMinidump: rainy-20251128-130512-42.dmp\nExecutable base: 0x7ff600000000\n\nStack:\n   0: frame\n",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        assert_eq!(text, expected);
        let fault = report_text(&Header { base: None, ..header }, &Crash::Fault { code: 0xC000_0005, address: 0x1234, thread: 7 }, None);
        assert!(fault.ends_with("Thread: id 7\nFault: exception 0xC0000005 at 0x1234\n"), "{fault}");
    }

    #[test]
    fn keeps_the_newest_reports_of_each_process_and_mentions_each_once() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        for minute in 10..20 {
            std::fs::write(folder.join(format!("rainy-20251128-13{minute}00-1.txt")), "report").unwrap();
            std::fs::write(folder.join(format!("rainy-20251128-13{minute}00-1.dmp")), "dump").unwrap();
        }
        std::fs::write(folder.join("host-20200101-000000-9.txt"), "report").unwrap();
        prune(folder, "rainy", 3);
        let mut left: Vec<String> = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, [
            "host-20200101-000000-9.txt",
            "rainy-20251128-131700-1.dmp",
            "rainy-20251128-131700-1.txt",
            "rainy-20251128-131800-1.dmp",
            "rainy-20251128-131800-1.txt",
            "rainy-20251128-131900-1.dmp",
            "rainy-20251128-131900-1.txt",
        ]);
        assert_eq!(unseen(folder, "rainy"), Some(folder.join("rainy-20251128-131900-1.txt")));
        assert_eq!(unseen(folder, "rainy"), None);
        std::fs::write(folder.join("rainy-20251128-140000-2.txt"), "report").unwrap();
        assert_eq!(unseen(folder, "rainy"), Some(folder.join("rainy-20251128-140000-2.txt")));
        assert_eq!(unseen(&folder.join("missing"), "rainy"), None);
    }

    #[cfg(windows)]
    #[test]
    fn writes_a_minidump_of_this_process() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("test.dmp");
        assert!(windows::write_dump(&path, std::ptr::null()));
        let dump = std::fs::read(&path).unwrap();
        assert_eq!(&dump[..4], b"MDMP");
        assert!(dump.len() > 1024, "{}", dump.len());
    }

    /// Run in a child process by `a_panic_leaves_a_report_and_a_dump`: install the reporter, then panic.
    #[test]
    fn child_that_panics() {
        let Some(folder) = std::env::var_os("RAINY_CRASH_TEST_FOLDER") else { return };
        install(PathBuf::from(folder), "child", "0.0.0", false);
        panic!("on purpose");
    }

    #[test]
    fn a_panic_leaves_a_report_and_a_dump() {
        let folder = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::tests::child_that_panics", "--test-threads=1", "--nocapture"])
            .env("RAINY_CRASH_TEST_FOLDER", folder.path())
            .output()
            .unwrap();
        assert!(!output.status.success(), "the child should have panicked");
        let stems = stems(folder.path(), "child");
        assert_eq!(stems.len(), 1, "{}", String::from_utf8_lossy(&output.stderr));
        let report = std::fs::read_to_string(folder.path().join(format!("{}.txt", stems[0]))).unwrap();
        assert!(report.contains("Panic: on purpose\n"), "{report}");
        assert!(report.contains("At: ") && report.contains("crash.rs"), "{report}");
        assert!(report.contains("\nStack:\n"), "{report}");
        if cfg!(windows) {
            assert!(report.contains(&format!("Minidump: {}.dmp\n", stems[0])), "{report}");
            assert_eq!(&std::fs::read(folder.path().join(format!("{}.dmp", stems[0]))).unwrap()[..4], b"MDMP");
        }
    }

    /// Run in a child process by `a_fault_leaves_a_report_and_a_dump`: install the reporter, then hand its filter an
    /// access violation as Windows hands it an unhandled one (without faulting, which would end in Windows' crash box).
    #[cfg(windows)]
    #[test]
    fn child_that_faults() {
        use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_POINTERS, EXCEPTION_RECORD, RtlCaptureContext};
        let Some(folder) = std::env::var_os("RAINY_CRASH_TEST_FAULT") else { return };
        install(PathBuf::from(folder), "child", "0.0.0", false);
        // SAFETY: plain data, zeroed, then filled in as a fault would be.
        let (mut context, mut record): (CONTEXT, EXCEPTION_RECORD) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        // SAFETY: a CONTEXT of this thread, aligned as the type requires.
        unsafe { RtlCaptureContext(&mut context) };
        record.ExceptionCode = 0xC000_0005_u32 as i32;
        record.ExceptionAddress = 0x1234 as *mut c_void;
        let pointers = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context };
        // SAFETY: the record and context outlive the call, as Windows' do.
        assert_eq!(unsafe { windows::filter(&pointers) }, 0, "the fault goes on to Windows");
    }

    #[cfg(windows)]
    #[test]
    fn a_fault_leaves_a_report_and_a_dump() {
        let folder = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::tests::child_that_faults", "--test-threads=1", "--nocapture"])
            .env("RAINY_CRASH_TEST_FAULT", folder.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        let stems = stems(folder.path(), "child");
        assert_eq!(stems.len(), 1, "{}", String::from_utf8_lossy(&output.stdout));
        let report = std::fs::read_to_string(folder.path().join(format!("{}.txt", stems[0]))).unwrap();
        assert!(report.contains("\nFault: exception 0xC0000005 at 0x1234\n"), "{report}");
        assert!(report.contains(&format!("Minidump: {}.dmp\n", stems[0])), "{report}");
        assert_eq!(&std::fs::read(folder.path().join(format!("{}.dmp", stems[0]))).unwrap()[..4], b"MDMP");
    }
}
