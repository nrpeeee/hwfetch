// Laptop / OEM-specific sensor readers. Each file talks to one vendor interface and fills only
// the gaps left by the generic sources (see collector.rs for the priority order).
mod acer; // Acer gaming WMI (no driver)
mod dell; // Dell / Alienware SMM through the PawnIO driver
pub(crate) use acer::*;
pub(crate) use dell::*;

use crate::model::SensorKind;

/// What an OEM reading measures. The collector matches on this, never on display text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VendorSensor {
    CpuTemp,
    GpuTemp,
    SystemTemp,
    CpuFan,
    GpuFan,
}

impl VendorSensor {
    /// Row label on the Sensors tab (before any vendor prefix / suffix).
    pub(crate) fn label(self) -> &'static str {
        match self {
            VendorSensor::CpuTemp => "CPU temp",
            VendorSensor::GpuTemp => "GPU temp",
            VendorSensor::SystemTemp => "System temp",
            VendorSensor::CpuFan => "CPU fan",
            VendorSensor::GpuFan => "GPU fan",
        }
    }

    pub(crate) fn kind(self) -> SensorKind {
        match self {
            VendorSensor::CpuTemp | VendorSensor::GpuTemp | VendorSensor::SystemTemp => {
                SensorKind::Temp
            }
            VendorSensor::CpuFan | VendorSensor::GpuFan => SensorKind::Fan,
        }
    }
}

/// One reading from an OEM sensor source, shared by every vendor reader.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VendorReading {
    pub(crate) sensor: VendorSensor,
    pub(crate) value: f64,
}

/// The value of `sensor` in `readings`, if that source reported it.
pub(crate) fn vendor_value(readings: &[VendorReading], sensor: VendorSensor) -> Option<f64> {
    readings
        .iter()
        .find(|r| r.sensor == sensor)
        .map(|r| r.value)
}

/// An OEM reader (Acer WMI, Dell SMM, ...) that yields plausible readings or a reason why not.
/// The collector polls and caches sources through this trait, so adding a vendor means one impl.
pub(crate) trait VendorSensorSource {
    fn read_sensors(&self) -> Result<Vec<VendorReading>, String>;
}
