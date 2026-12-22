#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

slint::include_modules!();

// ---- data sources (each talks to one piece of hardware / OS API) ----
mod gpu; // which graphics card is reported (DXGI + NVML)
mod native; // NVML, drive SMART, topology, RAM, IP
mod net; // network traffic of the physical cards
mod pawnio; // PawnIO driver: CPU MSR/SMN/PCI modules and the motherboard Super I/O chip
mod pdh; // Windows performance counters (CPU, disk, GPU)
mod static_info; // one-time hardware facts (WMI / registry)
mod vendor; // laptop / OEM readers (Acer WMI, Dell SMM)
mod wmi_types; // serde shapes of the WMI classes we query
// ---- model and presentation ----
mod app; // window wiring and the polling loop
mod collector; // background sampling pipeline
mod details; // cards, filter and layout of the Details screen
mod format; // number / temperature formatting
mod model; // TelemetrySnapshot and friends
mod polled; // generic poll / retry / hold logic for sensor sources
mod sensors; // Sensors-tab rows and hero tiles
mod sources; // the PawnIO readers as polled sources
mod titlebar; // native title bar colors (DWM)
mod ui_glue; // helpers that turn snapshots into Slint models
mod view; // dashboard card bindings
mod wmi_worker; // the WMI thread: inventory, Acer, ACPI zones, battery

// Pure decoders and thresholds live in the `hwfetch-core` crate (tested on any platform).
use hwfetch_core::{decode, thresholds};

// Shared prelude: modules pull these in with `use super::*` / `use crate::*`.
use decode::*;
use details::*;
use format::*;
use model::*;
use native::*;
use pawnio::*;
use pdh::*;
use ui_glue::*;
use vendor::*;
use wmi_types::*;

use collector::{CollectorHandle, Pace, spawn_collector};
use sensors::build_sensor_section;
use serde::Deserialize;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};
use static_info::{
    StaticInfo, collect_static_sections, drive_usage, drive_usage_text, is_ignored_adapter,
    system_drive,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use thresholds::*;
use view::apply;
use windows::core::PCWSTR;
use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};
use wmi::WMIConnection;

/// Time span of the history graphs. The dashboard labels them "60s" and draws a grid line every
/// 10 seconds, so the sample count follows from the sampling interval.
const HISTORY_SECS: usize = 60;
const HISTORY_LEN: usize = HISTORY_SECS * 1000 / collector::LOOP_INTERVAL.as_millis() as usize;

fn main() -> Result<(), slint::PlatformError> {
    native::restrict_dll_search();
    app::run()
}
