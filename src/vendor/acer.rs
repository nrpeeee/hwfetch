use crate::model::SensorKind;
use crate::vendor::{VendorReading, VendorSensor, VendorSensorSource};
use hwfetch_core::decode::plausible_die;
use serde::{Deserialize, Serialize};
use wmi::{WMIConnection, WMIError};

#[derive(Deserialize)]
#[serde(rename = "AcerGamingFunction")]
pub(crate) struct AcerGamingFunction {
    #[serde(rename = "InstanceName")]
    pub(crate) _instance_name: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct AcerIn {
    #[serde(rename = "gmInput")]
    pub(crate) gm_input: u32,
}

#[derive(Serialize)]
pub(crate) struct AcerInStr {
    #[serde(rename = "gmInput")]
    pub(crate) gm_input: String,
}

#[derive(Deserialize)]
pub(crate) struct AcerOut {
    #[serde(rename = "gmOutput")]
    pub(crate) gm_output: wmi::Variant,
}

pub(crate) fn variant_u64(v: &wmi::Variant) -> Option<u64> {
    use wmi::Variant as V;
    match v {
        V::UI8(x) => Some(*x),
        V::UI4(x) => Some(u64::from(*x)),
        V::UI2(x) => Some(u64::from(*x)),
        V::UI1(x) => Some(u64::from(*x)),
        // Signed variants keep their raw bit pattern: the status byte is inspected, not the sign.
        V::I8(x) => Some(*x as u64),
        V::I4(x) => Some(u64::from(*x as u32)),
        V::I2(x) => Some(u64::from(*x as u16)),
        V::I1(x) => Some(u64::from(*x as u8)),
        V::String(s) => {
            let t = s.trim();
            if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()
            } else {
                t.parse().ok()
            }
        }
        _ => None,
    }
}

pub(crate) struct AcerGaming {
    pub(crate) con: WMIConnection,
    pub(crate) path: String,
}

/// `WBEM_E_NOT_FOUND` / `WBEM_E_INVALID_CLASS`: the queried class does not exist.
const WBEM_E_NOT_FOUND: i32 = 0x8004_1002_u32 as i32;
const WBEM_E_INVALID_CLASS: i32 = 0x8004_1010_u32 as i32;

fn is_missing_class(e: &WMIError) -> bool {
    matches!(
        e,
        WMIError::HResultError {
            hres: WBEM_E_NOT_FOUND | WBEM_E_INVALID_CLASS
        }
    )
}

impl AcerGaming {
    /// `Ok(None)` on a machine without the Acer gaming WMI class, or where root\WMI cannot be
    /// opened at all (which says nothing about Acer); `Err` when the class exists but cannot be
    /// used. The query returns immediately, so a missing class is normally reported by the first
    /// result and not by `exec_query`.
    pub(crate) fn new() -> Result<Option<Self>, String> {
        let Ok(con) = WMIConnection::with_namespace_path(r"root\WMI") else {
            return Ok(None);
        };
        let Ok(mut it) = con.exec_query("SELECT * FROM AcerGamingFunction") else {
            return Ok(None);
        };
        let Some(first) = it.next() else {
            return Ok(None);
        };
        let path = match first {
            Err(e) if is_missing_class(&e) => return Ok(None),
            first => first
                .and_then(|obj| obj.path())
                .map_err(|e| e.to_string())?,
        };
        Ok(Some(Self { con, path }))
    }

    pub(crate) fn raw(&self, id: u32) -> Result<u64, String> {
        let first = self
            .con
            .exec_instance_method::<AcerGamingFunction, AcerOut>(
                &self.path,
                "GetGamingSysInfo",
                AcerIn { gm_input: id },
            );
        let out = match first {
            Ok(o) => o,
            Err(e1) => self
                .con
                .exec_instance_method::<AcerGamingFunction, AcerOut>(
                    &self.path,
                    "GetGamingSysInfo",
                    AcerInStr {
                        gm_input: id.to_string(),
                    },
                )
                .map_err(|e2| format!("{e1}; string fallback failed: {e2}"))?,
        };
        variant_u64(&out.gm_output).ok_or_else(|| "unexpected output type".to_string())
    }

    pub(crate) fn read_all(&self) -> Result<Vec<VendorReading>, String> {
        let cmds = [
            (VendorSensor::CpuTemp, 0x0101u32),
            (VendorSensor::CpuFan, 0x0201),
            (VendorSensor::SystemTemp, 0x0301),
            (VendorSensor::GpuFan, 0x0601),
            (VendorSensor::GpuTemp, 0x0A01),
        ];
        let mut out = Vec::new();
        let mut first_err: Option<String> = None;
        for (sensor, id) in cmds {
            match self.raw(id) {
                Ok(raw) => {
                    // Low byte is the ACPI/EC status code (0 = success); upper 32 bits must be zero.
                    if (raw >> 32) != 0 || (raw & 0xFF) != 0 {
                        continue;
                    }
                    let value = ((raw >> 8) & 0xFFFF) as u32;
                    let plausible = match sensor.kind() {
                        SensorKind::Fan => value <= 12_000,
                        _ => plausible_die(f64::from(value)).is_some(),
                    };
                    if plausible {
                        out.push(VendorReading {
                            sensor,
                            value: f64::from(value),
                        });
                    }
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        if out.is_empty() {
            Err(first_err.unwrap_or_else(|| "no plausible readings returned".into()))
        } else {
            Ok(out)
        }
    }
}

impl VendorSensorSource for AcerGaming {
    fn read_sensors(&self) -> Result<Vec<VendorReading>, String> {
        self.read_all()
    }
}
