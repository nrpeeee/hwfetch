use crate::model::{CpuSensorState, SensorAction};
use crate::pdh::{LOGICAL_PROCESSORS_PER_GROUP, wide};
use hwfetch_core::decode::powershell_encoded_command;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE, ERROR_PATH_NOT_FOUND, WIN32_ERROR,
};
use windows::Win32::System::SystemInformation::GROUP_AFFINITY;
use windows::core::PCWSTR;
use winreg::RegKey;
use winreg::enums::HKEY_LOCAL_MACHINE;

mod cpu;
mod superio;
pub(crate) use cpu::*;
pub(crate) use superio::*;

pub(crate) enum PawnErr {
    NoDriver,
    NoModule,
    NeedAdmin,
    Unsupported,
    BusLock(BusLockError),
    Failed(String),
}

impl From<BusLockError> for PawnErr {
    fn from(e: BusLockError) -> Self {
        PawnErr::BusLock(e)
    }
}

impl PawnErr {
    pub(crate) fn state(&self) -> CpuSensorState {
        let (t, a) = match self {
            PawnErr::NoDriver => (
                "CPU sensors: click to install PawnIO".to_string(),
                SensorAction::InstallDriver,
            ),
            PawnErr::NoModule => (
                "CPU sensors: click to get driver modules".to_string(),
                SensorAction::DownloadModules,
            ),
            PawnErr::NeedAdmin => (
                "Run as administrator for CPU sensors".to_string(),
                SensorAction::RelaunchAdmin,
            ),
            PawnErr::Unsupported => (
                "CPU sensors: CPU not supported".to_string(),
                SensorAction::None,
            ),
            PawnErr::BusLock(_) | PawnErr::Failed(_) => (
                format!("CPU sensors: {}", self.reason()),
                SensorAction::None,
            ),
        };
        CpuSensorState { text: t, action: a }
    }

    /// The bare reason, for callers that add their own prefix.
    pub(crate) fn reason(&self) -> String {
        match self {
            PawnErr::NoDriver => "PawnIO is not installed".into(),
            PawnErr::NoModule => "driver module missing".into(),
            PawnErr::NeedAdmin => "needs administrator rights".into(),
            PawnErr::Unsupported => "not supported".into(),
            PawnErr::BusLock(e) => e.to_string(),
            PawnErr::Failed(e) => e.clone(),
        }
    }
}

pub(crate) fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            Some(&mut e as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        ok && e.TokenIsElevated != 0
    }
}

pub(crate) fn relaunch_as_admin() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    shell_execute_runas(&exe, "").is_ok()
}

/// `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe`, from the API rather than
/// from PATH, so an elevated launch can never pick up a planted `powershell.exe`.
fn powershell_exe() -> Result<std::path::PathBuf, String> {
    let system32 = crate::native::system32_dir().ok_or("could not locate the System32 folder")?;
    Ok(system32.join(r"WindowsPowerShell\v1.0\powershell.exe"))
}

/// A started helper console.
pub(crate) struct ConsoleProcess(Option<OwnedHandle>);

impl ConsoleProcess {
    /// Blocks until the console has closed and returns its exit code (`None`, at once, if Windows
    /// gave no handle to wait on).
    pub(crate) fn wait(self) -> Option<u32> {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, INFINITE, WaitForSingleObject,
        };
        let process = self.0?;
        let handle = HANDLE(process.as_raw_handle());
        let mut code = 0u32;
        unsafe {
            WaitForSingleObject(handle, INFINITE);
            GetExitCodeProcess(handle, &mut code).ok()?;
        }
        Some(code)
    }
}

/// First statement of every helper script. PowerShell searches the user's own
/// `Documents\WindowsPowerShell\Modules` before the system folder when it auto-loads a module, so
/// without this a planted module could replace `Get-FileHash` or `Expand-Archive` in an elevated
/// console. `$PSHOME` is a constant, and setting the variable loads no module itself.
const TRUSTED_MODULES_ONLY: &str = r#"$env:PSModulePath="$PSHOME\Modules"; "#;

/// Opens a visible PowerShell console running `script` (the user watches winget / the
/// download). With `elevate`, Windows shows the UAC prompt first; a refused prompt is an error.
/// The script travels as `-EncodedCommand`, so no quoting can break it. `-ExecutionPolicy` is not
/// needed: execution policy applies to script files, not to an inline command.
pub(crate) fn run_in_console(script: &str, elevate: bool) -> Result<ConsoleProcess, String> {
    let exe = powershell_exe()?;
    let encoded = powershell_encoded_command(&format!("{TRUSTED_MODULES_ONLY}{script}"));
    if elevate {
        return shell_execute_runas(&exe, &format!("-NoProfile -EncodedCommand {encoded}"))
            .map_err(|()| "the administrator prompt was cancelled".to_string());
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    std::process::Command::new(&exe)
        .args(["-NoProfile", "-EncodedCommand", &encoded])
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(|child| ConsoleProcess(Some(child.into())))
        .map_err(|e| format!("could not start PowerShell: {e}"))
}

/// `ShellExecuteExW` with the "runas" verb: starts `exe` elevated (UAC prompt).
fn shell_execute_runas(exe: &std::path::Path, params: &str) -> Result<ConsoleProcess, ()> {
    use windows::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::w;
    let exe_w = wide(&exe.to_string_lossy());
    let params_w = wide(params);
    // An explicit working directory: otherwise the elevated process inherits the caller's.
    let dir_w = exe.parent().map(|p| wide(&p.to_string_lossy()));
    let dir_ptr = dir_w
        .as_ref()
        .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // NOASYNC: the calling worker thread has no message loop.
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        lpDirectory: dir_ptr,
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|_| ())?;
    let process = info.hProcess;
    // SAFETY: NOCLOSEPROCESS makes this handle ours to close.
    let process =
        (!process.is_invalid()).then(|| unsafe { OwnedHandle::from_raw_handle(process.0) });
    Ok(ConsoleProcess(process))
}

/// `modules` next to the exe, searched first. Installed under Program Files only admins can write
/// there, but a portable copy may run from a user-writable folder. That is still safe because the
/// PawnIO driver refuses any module blob that is not signed by its publisher, so a swapped file
/// fails to load (`PawnErr::Failed("module rejected")`) instead of running in the kernel.
pub(crate) fn modules_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(|p| p.join("modules"))
}

/// Program Files from HKLM (writable by admins only), not from the environment.
pub(crate) fn program_files_dir() -> Option<std::path::PathBuf> {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion")
        .ok()?
        .get_value::<String, _>("ProgramFilesDir")
        .ok()
        .map(std::path::PathBuf::from)
}

/// winget asks for elevation itself when the package's installer needs it.
pub(crate) fn install_pawnio_driver() -> Result<ConsoleProcess, String> {
    run_in_console(&driver_install_script(), false)
}

/// Exit code of the install script when winget itself is missing.
pub(crate) const EXIT_NO_WINGET: u32 = 2;

fn driver_install_script() -> String {
    format!(
        "if(-not (Get-Command winget -ErrorAction SilentlyContinue)){{ \
           Write-Host 'winget was not found. Install PawnIO from https://pawnio.eu instead.' -ForegroundColor Red; \
           Start-Sleep 8; exit {EXIT_NO_WINGET} }}; \
         Write-Host 'Installing PawnIO driver (signed, from winget)...'; \
         winget install -e --id namazso.PawnIO --accept-package-agreements --accept-source-agreements; \
         $code=$LASTEXITCODE; \
         if($code -ne 0){{ Write-Host \"FAILED: winget exit code $code\" -ForegroundColor Red; Start-Sleep 10; exit 1 }}; \
         Write-Host 'Done. You can close this window.'; Start-Sleep 4; exit 0"
    )
}

/// The module release the hashes below belong to. Nothing newer is fetched automatically.
const PAWNIO_MODULES_TAG: &str = "0.2.12";
/// SHA-256 of every module file the app understands (the signed LGPL builds shipped in
/// `installer\modules`). A downloaded file is only installed if it matches.
const PAWNIO_MODULE_SHA256: [(&str, &str); 8] = [
    (
        "AMDFamily0F.bin",
        "a6e11619e87a97820705a6523714f22d676ce44f902631833d4429b89d509d55",
    ),
    (
        "AMDFamily10.bin",
        "6443080b2968474ffbc38aa4356cc56f9664349fa4b917afdb33027d6bb50525",
    ),
    (
        "AMDFamily17.bin",
        "dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91",
    ),
    (
        "COPYING",
        "1e7e6bae5a5bde32f1ae5a7c37a082d1ab03cf89354f7f936ac40be9e39a6531",
    ),
    (
        "DellSMM.bin",
        "15c32962fdef19258546ae4c232088d80957eeaa87996e9c2c1e6f85c04ca155",
    ),
    (
        "IntelMSR.bin",
        "30a5a302283de1e080dfee99e686eca91d7e53e911095cb91a320fb961f1ce12",
    ),
    (
        "LpcIO.bin",
        "b3896a1cab0d808fca31fe2ebcae045d59dac690da87b17c858bb8da357eb45e",
    ),
    (
        "ZhaoxinMSR.bin",
        "4b56103ca456517ec1a553731f425905e1df9b825db232a19dafcfd98c944b61",
    ),
];

pub(crate) fn download_pawnio_modules() -> Result<ConsoleProcess, String> {
    let dir = modules_dir().ok_or("could not locate the app folder")?;
    run_in_console(&module_download_script(&dir), !is_elevated())
}

/// Script that downloads the pinned module release into `dir`. It always runs elevated, so it
/// stages inside `dir` (admin-only under Program Files) and not in the user-writable %TEMP%,
/// where another process could swap files between the steps.
fn module_download_script(dir: &std::path::Path) -> String {
    let dir_b64 = powershell_encoded_command(&dir.to_string_lossy());
    let table = PAWNIO_MODULE_SHA256
        .iter()
        .map(|(n, h)| format!("'{n}'='{h}'"))
        .collect::<Vec<_>>()
        .join(";");
    format!(
        "$ErrorActionPreference='Stop'; $failed=0; \
         [Net.ServicePointManager]::SecurityProtocol=[Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12; \
         $d=[System.Text.Encoding]::Unicode.GetString([System.Convert]::FromBase64String('{dir_b64}')); \
         New-Item -ItemType Directory -Force $d | Out-Null; \
         $want=@{{{table}}}; \
         $t=Join-Path $d ('.staging_' + [guid]::NewGuid().ToString('N')); \
         New-Item -ItemType Directory $t | Out-Null; \
         try {{ \
           $r=Invoke-RestMethod -UseBasicParsing 'https://api.github.com/repos/namazso/PawnIO.Modules/releases/tags/{PAWNIO_MODULES_TAG}' -Headers @{{'User-Agent'='hwfetch'}}; \
           $z=$r.assets | Where-Object {{ $_.name -like '*.zip' -and ($_.browser_download_url -like 'https://github.com/*' -or $_.browser_download_url -like 'https://objects.githubusercontent.com/*') }} | Select-Object -First 1; \
           if(-not $z){{ throw 'release {PAWNIO_MODULES_TAG} has no valid HTTPS zip asset' }}; \
           $zip=Join-Path $t 'modules.zip'; $x=Join-Path $t 'x'; \
           Invoke-WebRequest -UseBasicParsing $z.browser_download_url -OutFile $zip; Expand-Archive $zip $x; \
           foreach($n in $want.Keys){{ \
             $f=Get-ChildItem $x -Recurse -File -Filter $n | Where-Object {{ -not ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) }} | Select-Object -First 1; \
             if(-not $f){{ Write-Host \"missing: $n\"; $failed=1; continue }}; \
             $dst=Join-Path $d $n; $tmp=\"$dst.new\"; \
             Copy-Item $f.FullName $tmp -Force; \
             if((Get-FileHash $tmp -Algorithm SHA256).Hash -ieq $want[$n]){{ Move-Item $tmp $dst -Force; Write-Host \"ok: $n\" }} \
             else {{ Remove-Item $tmp -Force; Write-Host \"HASH MISMATCH, not installed: $n\"; $failed=1 }} }} \
         }} catch {{ $failed=1; Write-Host \"FAILED: $_\" -ForegroundColor Red \
         }} finally {{ Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue }}; \
         Write-Host \"Modules in $d\"; Get-ChildItem $d; Start-Sleep 6; exit $failed"
    )
}

pub(crate) type Hr = i32;

/// PawnIOLib.dll and its four entry points. Private: only `PawnModule` calls into it.
struct PawnLib {
    _lib: libloading::Library,
    open: unsafe extern "system" fn(*mut isize) -> Hr,
    load: unsafe extern "system" fn(isize, *const u8, usize) -> Hr,
    exec: unsafe extern "system" fn(
        isize,
        *const u8,
        *const u64,
        usize,
        *mut u64,
        usize,
        *mut usize,
    ) -> Hr,
    close: unsafe extern "system" fn(isize) -> Hr,
}

const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x0000_0100;

const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

fn pawn_dll_path() -> Option<std::path::PathBuf> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    for key in [
        r"SOFTWARE\PawnIO",
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO",
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO",
    ] {
        if let Ok(k) = hklm.open_subkey(key)
            && let Ok(loc) = k.get_value::<String, _>("InstallLocation")
        {
            let p = std::path::PathBuf::from(loc.trim().trim_matches('"')).join("PawnIOLib.dll");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let p = program_files_dir()?.join("PawnIO").join("PawnIOLib.dll");
    p.is_file().then_some(p)
}

/// What a process without administrator rights can tell about the PawnIO installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PawnInstall {
    NotInstalled,
    InstalledNeedsAdmin,
    /// The driver lets this process in.
    Accessible,
}

impl PawnInstall {
    fn detect() -> Self {
        Self::classify(
            probe_pawn_device(),
            pawn_service_exists() || pawn_dll_path().is_some(),
        )
    }

    /// `device` is the result of opening `\\.\PawnIO`. A missing device alone does not prove that
    /// PawnIO is missing: the driver starts on demand, so `registered` (service or files present)
    /// decides then.
    fn classify(device: Result<(), WIN32_ERROR>, registered: bool) -> Self {
        match device {
            Ok(()) => PawnInstall::Accessible,
            Err(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) if !registered => {
                PawnInstall::NotInstalled
            }
            // Access denied, or any other failure of a driver that is there.
            Err(_) => PawnInstall::InstalledNeedsAdmin,
        }
    }
}

fn probe_pawn_device() -> Result<(), WIN32_ERROR> {
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let opened = unsafe {
        CreateFileW(
            windows::core::w!(r"\\.\PawnIO"),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    };
    match opened {
        Ok(handle) => {
            let _ = unsafe { CloseHandle(handle) };
            Ok(())
        }
        Err(e) => Err(WIN32_ERROR::from_error(&e).unwrap_or(ERROR_GEN_FAILURE)),
    }
}

fn pawn_service_exists() -> bool {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Services\PawnIO")
        .is_ok()
}

impl PawnLib {
    fn load() -> Result<std::sync::Arc<Self>, PawnErr> {
        static CACHED: std::sync::OnceLock<std::sync::Arc<PawnLib>> = std::sync::OnceLock::new();
        if let Some(lib) = CACHED.get() {
            return Ok(lib.clone());
        }
        let lib = Self::load_uncached()?;
        let _ = CACHED.set(lib.clone());
        // On a race the other thread's library won; use it so one process holds one instance.
        Ok(CACHED.get().cloned().unwrap_or(lib))
    }

    fn load_uncached() -> Result<std::sync::Arc<Self>, PawnErr> {
        let path = pawn_dll_path().ok_or(PawnErr::NoDriver)?;
        unsafe {
            let lib: libloading::Library = libloading::os::windows::Library::load_with_flags(
                &path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .map_err(|e| PawnErr::Failed(e.to_string()))?
            .into();
            let open = *lib
                .get::<unsafe extern "system" fn(*mut isize) -> Hr>(b"pawnio_open\0")
                .map_err(|e| PawnErr::Failed(e.to_string()))?;
            let load = *lib
                .get::<unsafe extern "system" fn(isize, *const u8, usize) -> Hr>(b"pawnio_load\0")
                .map_err(|e| PawnErr::Failed(e.to_string()))?;
            let exec = *lib
                .get::<unsafe extern "system" fn(
                    isize,
                    *const u8,
                    *const u64,
                    usize,
                    *mut u64,
                    usize,
                    *mut usize,
                ) -> Hr>(b"pawnio_execute\0")
                .map_err(|e| PawnErr::Failed(e.to_string()))?;
            let close = *lib
                .get::<unsafe extern "system" fn(isize) -> Hr>(b"pawnio_close\0")
                .map_err(|e| PawnErr::Failed(e.to_string()))?;
            Ok(std::sync::Arc::new(Self {
                _lib: lib,
                open,
                load,
                exec,
                close,
            }))
        }
    }
}

/// One loaded module. The handle stays private so nothing can use it after `Drop` closed it.
pub(crate) struct PawnModule {
    lib: std::sync::Arc<PawnLib>,
    handle: isize,
}

impl PawnModule {
    fn open(lib: &std::sync::Arc<PawnLib>, blob: &[u8]) -> Result<Self, (Hr, bool)> {
        unsafe {
            let mut h: isize = 0;
            let hr = (lib.open)(&mut h);
            if hr < 0 {
                return Err((hr, true));
            }
            let hr = (lib.load)(h, blob.as_ptr(), blob.len());
            if hr < 0 {
                let _ = (lib.close)(h);
                return Err((hr, false));
            }
            Ok(Self {
                lib: lib.clone(),
                handle: h,
            })
        }
    }
    pub(crate) fn call(
        &self,
        name: &std::ffi::CStr,
        input: &[u64],
        out_cells: usize,
    ) -> Option<Vec<u64>> {
        let mut out = vec![0u64; out_cells.max(1)];
        let mut ret = 0usize;
        let hr = unsafe {
            (self.lib.exec)(
                self.handle,
                name.as_ptr().cast::<u8>(),
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
                out_cells,
                &mut ret,
            )
        };
        if hr < 0 || ret < out_cells || ret > out.len() {
            return None;
        }
        out.truncate(ret);
        Some(out)
    }

    pub(crate) fn rdmsr(&self, msr: u32) -> Option<u64> {
        self.call(c"ioctl_read_msr", &[msr as u64], 1).map(|o| o[0])
    }
}

impl Drop for PawnModule {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.lib.close)(self.handle);
        }
    }
}

/// Run `f` with the current thread pinned to one logical processor (per-core MSRs).
/// `lp` is `group * 64 + bit` (see `get_core_topology`). Returns `None` without running `f`
/// when the pin fails, so a "per-core" read never silently comes from the wrong core.
pub(crate) fn pinned<T>(lp: Option<usize>, f: impl FnOnce() -> T) -> Option<T> {
    let Some(lp) = lp else { return Some(f()) };
    let mut guard = AffinityGuard::new();
    guard.pin(lp).then(f)
}

/// Moves the current thread between logical processors and puts it back on its original
/// affinity when dropped, on every exit path including a panic.
pub(crate) struct AffinityGuard {
    thread: windows::Win32::Foundation::HANDLE,
    /// The affinity before the first successful `pin`; `None` while nothing was changed.
    original: Option<GROUP_AFFINITY>,
}

impl AffinityGuard {
    pub(crate) fn new() -> Self {
        use windows::Win32::System::Threading::GetCurrentThread;
        Self {
            thread: unsafe { GetCurrentThread() },
            original: None,
        }
    }

    /// Pins the thread to `lp` (`group * 64 + bit`, see `get_core_topology`). `false` when the
    /// move failed, in which case the thread may still be on the previous processor.
    pub(crate) fn pin(&mut self, lp: usize) -> bool {
        use windows::Win32::System::Threading::SetThreadGroupAffinity;
        let Ok(group) = u16::try_from(lp / LOGICAL_PROCESSORS_PER_GROUP) else {
            return false;
        };
        let target = GROUP_AFFINITY {
            Mask: 1usize << (lp % LOGICAL_PROCESSORS_PER_GROUP),
            Group: group,
            ..Default::default()
        };
        let mut previous = GROUP_AFFINITY::default();
        if !unsafe { SetThreadGroupAffinity(self.thread, &target, Some(&mut previous)) }.as_bool() {
            return false;
        }
        self.original.get_or_insert(previous);
        true
    }
}

impl Drop for AffinityGuard {
    fn drop(&mut self) {
        use windows::Win32::System::Threading::SetThreadGroupAffinity;
        if let Some(original) = self.original {
            unsafe {
                let _ = SetThreadGroupAffinity(self.thread, &original, None);
            }
        }
    }
}

/// Folders searched for PawnIO module blobs, in priority order.
pub(crate) fn module_search_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = modules_dir().into_iter().collect();
    if let Some(pf) = program_files_dir() {
        let pf = pf.join("PawnIO");
        dirs.push(pf.join("modules"));
        dirs.push(pf);
    }
    dirs
}

/// Loads PawnIO and opens one signed module by file name (shared by CPU and Dell readers).
pub(crate) fn open_pawn_module(file: &str) -> Result<PawnModule, PawnErr> {
    // Before looking for any file: without administrator rights an installed driver stays closed,
    // so installing it again or downloading modules would not help.
    if !is_elevated() {
        match PawnInstall::detect() {
            PawnInstall::NotInstalled => return Err(PawnErr::NoDriver),
            PawnInstall::InstalledNeedsAdmin => return Err(PawnErr::NeedAdmin),
            PawnInstall::Accessible => {}
        }
    }
    let blob_path = module_search_dirs()
        .iter()
        .map(|d| d.join(file))
        .find(|p| p.is_file());
    let lib = PawnLib::load()?;
    let blob = std::fs::read(blob_path.ok_or(PawnErr::NoModule)?)
        .map_err(|e| PawnErr::Failed(e.to_string()))?;
    PawnModule::open(&lib, &blob).map_err(|(hr, at_open)| {
        if at_open && !is_elevated() {
            PawnErr::NeedAdmin
        } else if at_open {
            PawnErr::Failed(format!("driver open failed ({hr:#x})"))
        } else {
            PawnErr::Failed(format!("module rejected ({hr:#x})"))
        }
    })
}

/// Holds a global named mutex that HWiNFO, LibreHardwareMonitor, FanControl etc. share to
/// serialize access to one hardware bus (`Access_PCI`, `Access_ISABUS.HTP.Method`).
pub(crate) struct NamedMutexGuard(Option<windows::Win32::Foundation::HANDLE>);

/// Why a bus lock could not be taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BusLockError {
    /// Another program holds it right now; the next poll will most likely succeed.
    Busy,
    /// Another program created it with permissions that keep this process out.
    Denied,
}

impl std::fmt::Display for BusLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            BusLockError::Busy => "hardware bus busy",
            BusLockError::Denied => "hardware bus lock denied by another program",
        })
    }
}

impl NamedMutexGuard {
    /// The PCI configuration / SMN bus lock.
    pub(crate) fn pci() -> Result<Self, BusLockError> {
        Self::acquire(windows::core::w!("Global\\Access_PCI"), PCI_MUTEX_WAIT_MS)
    }

    /// The ISA bus lock (Super I/O, and the ACPI methods that also touch it).
    pub(crate) fn isa_bus() -> Result<Self, BusLockError> {
        Self::acquire(
            windows::core::w!("Global\\Access_ISABUS.HTP.Method"),
            ISA_MUTEX_WAIT_MS,
        )
    }

    /// An error means the lock could not be taken: callers must skip the bus access that tick.
    fn acquire(name: PCWSTR, wait_ms: u32) -> Result<Self, BusLockError> {
        use windows::Win32::Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, WAIT_ABANDONED, WAIT_OBJECT_0,
        };
        use windows::Win32::System::Threading::{
            CreateMutexW, MUTEX_MODIFY_STATE, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE,
            WaitForSingleObject,
        };
        unsafe {
            // CreateMutexW asks for full access to a mutex that already exists. One made by a
            // SYSTEM service grants administrators less, but still enough to wait and release.
            let handle = CreateMutexW(None, false, name).or_else(|e| {
                if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    OpenMutexW(
                        SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
                        false,
                        name,
                    )
                } else {
                    Err(e)
                }
            });
            let h = handle.map_err(|_| BusLockError::Denied)?;
            let r = WaitForSingleObject(h, wait_ms);
            // An abandoned mutex is still ours now (its previous owner died).
            if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
                Ok(Self(Some(h)))
            } else {
                let _ = CloseHandle(h);
                Err(BusLockError::Busy)
            }
        }
    }
}

/// Bus lock waits stay short, as in LibreHardwareMonitor: a busy bus means "skip this read"
/// (callers keep their previous value), never a stalled sampling thread. Long waits here could
/// freeze every live value for seconds while another tool held a lock.
const PCI_MUTEX_WAIT_MS: u32 = 25;

/// Kept as short as the PCI wait on purpose: the ACPI embedded controller can hold the ISA bus
/// for a while, but skipping a 2 s Super I/O or Dell poll costs nothing because the collector
/// keeps the last reading.
const ISA_MUTEX_WAIT_MS: u32 = 25;

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::ReleaseMutex;
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = ReleaseMutex(h);
                let _ = CloseHandle(h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

    #[test]
    fn a_denied_device_means_installed_and_a_missing_one_not_installed() {
        assert_eq!(
            PawnInstall::classify(Err(ERROR_ACCESS_DENIED), false),
            PawnInstall::InstalledNeedsAdmin
        );
        assert_eq!(
            PawnInstall::classify(Err(ERROR_FILE_NOT_FOUND), false),
            PawnInstall::NotInstalled
        );
        assert_eq!(PawnInstall::classify(Ok(()), true), PawnInstall::Accessible);
    }

    #[test]
    fn a_registered_but_stopped_driver_is_not_installed_again() {
        assert_eq!(
            PawnInstall::classify(Err(ERROR_FILE_NOT_FOUND), true),
            PawnInstall::InstalledNeedsAdmin
        );
    }

    #[test]
    fn missing_rights_offer_a_relaunch_and_never_the_installer() {
        let state = PawnErr::NeedAdmin.state();
        assert_eq!(state.text, "Run as administrator for CPU sensors");
        assert_eq!(state.action, SensorAction::RelaunchAdmin);
        assert_eq!(
            PawnErr::NoDriver.state().action,
            SensorAction::InstallDriver
        );
    }

    #[test]
    fn module_download_stages_in_the_target_folder() {
        let script =
            module_download_script(std::path::Path::new(r"C:\Program Files\HWFetch\modules"));
        assert!(script.contains("$t=Join-Path $d "));
        assert!(!script.contains("$env:TEMP"));
        assert!(TRUSTED_MODULES_ONLY.starts_with("$env:PSModulePath="));
    }

    #[test]
    fn helper_scripts_report_failure_through_the_exit_code() {
        let install = driver_install_script();
        assert!(install.contains("$LASTEXITCODE") && install.contains("exit 1"));
        let modules = module_download_script(std::path::Path::new("m"));
        assert!(modules.ends_with("exit $failed"));
        assert_eq!(modules.matches("$failed=1").count(), 3);
    }

    #[test]
    fn helper_scripts_are_valid_powershell() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        for script in [
            driver_install_script(),
            module_download_script(std::path::Path::new("m")),
        ] {
            // Parses the script without running it.
            let mut parser = Command::new(powershell_exe().unwrap())
                .args(["-NoProfile", "-Command"])
                .arg("$null=[ScriptBlock]::Create([Console]::In.ReadToEnd())")
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = parser.stdin.take().unwrap();
            stdin.write_all(script.as_bytes()).unwrap();
            drop(stdin);
            let out = parser.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn console_exit_code_is_returned() {
        let process = run_in_console("exit 7", false).unwrap();
        assert_eq!(process.wait(), Some(7));
    }

    /// Creates a mutex whose DACL is `sddl`.
    fn mutex_with_dacl(name: PCWSTR, sddl: PCWSTR) -> windows::Win32::Foundation::HANDLE {
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
        use windows::Win32::System::Threading::CreateMutexW;
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .unwrap();
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            CreateMutexW(Some(&attributes), false, name).unwrap()
        }
    }

    #[test]
    fn a_mutex_that_grants_limited_access_can_still_be_locked() {
        use windows::core::w;
        // SYNCHRONIZE | MUTEX_MODIFY_STATE for everyone: too little for CreateMutexW.
        let name = w!("Local\\hwfetch_test_limited");
        let _keep = mutex_with_dacl(name, w!("D:(A;;0x100001;;;WD)"));
        assert!(NamedMutexGuard::acquire(name, 0).is_ok());
    }

    #[test]
    fn a_mutex_that_grants_nothing_is_denied_not_busy() {
        use windows::core::w;
        let name = w!("Local\\hwfetch_test_denied");
        let _keep = mutex_with_dacl(name, w!("D:"));
        assert_eq!(
            NamedMutexGuard::acquire(name, 0).err(),
            Some(BusLockError::Denied)
        );
    }

    #[test]
    fn a_mutex_held_by_another_thread_is_busy() {
        let name = windows::core::w!("Local\\hwfetch_test_busy");
        let _held = NamedMutexGuard::acquire(name, 0).unwrap();
        let other = std::thread::spawn(|| {
            NamedMutexGuard::acquire(windows::core::w!("Local\\hwfetch_test_busy"), 0).err()
        });
        assert_eq!(other.join().unwrap(), Some(BusLockError::Busy));
    }
}
