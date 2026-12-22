use crate::model::SensorKind;
use crate::vendor::{VendorReading, VendorSensor};
use crate::wmi_worker::{WMI_ROOT_NAMESPACE, WmiFailure};
use hwfetch_core::decode::plausible_die;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use wmi::WMIConnection;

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
    con: WMIConnection,
    path: String,
    /// How this firmware's method takes its argument, once a call has worked.
    argument: Cell<Option<ArgumentType>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgumentType {
    Number,
    Text,
}

impl AcerGaming {
    /// A missing-class error on a machine without the Acer gaming WMI class, or where root\WMI
    /// cannot be opened at all (which says nothing about Acer); any other error when the class
    /// exists but cannot be used. The query returns immediately, so a missing class is normally
    /// reported by the first result and not by `exec_query`.
    pub(crate) fn new() -> Result<Self, WmiFailure> {
        let absent = |_| WmiFailure::missing_class();
        let con = WMIConnection::with_namespace_path(WMI_ROOT_NAMESPACE).map_err(absent)?;
        let first = con
            .exec_query("SELECT * FROM AcerGamingFunction")
            .map_err(absent)?
            .next()
            .ok_or_else(WmiFailure::missing_class)?;
        let path = first.and_then(|obj| obj.path())?;
        Ok(Self {
            con,
            path,
            argument: Cell::new(None),
        })
    }

    fn call(&self, id: u32, argument: ArgumentType) -> Result<u64, WmiFailure> {
        const METHOD: &str = "GetGamingSysInfo";
        let out: AcerOut = match argument {
            ArgumentType::Number => self.con.exec_instance_method::<AcerGamingFunction, _>(
                &self.path,
                METHOD,
                AcerIn { gm_input: id },
            )?,
            ArgumentType::Text => self.con.exec_instance_method::<AcerGamingFunction, _>(
                &self.path,
                METHOD,
                AcerInStr {
                    gm_input: id.to_string(),
                },
            )?,
        };
        variant_u64(&out.gm_output).ok_or_else(|| WmiFailure::other("unexpected output type"))
    }

    /// Calls the method with the argument type that worked before, or finds out which one does.
    fn raw(&self, id: u32) -> Result<u64, WmiFailure> {
        if let Some(argument) = self.argument.get() {
            return self.call(id, argument);
        }
        let mut result = self.call(id, ArgumentType::Number);
        let mut argument = ArgumentType::Number;
        // Without the rights for the call, another argument type does not help.
        if result.as_ref().is_err_and(|e| !e.is_access_denied()) {
            argument = ArgumentType::Text;
            result = self.call(id, argument);
        }
        if result.is_ok() {
            self.argument.set(Some(argument));
        }
        result
    }

    pub(crate) fn read_all(&self) -> Result<Vec<VendorReading>, WmiFailure> {
        let cmds = [
            (VendorSensor::CpuTemp, 0x0101u32),
            (VendorSensor::CpuFan, 0x0201),
            (VendorSensor::SystemTemp, 0x0301),
            (VendorSensor::GpuFan, 0x0601),
            (VendorSensor::GpuTemp, 0x0A01),
        ];
        let mut out = Vec::new();
        let mut first_err: Option<WmiFailure> = None;
        for (sensor, id) in cmds {
            match self.raw(id) {
                Ok(raw) => {
                    // Low byte is the ACPI/EC status code (0 = success); upper 32 bits must be zero.
                    if (raw >> 32) != 0 || (raw & 0xFF) != 0 {
                        continue;
                    }
                    let value = f64::from(((raw >> 8) & 0xFFFF) as u32);
                    let plausible = match sensor.kind() {
                        SensorKind::Fan => value <= 12_000.0,
                        _ => plausible_die(value).is_some(),
                    };
                    if plausible {
                        out.push(VendorReading { sensor, value });
                    }
                }
                Err(e) if e.is_access_denied() => return Err(e),
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        if out.is_empty() {
            Err(first_err.unwrap_or_else(|| WmiFailure::other("no plausible readings returned")))
        } else {
            Ok(out)
        }
    }
}
