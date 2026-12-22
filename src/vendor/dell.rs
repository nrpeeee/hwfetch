use crate::pawnio::{NamedMutexGuard, PawnErr, PawnModule, open_pawn_module};
use crate::vendor::{VendorReading, VendorSensor, VendorSensorSource};
use hwfetch_core::decode::{dell_fan_calls_are_safe, dell_fan_multiplier, plausible_die};
use winreg::RegKey;
use winreg::enums::HKEY_LOCAL_MACHINE;

// ---------- Dell / Alienware System Management Mode (PawnIO DellSMM.bin) ----------
// The module forwards raw register values to the BIOS SMI handler and has NO per-command
// whitelist (it only checks for the Dell signature at load). To stay safe this reader issues
// exactly five read-only "get" commands, the same ones the Linux dell-smm-hwmon driver uses.
pub(crate) const DELL_SMM_GET_FAN_SPEED: u64 = 0x02A3; // ebx = fan  -> eax = RPM, or units of 30 RPM
pub(crate) const DELL_SMM_GET_FAN_TYPE: u64 = 0x03A3; // ebx = fan  -> eax low byte = type
pub(crate) const DELL_SMM_GET_NOMINAL_SPEED: u64 = 0x04A3; // ebx = fan | state << 8 -> eax = nominal speed
pub(crate) const DELL_SMM_GET_TEMP: u64 = 0x10A3; // ebx = sensor -> eax low byte = deg C
pub(crate) const DELL_SMM_GET_TEMP_TYPE: u64 = 0x11A3; // ebx = sensor -> eax low byte = type
pub(crate) const DELL_TEMP_TYPE_CPU: u64 = 0;
pub(crate) const DELL_TEMP_TYPE_GPU: u64 = 1;
pub(crate) const DELL_FAN_TYPE_CPU: u64 = 0;
pub(crate) const DELL_FAN_TYPE_GPU: u64 = 2;
pub(crate) const DELL_MAX_TEMP_SENSORS: u64 = 8;
pub(crate) const DELL_MAX_FANS: u64 = 3;
/// Fan states whose nominal speed is read: off, low, high.
const DELL_FAN_STATES: u64 = 3;
/// Models that report RPM although their nominal speeds suggest otherwise (from dell-smm-hwmon).
const DELL_PLAIN_RPM_MODELS: [&str; 3] = ["Latitude D520", "Studio", "MXC051"];
pub(crate) const DELL_SMM_INVALID: u64 = 0xFFFF;

/// Anything above this is a glitch, not a fan (0 RPM is valid: a stopped fan under passive cooling).
pub(crate) const DELL_MAX_FAN_RPM: f64 = 12_000.0;

#[derive(Clone, Debug, Default)]
pub(crate) struct DellReading {
    pub(crate) cpu_temp: Option<f64>,
    pub(crate) gpu_temp: Option<f64>,
    pub(crate) cpu_fan: Option<f64>,
    pub(crate) gpu_fan: Option<f64>,
}

pub(crate) struct DellSmm {
    pub(crate) module: PawnModule,
    pub(crate) cpu_sensor: Option<u64>,
    pub(crate) gpu_sensor: Option<u64>,
    pub(crate) cpu_fan: Option<u64>,
    pub(crate) gpu_fan: Option<u64>,
    /// Raw fan speed -> RPM: 1, or 30 on older BIOSes.
    fan_multiplier: f64,
}

/// SMBIOS product name, e.g. "XPS 15 9520".
fn product_name() -> String {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"HARDWARE\DESCRIPTION\System\BIOS")
        .and_then(|k| k.get_value("SystemProductName"))
        .unwrap_or_default()
}

/// True on a model listed in `DELL_PLAIN_RPM_MODELS`.
fn reports_plain_rpm(model: &str) -> bool {
    DELL_PLAIN_RPM_MODELS.iter().any(|m| model.contains(m))
}

impl DellSmm {
    pub(crate) fn open() -> Result<Self, PawnErr> {
        let module = open_pawn_module("DellSMM.bin")?;
        // Held across the whole discovery (the per-query locks inside `query` are re-entrant).
        let _bus =
            NamedMutexGuard::isa_bus().ok_or_else(|| PawnErr::Failed("ISA bus busy".into()))?;
        let mut d = Self {
            module,
            cpu_sensor: None,
            gpu_sensor: None,
            cpu_fan: None,
            gpu_fan: None,
            fan_multiplier: 1.0,
        };

        let temp_types: [Option<u64>; DELL_MAX_TEMP_SENSORS as usize] =
            std::array::from_fn(|i| d.query(DELL_SMM_GET_TEMP_TYPE, i as u64).map(|t| t & 0xFF));
        d.cpu_sensor = temp_types
            .iter()
            .position(|&t| t == Some(DELL_TEMP_TYPE_CPU))
            .map(|i| i as u64);
        d.gpu_sensor = temp_types
            .iter()
            .position(|&t| t == Some(DELL_TEMP_TYPE_GPU))
            .map(|i| i as u64);

        // With no fan detected, no later poll issues a fan call either.
        let model = product_name();
        if dell_fan_calls_are_safe(&model) {
            let fan_types: [Option<u64>; DELL_MAX_FANS as usize] =
                std::array::from_fn(|i| d.query(DELL_SMM_GET_FAN_TYPE, i as u64).map(|t| t & 0xFF));
            d.cpu_fan = fan_types
                .iter()
                .position(|&t| t == Some(DELL_FAN_TYPE_CPU))
                .map(|i| i as u64);
            d.gpu_fan = fan_types
                .iter()
                .position(|&t| t == Some(DELL_FAN_TYPE_GPU))
                .map(|i| i as u64);
        }

        if d.cpu_sensor.is_none()
            && d.gpu_sensor.is_none()
            && d.cpu_fan.is_none()
            && d.gpu_fan.is_none()
        {
            return Err(PawnErr::Unsupported);
        }

        if !reports_plain_rpm(&model) {
            d.fan_multiplier = dell_fan_multiplier(&d.nominal_fan_speeds());
        }
        Ok(d)
    }

    /// The nominal speed of every state of the detected fans, as far as the BIOS reports them.
    fn nominal_fan_speeds(&self) -> Vec<u64> {
        [self.cpu_fan, self.gpu_fan]
            .into_iter()
            .flatten()
            .flat_map(|fan| (0..DELL_FAN_STATES).map(move |state| fan | state << 8))
            .filter_map(|index| self.query(DELL_SMM_GET_NOMINAL_SPEED, index))
            // A BIOS without this command hands the command code back unchanged.
            .filter(|&eax| eax != DELL_SMM_GET_NOMINAL_SPEED)
            .map(|eax| eax & 0xFFFF)
            .collect()
    }

    /// One SMM call: eax = command, ebx = index. Returns eax, or None for BIOS "invalid" replies.
    pub(crate) fn query(&self, command: u64, index: u64) -> Option<u64> {
        // The module has no whitelist of its own: only the five read-only commands go through.
        if !matches!(
            command,
            DELL_SMM_GET_FAN_SPEED
                | DELL_SMM_GET_FAN_TYPE
                | DELL_SMM_GET_NOMINAL_SPEED
                | DELL_SMM_GET_TEMP
                | DELL_SMM_GET_TEMP_TYPE
        ) {
            return None;
        }
        let _bus = NamedMutexGuard::isa_bus()?;
        // input order: eax, ecx, edx, ebx, esi, edi
        let out = self
            .module
            .call(c"ioctl_query_smm", &[command, 0, 0, index, 0, 0], 6)?;
        let eax = out[0] & 0xFFFF_FFFF;
        (eax != 0xFFFF_FFFF && (eax & 0xFFFF) != DELL_SMM_INVALID).then_some(eax)
    }

    pub(crate) fn temp(&self, sensor: Option<u64>) -> Option<f64> {
        let raw = self.query(DELL_SMM_GET_TEMP, sensor?)?;
        plausible_die((raw & 0xFF) as f64)
    }
    pub(crate) fn fan_rpm(&self, fan: Option<u64>) -> Option<f64> {
        let rpm = (self.query(DELL_SMM_GET_FAN_SPEED, fan?)? & 0xFFFF) as f64 * self.fan_multiplier;
        (0.0..=DELL_MAX_FAN_RPM).contains(&rpm).then_some(rpm)
    }
    pub(crate) fn read(&self) -> DellReading {
        // Hold the bus lock for the whole poll (Windows mutexes are re-entrant per thread, so the
        // per-query locks inside `query` still succeed) instead of re-taking it four times.
        let Some(_bus) = NamedMutexGuard::isa_bus() else {
            return DellReading::default();
        };
        DellReading {
            cpu_temp: self.temp(self.cpu_sensor),
            gpu_temp: self.temp(self.gpu_sensor),
            cpu_fan: self.fan_rpm(self.cpu_fan),
            gpu_fan: self.fan_rpm(self.gpu_fan),
        }
    }
}

impl VendorSensorSource for DellSmm {
    fn read_sensors(&self) -> Result<Vec<VendorReading>, String> {
        let r = self.read();
        let readings: Vec<VendorReading> = [
            (VendorSensor::CpuTemp, r.cpu_temp),
            (VendorSensor::GpuTemp, r.gpu_temp),
            (VendorSensor::CpuFan, r.cpu_fan),
            (VendorSensor::GpuFan, r.gpu_fan),
        ]
        .into_iter()
        .filter_map(|(sensor, value)| value.map(|value| VendorReading { sensor, value }))
        .collect();
        if readings.is_empty() {
            Err("no plausible readings returned".into())
        } else {
            Ok(readings)
        }
    }
}
