use super::*;

#[derive(Deserialize)]
#[serde(rename = "Win32_ComputerSystem")]
pub(crate) struct Win32ComputerSystem {
    #[serde(rename = "Name")]
    pub(crate) name: Option<String>,
    #[serde(rename = "Manufacturer")]
    pub(crate) manufacturer: Option<String>,
    #[serde(rename = "Model")]
    pub(crate) model: Option<String>,
    #[serde(rename = "HypervisorPresent")]
    pub(crate) hypervisor_present: Option<bool>,
    /// 2 = mobile (laptop / tablet).
    #[serde(rename = "PCSystemType")]
    pub(crate) pc_system_type: Option<u16>,
}

/// Win32_ComputerSystem.PCSystemType value of a laptop / tablet.
pub(crate) const PC_SYSTEM_TYPE_MOBILE: u16 = 2;

#[derive(Deserialize)]
#[serde(rename = "Win32_SystemEnclosure")]
pub(crate) struct Win32SystemEnclosure {
    #[serde(rename = "ChassisTypes")]
    pub(crate) chassis_types: Option<Vec<u16>>,
}

#[derive(Deserialize)]
#[serde(rename = "Win32_BIOS")]
pub(crate) struct Win32Bios {
    #[serde(rename = "Manufacturer")]
    pub(crate) manufacturer: Option<String>,
    #[serde(rename = "SerialNumber")]
    pub(crate) serial_number: Option<String>,
    #[serde(rename = "SMBIOSBIOSVersion")]
    pub(crate) smbios_bios_version: Option<String>,
    #[serde(rename = "ReleaseDate")]
    pub(crate) release_date: Option<wmi::WMIDateTime>,
}

#[derive(Deserialize)]
#[serde(rename = "Win32_Processor")]
pub(crate) struct Win32Processor {
    #[serde(rename = "Name")]
    pub(crate) name: Option<String>,
    #[serde(rename = "MaxClockSpeed")]
    pub(crate) max_clock_speed: Option<u32>,
    #[serde(rename = "NumberOfCores")]
    pub(crate) number_of_cores: Option<u32>,
    #[serde(rename = "NumberOfLogicalProcessors")]
    pub(crate) number_of_logical_processors: Option<u32>,
    #[serde(rename = "SocketDesignation")]
    pub(crate) socket_designation: Option<String>,
    #[serde(rename = "L2CacheSize")]
    pub(crate) l2_cache_size: Option<u32>,
    #[serde(rename = "L3CacheSize")]
    pub(crate) l3_cache_size: Option<u32>,
    #[serde(rename = "VirtualizationFirmwareEnabled")]
    pub(crate) virtualization_firmware_enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename = "Win32_Tpm")]
pub(crate) struct Win32Tpm {
    #[serde(rename = "SpecVersion")]
    pub(crate) spec_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename = "Win32_LogicalDisk")]
pub(crate) struct Win32LogicalDisk {
    #[serde(rename = "DeviceID")]
    pub(crate) device_id: Option<String>,
    #[serde(rename = "Size")]
    pub(crate) size: Option<u64>,
    #[serde(rename = "FreeSpace")]
    pub(crate) free_space: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename = "Win32_DiskDrive")]
pub(crate) struct Win32DiskDrive {
    #[serde(rename = "Model")]
    pub(crate) model: Option<String>,
    #[serde(rename = "Size")]
    pub(crate) size: Option<u64>,
    #[serde(rename = "Index")]
    pub(crate) index: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename = "MSAcpi_ThermalZoneTemperature")]
pub(crate) struct AcpiThermalZone {
    #[serde(rename = "InstanceName")]
    pub(crate) instance_name: Option<String>,
    #[serde(rename = "CurrentTemperature")]
    pub(crate) current_temperature: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename = "Win32_BaseBoard")]
pub(crate) struct Win32BaseBoard {
    #[serde(rename = "Manufacturer")]
    pub(crate) manufacturer: Option<String>,
    #[serde(rename = "Product")]
    pub(crate) product: Option<String>,
    #[serde(rename = "Version")]
    pub(crate) version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename = "Win32_VideoController")]
pub(crate) struct Win32VideoController {
    #[serde(rename = "Name")]
    pub(crate) name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename = "Win32_PhysicalMemory")]
pub(crate) struct Win32PhysicalMemory {
    #[serde(rename = "Capacity")]
    pub(crate) capacity: Option<u64>,
    #[serde(rename = "Speed")]
    pub(crate) speed: Option<u32>,
    #[serde(rename = "ConfiguredClockSpeed")]
    pub(crate) configured_clock_speed: Option<u32>,
    #[serde(rename = "ConfiguredVoltage")]
    pub(crate) configured_voltage: Option<u32>,
    #[serde(rename = "SMBIOSMemoryType")]
    pub(crate) smbios_memory_type: Option<u32>,
    #[serde(rename = "DeviceLocator")]
    pub(crate) device_locator: Option<String>,
    #[serde(rename = "Manufacturer")]
    pub(crate) manufacturer: Option<String>,
    #[serde(rename = "PartNumber")]
    pub(crate) part_number: Option<String>,
}

// ---- root\WMI battery classes (laptops; the capacity classes may need admin) ----

#[derive(Deserialize)]
#[serde(rename = "BatteryStatus")]
pub(crate) struct BatteryStatusWmi {
    /// mW flowing into the battery while charging.
    #[serde(rename = "ChargeRate")]
    pub(crate) charge_rate: Option<u32>,
    /// mW drawn from the battery while discharging.
    #[serde(rename = "DischargeRate")]
    pub(crate) discharge_rate: Option<u32>,
    #[serde(rename = "Charging")]
    pub(crate) charging: Option<bool>,
    #[serde(rename = "Discharging")]
    pub(crate) discharging: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename = "BatteryFullChargedCapacity")]
pub(crate) struct BatteryFullChargedCapacityWmi {
    #[serde(rename = "FullChargedCapacity")]
    pub(crate) full_charged_capacity: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename = "BatteryStaticData")]
pub(crate) struct BatteryStaticDataWmi {
    #[serde(rename = "DesignedCapacity")]
    pub(crate) designed_capacity: Option<u32>,
}
