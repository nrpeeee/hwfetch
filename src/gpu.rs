//! Picks the one graphics card the app reports on. Name, NVML readings and Windows' GPU counters
//! each number the cards in their own way, so with two of them the values used to get mixed.

use super::*;
use nvml_wrapper::Nvml;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
};

const PCI_VENDOR_NVIDIA: u32 = 0x10DE;
const BYTES_PER_MIB: f64 = 1_048_576.0;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GpuAdapter {
    pub(crate) name: String,
    /// Written like the instance names of the Windows GPU counters.
    pub(crate) luid: String,
    pub(crate) vram_mb: f64,
    integrated: bool,
    vendor: u32,
    device: u32,
    subsystem: u32,
}

impl GpuAdapter {
    /// (device and vendor ID, subsystem ID) the way NVML reports them.
    fn pci_ids(&self) -> PciIds {
        (self.device << 16 | self.vendor, self.subsystem)
    }
}

type PciIds = (u32, u32);

/// The hardware adapters in Windows' order (the one driving the main display first).
fn adapters(factory: &IDXGIFactory1) -> Vec<GpuAdapter> {
    let mut found = Vec::new();
    for i in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let len = desc.Description.iter().position(|c| *c == 0);
        let raw = String::from_utf16_lossy(&desc.Description[..len.unwrap_or(128)]);
        let Some(name) = clean_str(Some(raw)) else {
            continue;
        };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || is_ignored_adapter(&name) {
            continue;
        }
        found.push(GpuAdapter {
            luid: counter_luid(desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart),
            vram_mb: desc.DedicatedVideoMemory as f64 / BYTES_PER_MIB,
            integrated: is_integrated_gpu(&name),
            vendor: desc.VendorId,
            device: desc.DeviceId,
            subsystem: desc.SubSysId,
            name,
        });
    }
    found
}

fn counter_luid(high: i32, low: u32) -> String {
    format!("luid_0x{high:08X}_0x{low:08X}")
}

/// The discrete card with the most memory, else the first integrated one. The first wins a tie.
fn pick_adapter(adapters: &[GpuAdapter]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, a) in adapters.iter().enumerate() {
        if !a.integrated && best.is_none_or(|b| a.vram_mb > adapters[b].vram_mb) {
            best = Some(i);
        }
    }
    best.or((!adapters.is_empty()).then_some(0))
}

/// NVML's index of the adapter `picked`; `None` if it is not an NVIDIA card. Identical cards are
/// paired up in order: NVML has nothing else in common with DXGI to tell them apart by.
fn nvml_index(adapters: &[GpuAdapter], picked: usize, nvml: &[PciIds]) -> Option<u32> {
    let card = &adapters[picked];
    if card.vendor != PCI_VENDOR_NVIDIA {
        return None;
    }
    let ids = card.pci_ids();
    let twins_before = adapters[..picked]
        .iter()
        .filter(|a| a.pci_ids() == ids)
        .count();
    let matching = |(i, _): &(usize, &PciIds)| nvml[*i] == ids;
    let index = nvml
        .iter()
        .enumerate()
        .filter(matching)
        .nth(twins_before)
        .map(|(i, _)| i)
        // A single NVIDIA card can only be this one.
        .or((nvml.len() == 1).then_some(0));
    index.map(|i| i as u32)
}

/// The IDs of every NVML device, by index.
fn nvml_ids(nvml: &Nvml) -> Vec<PciIds> {
    (0..nvml.device_count().unwrap_or(0))
        .map(|i| {
            nvml.device_by_index(i)
                .and_then(|d| d.pci_info())
                .map(|p| (p.pci_device_id, p.pci_sub_system_id.unwrap_or(0)))
                .unwrap_or_default()
        })
        .collect()
}

/// The chosen card and how to read it.
pub(crate) struct GpuSelection {
    factory: Option<IDXGIFactory1>,
    nvml: Option<Nvml>,
    nvml_index: Option<u32>,
    adapter: Option<GpuAdapter>,
}

impl GpuSelection {
    pub(crate) fn new() -> Self {
        let mut selection = Self {
            factory: None,
            nvml: open_nvml(),
            nvml_index: None,
            adapter: None,
        };
        selection.select();
        selection
    }

    fn select(&mut self) {
        self.factory = unsafe { CreateDXGIFactory1() }.ok();
        let adapters = self.factory.as_ref().map(adapters).unwrap_or_default();
        let picked = pick_adapter(&adapters);
        self.nvml_index = match picked {
            Some(picked) => self
                .nvml
                .as_ref()
                .and_then(|nvml| nvml_index(&adapters, picked, &nvml_ids(nvml))),
            // Windows lists no card at all: whatever NVML has is better than nothing.
            None => Some(0),
        };
        self.adapter = picked.map(|i| adapters[i].clone());
    }

    /// Chooses again after a card was added or removed, or a driver restarted.
    pub(crate) fn refresh(&mut self) {
        let current = |f: &IDXGIFactory1| unsafe { f.IsCurrent() }.as_bool();
        if self.factory.as_ref().is_some_and(|f| !current(f)) {
            self.select();
        }
    }

    pub(crate) fn adapter(&self) -> Option<&GpuAdapter> {
        self.adapter.as_ref()
    }

    pub(crate) fn read_nvml(&self) -> Option<GpuNative> {
        read_nvml(self.nvml.as_ref()?, self.nvml_index?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str, vendor: u32, device: u32, vram_mb: f64) -> GpuAdapter {
        GpuAdapter {
            name: name.into(),
            luid: String::new(),
            vram_mb,
            integrated: is_integrated_gpu(name),
            vendor,
            device,
            subsystem: 0x1234_1043,
        }
    }

    fn rtx(device: u32, vram_mb: f64) -> GpuAdapter {
        card(
            "NVIDIA GeForce RTX 4070",
            PCI_VENDOR_NVIDIA,
            device,
            vram_mb,
        )
    }

    #[test]
    fn the_discrete_card_with_the_most_memory_is_picked() {
        // An iGPU may have more memory reserved than an old card has.
        let intel = card("Intel(R) UHD Graphics", 0x8086, 1, 16_384.0);
        assert_eq!(pick_adapter(&[intel.clone(), rtx(2, 8_192.0)]), Some(1));
        assert_eq!(pick_adapter(&[rtx(2, 4_096.0), rtx(3, 8_192.0)]), Some(1));
        assert_eq!(pick_adapter(&[rtx(2, 8_192.0), rtx(2, 8_192.0)]), Some(0));
        assert_eq!(pick_adapter(&[intel]), Some(0));
        assert_eq!(pick_adapter(&[]), None);
    }

    #[test]
    fn nvml_devices_are_matched_by_pci_id_not_by_order() {
        let cards = [rtx(2, 8_192.0), rtx(3, 4_096.0), rtx(3, 4_096.0)];
        let nvml = [cards[1].pci_ids(), cards[0].pci_ids(), cards[2].pci_ids()];
        assert_eq!(nvml_index(&cards, 0, &nvml), Some(1));
        assert_eq!(nvml_index(&cards, 1, &nvml), Some(0));
        assert_eq!(nvml_index(&cards, 2, &nvml), Some(2));
    }

    #[test]
    fn nvml_is_not_used_for_another_vendors_card() {
        let radeon = card("AMD Radeon RX 9070 XT", 0x1002, 9, 16_384.0);
        let cards = [radeon, rtx(2, 8_192.0)];
        assert_eq!(nvml_index(&cards, 0, &[cards[1].pci_ids()]), None);
        assert_eq!(nvml_index(&cards, 1, &[(0, 0)]), Some(0));
        assert_eq!(nvml_index(&cards, 1, &[(0, 0), (1, 1)]), None);
    }

    #[test]
    fn luids_are_written_like_counter_instances() {
        assert_eq!(counter_luid(0, 0xD2E4), "luid_0x00000000_0x0000D2E4");
    }
}
