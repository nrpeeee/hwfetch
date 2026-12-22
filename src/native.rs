use crate::model::DisplayInfo;
use crate::pdh::{LOGICAL_PROCESSORS_PER_GROUP, wide};
use hwfetch_core::thresholds::MAX_PLAUSIBLE_TEMP_C;
use windows::Win32::System::SystemInformation::{
    GROUP_AFFINITY, GetLogicalProcessorInformationEx, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::core::PCWSTR;

pub(crate) struct CoreTopo {
    pub(crate) is_p_core: bool,
    pub(crate) threads: Vec<usize>,
}

pub(crate) fn get_core_topology() -> Vec<CoreTopo> {
    let mut len: u32 = 0;
    unsafe {
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len);
    }
    if len == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    let base = buf.as_mut_ptr() as *mut u8;
    let ok = unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(base as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
            &mut len,
        )
    };
    if ok.is_err() {
        return Vec::new();
    }

    let total_len = (len as usize).min(buf.len() * std::mem::size_of::<u64>());
    let header_size = std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
    let mut raw: Vec<(u8, Vec<usize>)> = Vec::new();
    let mut offset = 0usize;

    while offset + header_size <= total_len {
        let entry = unsafe { base.add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX };
        let size = unsafe { (*entry).Size } as usize;
        if size < header_size || offset + size > total_len {
            break;
        }
        if unsafe { (*entry).Relationship } == RelationProcessorCore {
            let (class, group_count, masks) = unsafe {
                let p = std::ptr::addr_of!((*entry).Anonymous.Processor);
                (
                    (*p).EfficiencyClass,
                    (*p).GroupCount as usize,
                    std::ptr::addr_of!((*p).GroupMask) as *const GROUP_AFFINITY,
                )
            };
            let masks_offset = (masks as usize).saturating_sub(entry as usize);
            let max_groups =
                size.saturating_sub(masks_offset) / std::mem::size_of::<GROUP_AFFINITY>();
            let mut threads = Vec::new();
            for i in 0..group_count.min(max_groups) {
                let gm = unsafe { masks.add(i).read_unaligned() };
                for bit in 0..usize::BITS as usize {
                    if (gm.Mask >> bit) & 1 != 0 {
                        threads.push(gm.Group as usize * LOGICAL_PROCESSORS_PER_GROUP + bit);
                    }
                }
            }
            raw.push((class, threads));
        }
        offset += size;
    }

    let max_class = raw.iter().map(|(c, _)| *c).max().unwrap_or(0);
    raw.into_iter()
        .map(|(class, threads)| CoreTopo {
            is_p_core: class == max_class,
            threads,
        })
        .collect()
}

pub(crate) fn get_live_ram() -> (f64, f64, u32) {
    unsafe {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut status).is_ok() {
            let total_gb = status.ullTotalPhys as f64 / 1_073_741_824.0;
            let avail_gb = status.ullAvailPhys as f64 / 1_073_741_824.0;
            let used_gb = (total_gb - avail_gb).max(0.0);
            return (used_gb, total_gb.max(0.1), status.dwMemoryLoad);
        }
    }
    (0.0, 1.0, 0)
}

pub(crate) fn is_integrated_gpu(name: &str) -> bool {
    let n = name
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("(tm)", "")
        .to_lowercase();
    let n = n.split_whitespace().collect::<Vec<_>>().join(" ");
    if n.contains("intel") {
        if !n.contains("arc") {
            return true;
        }
        return n == "intel arc graphics"
            || n.split_whitespace()
                .any(|tok| matches!(tok, "130t" | "140t" | "130v" | "140v"));
    }
    if let Some(rest) = n.strip_prefix("amd radeon ") {
        let core = rest.strip_suffix(" graphics").unwrap_or(rest);
        if core == "graphics" {
            return true;
        }
        let tokens: Vec<&str> = core.split(' ').collect();
        if tokens.len() == 2 && tokens[0] == "vega" && tokens[1].chars().all(|c| c.is_ascii_digit())
        {
            return true;
        }
        if tokens.len() == 1
            && let Some(num) = tokens[0].strip_suffix(['m', 's'])
        {
            return num.len() >= 3 && num.chars().all(|c| c.is_ascii_digit());
        }
    }
    false
}

pub(crate) fn vendor_class_patterns(vendor: &str) -> Vec<&'static str> {
    let v = vendor.to_lowercase();
    let mut p = Vec::new();
    if v.contains("asus") {
        p.extend(["Asus", "ATK"]);
    }
    if v.contains("micro-star") || v.contains("msi") {
        p.push("MSI");
    }
    if v.contains("gigabyte") || v.contains("giga-byte") {
        p.extend(["Gigabyte", "GBT"]);
    }
    if v.contains("asrock") {
        p.push("ASRock");
    }
    if v.contains("acer") {
        p.push("Acer");
    }
    p.push("Fan");
    p
}

pub(crate) fn local_ipv4() -> String {
    use std::net::Ipv4Addr;
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_FRIENDLY_NAME,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IF_TYPE_SOFTWARE_LOOPBACK,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_SKIP_FRIENDLY_NAME;
    let mut size = 16 * 1024u32;
    let mut buf = Vec::new();
    let mut attempts = 0u8;
    // The adapter list can grow between calls, so a single retry is not always enough.
    let ret = loop {
        buf.resize((size as usize).div_ceil(8), 0u64);
        let r = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            )
        };
        attempts += 1;
        if r != ERROR_BUFFER_OVERFLOW.0 || attempts >= 3 {
            break r;
        }
    };
    if ret != NO_ERROR.0 {
        return "offline".into();
    }

    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        if adapter.OperStatus == IfOperStatusUp && adapter.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let addr = unsafe { &*unicast };
                let sa = addr.Address.lpSockaddr;
                if !sa.is_null()
                    && (addr.Address.iSockaddrLength as usize) >= std::mem::size_of::<SOCKADDR_IN>()
                    && unsafe { (*sa).sa_family } == AF_INET
                {
                    let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                    let ip = Ipv4Addr::from(u32::from_be(unsafe { sin.sin_addr.S_un.S_addr }));
                    if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                        return ip.to_string();
                    }
                }
                unicast = addr.Next;
            }
        }
        cur = adapter.Next;
    }

    "offline".into()
}

// ---------- driver-free native sensors ----------
/// A value the driver did not report is `None`, never 0, so other sources can fill the gap.
#[derive(Clone, Debug, Default)]
pub(crate) struct GpuNative {
    pub(crate) load: Option<f64>,
    pub(crate) temp: Option<f64>,
    pub(crate) clock: Option<f64>,
    pub(crate) power: Option<f64>,
    /// (used, total)
    pub(crate) vram_mb: Option<(f64, f64)>,
}

/// `%SystemRoot%\System32`, from the API rather than from the environment.
pub(crate) fn system32_dir() -> Option<std::path::PathBuf> {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    (len > 0 && len < buf.len()).then(|| String::from_utf16_lossy(&buf[..len]).into())
}

/// Limits every later bare-name DLL load to System32 and the app's own folder. By default Windows
/// also searches the current directory and PATH, where a planted DLL would run with this process's
/// rights (administrator, once the user accepts the sensor prompt).
pub(crate) fn restrict_dll_search() {
    use windows::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
    };
    // Best effort: the loads that matter also use absolute paths.
    let _ = unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_APPLICATION_DIR)
    };
}

/// Opens NVML by absolute path: System32 (current drivers) or the NVSMI folder (older ones).
/// Both are writable by administrators only.
pub(crate) fn open_nvml() -> Option<nvml_wrapper::Nvml> {
    let system = system32_dir().map(|d| d.join("nvml.dll"));
    let legacy =
        crate::pawnio::program_files_dir().map(|d| d.join(r"NVIDIA Corporation\NVSMI\nvml.dll"));
    let path = [system, legacy]
        .into_iter()
        .flatten()
        .find(|p| p.is_file())?;
    nvml_wrapper::Nvml::builder()
        .lib_path(path.as_os_str())
        .init()
        .ok()
}

/// NVIDIA GPU via nvml.dll (ships with the NVIDIA driver, loaded at runtime; absent = None).
/// Only the first NVIDIA GPU (index 0) is read; without NVML the vendor-neutral PDH GPU
/// counters supply load and VRAM instead.
pub(crate) fn read_nvml(nvml: &nvml_wrapper::Nvml) -> Option<GpuNative> {
    use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};
    let dev = nvml.device_by_index(0).ok()?;
    const MIB: f64 = 1_048_576.0;
    Some(GpuNative {
        load: dev.utilization_rates().ok().map(|u| f64::from(u.gpu)),
        temp: dev
            .temperature(TemperatureSensor::Gpu)
            .ok()
            .map(f64::from)
            .filter(|t| *t > 0.0 && *t < MAX_PLAUSIBLE_TEMP_C),
        clock: dev
            .clock_info(Clock::Graphics)
            .ok()
            .map(f64::from)
            .filter(|c| *c > 0.0),
        power: dev
            .power_usage()
            .ok()
            .map(|mw| f64::from(mw) / 1000.0)
            .filter(|w| *w > 0.0),
        vram_mb: dev
            .memory_info()
            .ok()
            .filter(|m| m.total > 0)
            .map(|m| (m.used as f64 / MIB, m.total as f64 / MIB)),
    })
}

/// Drive temperature (°C) through the storage stack, no driver and usually no admin needed.
/// The device handle stays open between reads; it is reopened only after a failed query
/// (drive removed, woken from sleep with a new handle, ...).
pub(crate) struct DriveTempProbe {
    index: u32,
    handle: Option<windows::Win32::Foundation::HANDLE>,
}

impl DriveTempProbe {
    pub(crate) fn new(index: u32) -> Self {
        Self {
            index,
            handle: None,
        }
    }

    pub(crate) fn read(&mut self) -> Option<f64> {
        if self.handle.is_none() {
            self.handle = open_physical_drive(self.index);
        }
        match query_drive_temp(self.handle?) {
            Ok(t) => t,
            Err(()) => {
                self.close();
                None
            }
        }
    }

    fn close(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
}

impl Drop for DriveTempProbe {
    fn drop(&mut self) {
        self.close();
    }
}

/// `\\.\PhysicalDriveN` with no access rights: enough for property queries, no admin needed.
fn open_physical_drive(index: u32) -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let path = wide(&format!(r"\\.\PhysicalDrive{index}"));
    unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok()
}

/// `Err` when the query itself failed (the handle is suspect); `Ok(None)` when the drive simply
/// reports no plausible temperature.
fn query_drive_temp(h: windows::Win32::Foundation::HANDLE) -> Result<Option<f64>, ()> {
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
        STORAGE_TEMPERATURE_DATA_DESCRIPTOR, StorageDeviceTemperatureProperty,
    };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceTemperatureProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut buf = [0u64; 64];
    let mut got = 0u32;
    unsafe {
        DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const _),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buf.as_mut_ptr() as *mut _),
            std::mem::size_of_val(&buf) as u32,
            Some(&mut got),
            None,
        )
    }
    .map_err(|_| ())?;
    if (got as usize) < std::mem::size_of::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>() {
        return Ok(None);
    }
    // SAFETY: the buffer is 8-byte aligned and the driver filled at least one descriptor.
    let d = unsafe { &*(buf.as_ptr() as *const STORAGE_TEMPERATURE_DATA_DESCRIPTOR) };
    if d.InfoCount == 0 {
        return Ok(None);
    }
    let t = f64::from(d.TemperatureInfo[0].Temperature);
    Ok((t > 0.0 && t < MAX_PLAUSIBLE_TEMP_C).then_some(t))
}

/// (total bytes, free bytes) of the volume holding `root` (e.g. `C:\`), without a WMI round trip.
pub(crate) fn disk_space(root: &str) -> Option<(u64, u64)> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path = wide(root);
    let (mut total, mut free) = (0u64, 0u64);
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(path.as_ptr()),
            None,
            Some(&mut total),
            Some(&mut free),
        )
    }
    .ok()?;
    (total > 0).then_some((total, free))
}

// ---------- user locale ----------

/// Whether the user's Windows region uses the US measurement system (so °F). Read once.
pub(crate) fn use_fahrenheit() -> bool {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_IMEASURE};
    static US: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *US.get_or_init(|| {
        let mut buf = [0u16; 4];
        // A null locale name means the user's default locale. "0" = metric, "1" = US.
        let len = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IMEASURE, Some(&mut buf)) };
        len > 0 && buf[0] == u16::from(b'1')
    })
}

/// A calendar date in the user's short date format (e.g. 03/14/2024 or 14.03.2024).
pub(crate) fn local_short_date(year: u16, month: u16, day: u16) -> Option<String> {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx};
    let date = SYSTEMTIME {
        wYear: year,
        wMonth: month,
        wDay: day,
        ..Default::default()
    };
    let mut buf = [0u16; 64];
    let len = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            DATE_SHORTDATE,
            Some(&date),
            PCWSTR::null(),
            Some(&mut buf),
            PCWSTR::null(),
        )
    };
    // The count includes the terminating NUL.
    let len = usize::try_from(len).ok().filter(|&n| n > 1)?;
    Some(String::from_utf16_lossy(&buf[..len - 1]))
}

pub(crate) fn friendly_wmi_err(e: &str) -> String {
    let l = e.to_lowercase();
    if l.contains("80041003") || l.contains("access denied") {
        "Needs administrator rights (run as admin)".to_string()
    } else {
        e.to_string()
    }
}

// ---------- system extras: uptime, power status, displays ----------

/// Seconds since boot.
pub(crate) fn uptime_secs() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount64;
    let millis = unsafe { GetTickCount64() };
    millis / 1000
}

/// What `GetSystemPowerStatus` reports; `None` when there is no system battery.
pub(crate) struct PowerStatus {
    pub(crate) percent: Option<u8>,
    pub(crate) on_ac: Option<bool>,
    pub(crate) charging: bool,
    pub(crate) secs_left: Option<u32>,
}

pub(crate) fn power_status() -> Option<PowerStatus> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    const NO_SYSTEM_BATTERY: u8 = 128;
    const UNKNOWN_STATUS: u8 = 255;
    const CHARGING: u8 = 8;
    let mut st = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut st) }.ok()?;
    if st.BatteryFlag == UNKNOWN_STATUS || st.BatteryFlag & NO_SYSTEM_BATTERY != 0 {
        return None;
    }
    Some(PowerStatus {
        percent: (st.BatteryLifePercent <= 100).then_some(st.BatteryLifePercent),
        on_ac: match st.ACLineStatus {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        charging: st.BatteryFlag & CHARGING != 0,
        secs_left: (st.BatteryLifeTime != u32::MAX).then_some(st.BatteryLifeTime),
    })
}

/// Current mode of every display attached to the desktop, primary first.
pub(crate) fn displays() -> Vec<DisplayInfo> {
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE,
        DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW,
    };
    let mut out = Vec::new();
    for index in 0.. {
        let mut device = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) }.as_bool() {
            break;
        }
        if !device
            .StateFlags
            .contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
        {
            continue;
        }
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let name = PCWSTR(device.DeviceName.as_ptr());
        if unsafe { EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool()
            && mode.dmPelsWidth > 0
            && mode.dmPelsHeight > 0
        {
            out.push(DisplayInfo {
                width: mode.dmPelsWidth,
                height: mode.dmPelsHeight,
                hz: mode.dmDisplayFrequency,
                primary: device.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE),
            });
        }
    }
    out.sort_by_key(|d| !d.primary);
    out
}
