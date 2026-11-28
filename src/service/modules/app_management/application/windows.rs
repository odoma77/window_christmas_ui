use std::path::{Path, PathBuf};

use sysinfo::ProcessesToUpdate;
use windows::{
    Win32::{
        Storage::FileSystem::{
            CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
        },
        System::{
            Diagnostics::Debug::{
                MiniDumpWithHandleData, MiniDumpWithIndirectlyReferencedMemory,
                MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules, MiniDumpWriteDump,
            },
            RemoteDesktop::ProcessIdToSessionId,
            SystemInformation::GetLocalTime,
            Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ},
        },
    },
    core::HSTRING,
};
use windows_core::Owned;

use crate::{
    error::Result, modules::app_management::domain::AppManagementSystem, windows_api::WindowsApi,
};

const APP_EXE_NAME: &str = "seelen-ui.exe";
const APP_MSIX_AUMID: &str = "Seelen.SeelenUI_p6yyn03m1894e!App";

pub struct WindowsAppManagement;

impl AppManagementSystem for WindowsAppManagement {
    fn create() -> Self {
        Self
    }

    fn launch_app(&self) -> Result<()> {
        let path = if WindowsApi::was_installed_using_msix() {
            format!("shell:AppsFolder\\{APP_MSIX_AUMID}")
        } else {
            std::env::current_exe()?
                .with_file_name(APP_EXE_NAME)
                .to_string_lossy()
                .to_string()
        };
        // Use explorer.exe to spawn the app de-elevated (with the interactive user's token),
        // since the service runs elevated (TASK_RUNLEVEL_HIGHEST). ShellExecuteExW called
        // from an elevated process inherits the elevated token, causing an infinite restart loop.
        std::process::Command::new("explorer.exe")
            .arg(&path)
            .spawn()?;
        Ok(())
    }

    fn kill_app_instances(&self) -> Result<()> {
        let mut sys = sysinfo::System::new();
        sys.refresh_processes(ProcessesToUpdate::All, true);
        for instance in app_instances(&sys) {
            instance.kill();
        }
        Ok(())
    }

    fn dump_app_instances(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let mut sys = sysinfo::System::new();
        sys.refresh_processes(ProcessesToUpdate::All, true);
        let mut written = Vec::new();
        for instance in app_instances(&sys) {
            let pid = instance.pid().as_u32();
            let stamp = chrono_like_stamp();
            let path = dir.join(format!("seelen-ui-hang-{stamp}-{pid}.dmp"));
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)?;
                let process = Owned::new(process);
                let file = CreateFileW(
                    &HSTRING::from(path.as_path()),
                    FILE_GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    CREATE_ALWAYS,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )?;
                let file = Owned::new(file);
                // the stacks of all threads plus what they point at: enough to see where it
                // waits, a few MB instead of the whole (webview-heavy) memory
                let kind = MiniDumpWithThreadInfo
                    | MiniDumpWithIndirectlyReferencedMemory
                    | MiniDumpWithUnloadedModules
                    | MiniDumpWithHandleData;
                MiniDumpWriteDump(*process, pid, *file, kind, None, None, None)?;
            }
            written.push(path);
        }
        prune_old_dumps(dir, MAX_DUMPS);
        Ok(written)
    }
}

/// Hang dumps kept in the logs folder (the oldest go first).
const MAX_DUMPS: usize = 5;

/// Seelen UI processes of the current OS user session.
fn app_instances(sys: &sysinfo::System) -> Vec<&sysinfo::Process> {
    let current_session = WindowsApi::current_session_id();
    sys.processes()
        .values()
        .filter(|p| {
            if !p.exe().is_some_and(|path| path.ends_with(APP_EXE_NAME)) {
                return false;
            }
            let mut session_id = 0u32;
            let in_session =
                unsafe { ProcessIdToSessionId(p.pid().as_u32(), &mut session_id).is_ok() };
            in_session && session_id == current_session
        })
        .collect()
}

/// `YYYYMMDD-HHMMSS` in local time, for file names.
fn chrono_like_stamp() -> String {
    let now = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
    )
}

fn prune_old_dumps(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dumps: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("seelen-ui-hang-"))
        })
        .collect();
    dumps.sort(); // the time stamp in the name sorts oldest first
    let excess = dumps.len().saturating_sub(keep);
    for old in dumps.into_iter().take(excess) {
        let _ = std::fs::remove_file(old);
    }
}
