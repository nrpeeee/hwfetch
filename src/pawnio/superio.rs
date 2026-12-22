use crate::pawnio::{NamedMutexGuard, PawnErr, PawnModule, open_pawn_module};
use hwfetch_core::decode::{
    SioChip, SioFamily, SioTempRole, ite_chip, ite_fan_rpm, ite_temp_celsius, nuvoton_chip,
    nuvoton_fan_rpm, nuvoton_temp_celsius, nuvoton_temp_role,
};
use std::thread;
use std::time::Duration;

// ---------- Super I/O hardware monitor (PawnIO LpcIO.bin) ----------
// Motherboards from ASUS, Gigabyte, MSI, ASRock and others put fan tachometers and temperature
// inputs in a Nuvoton or ITE "Super I/O" chip on the LPC bus. LpcIO.bin is a port gateway:
// it only allows the chip's own index/data ports and the I/O ranges the chip itself declares.
// The chip detection and register decoding below follow the Linux nct6775 / it87 drivers and
// LibreHardwareMonitor (see decode.rs for the pure parts).
//
// Probing writes the chip's "enter configuration mode" key to ports 0x2E / 0x4E. That is how
// every monitoring tool detects these chips, but on a few machines (some laptops put their
// embedded controller there) it can confuse the firmware. So the probe is skipped by default on
// portable chassis and on machines where a laptop vendor reader (Dell SMM, Acer WMI) is active;
// HWFETCH_FORCE_SUPERIO=1 probes anyway. HWFETCH_NO_SUPERIO=1 skips it everywhere.
//
// Voltages are deliberately not read: every board scales its rails with its own resistor
// dividers, so a raw value would be wrong without a per-board table.

/// Environment variable that disables all Super I/O probing.
const SUPERIO_DISABLE_ENV: &str = "HWFETCH_NO_SUPERIO";
/// The same switch under the app's former name, still honored.
const SUPERIO_DISABLE_ENV_LEGACY: &str = "PCINFO_NO_SUPERIO";
/// Environment variable that probes even where the probe is skipped by default (laptops).
const SUPERIO_FORCE_ENV: &str = "HWFETCH_FORCE_SUPERIO";

/// Index port of each LpcIO slot (slot 0 = 0x2E, slot 1 = 0x4E).
const SLOT_COUNT: u64 = 2;
const SLOT_PORTS: [u64; SLOT_COUNT as usize] = [0x2E, 0x4E];

// Super I/O configuration registers (common to Nuvoton and ITE).
const REG_LOGICAL_DEVICE: u64 = 0x07;
const REG_CHIP_ID: u64 = 0x20;
const REG_DEVICE_ENABLE: u64 = 0x30;
const REG_BASE_ADDRESS: u64 = 0x60;
const MIN_PLAUSIBLE_BASE: u64 = 0x100;
/// Pause between the two reads that must agree before a base address is trusted.
const ADDRESS_VERIFY_DELAY: Duration = Duration::from_millis(1);

// Nuvoton specifics.
const NUVOTON_ENTER_KEY: [u64; 2] = [0x87, 0x87];
const NUVOTON_EXIT_KEY: u64 = 0xAA;
const NUVOTON_HWM_LDN: u64 = 0x0B;
/// The one supported Nuvoton chip that has no lockable hardware-monitor I/O space.
const NCT6779_NAME: &str = "NCT6779D";
const NUVOTON_REG_IO_SPACE_LOCK: u64 = 0x28;
const NUVOTON_IO_SPACE_LOCK_BIT: u64 = 0x10;
const NUVOTON_ADDR_PORT_OFFSET: u64 = 5;
const NUVOTON_DATA_PORT_OFFSET: u64 = 6;
const NUVOTON_REG_BANK_SELECT: u64 = 0x4E;
const NUVOTON_BANK_SHIFT: u32 = 8;
const NUVOTON_FAN_REGS: [u16; 7] = [0x4C0, 0x4C2, 0x4C4, 0x4C6, 0x4C8, 0x4CA, 0x4CE];
/// (temperature register, its source-select register) for the two fixed channels.
const NUVOTON_FIXED_TEMPS: [(u16, u16); 2] = [(0x27, 0x621), (0x150, 0x622)];
/// Monitored temperature registers and the registers that select what each one measures.
const NUVOTON_MONITOR_TEMPS: [(u16, u16); 6] = [
    (0x73, 0x100),
    (0x75, 0x200),
    (0x77, 0x300),
    (0x79, 0x800),
    (0x7B, 0x900),
    (0x7D, 0xA00),
];
/// NCT6779 has one monitor channel fewer than its successors.
const NCT6779_MONITOR_TEMPS: usize = 5;
const NUVOTON_SOURCE_MASK: u16 = 0x1F;
/// Registers that hold a 16-bit value (high byte first); the rest are single bytes.
const NUVOTON_WORD_TEMP_REGS: [u16; 7] = [0x150, 0x73, 0x75, 0x77, 0x79, 0x7B, 0x7D];

// ITE specifics.
const ITE_ENTER_KEY: [u64; 3] = [0x87, 0x01, 0x55];
const ITE_ENTER_LAST_KEY_SLOT0: u64 = 0x55;
const ITE_ENTER_LAST_KEY_SLOT1: u64 = 0xAA;
const ITE_REG_CONFIG_CONTROL: u64 = 0x02;
const ITE_EXIT_VALUE: u64 = 0x02;
const ITE_HWM_LDN: u64 = 0x04;
const ITE_ADDR_PORT_OFFSET: u64 = 5;
const ITE_DATA_PORT_OFFSET: u64 = 6;
const ITE_VENDOR_ID_REG: u8 = 0x58;
const ITE_VENDOR_IDS: [u8; 2] = [0x90, 0x7F];
const ITE_CONFIG_REG: u8 = 0x00;
const ITE_CONFIG_REQUIRED_BIT: u8 = 0x10;
const ITE_TEMP_BASE_REG: u8 = 0x29;
const ITE_FAN_LOW_REGS: [u8; 6] = [0x0D, 0x0E, 0x0F, 0x80, 0x82, 0x4C];
const ITE_FAN_HIGH_REGS: [u8; 6] = [0x18, 0x19, 0x1A, 0x81, 0x83, 0x4D];
const ITE_FAN_LOW_REGS_ALT: [u8; 6] = [0x0D, 0x0E, 0x0F, 0x80, 0x82, 0x93];
const ITE_FAN_HIGH_REGS_ALT: [u8; 6] = [0x18, 0x19, 0x1A, 0x81, 0x83, 0x94];
/// Bit 4 / 5 of this register enable the 16-bit counters of fans 4 / 5; bit 2 fan 6.
const ITE_FAN_16BIT_REG: u8 = 0x0C;
const ITE_FAN4_ENABLE_BIT: u8 = 4;
const ITE_FAN5_ENABLE_BIT: u8 = 5;
const ITE_FAN6_ENABLE_BIT: u8 = 2;
/// On chips with the alternate sixth fan counter, bit 3 of this register enables fan 6.
const ITE_ALT_FAN6_ENABLE_REG: u8 = 0x0B;
const ITE_ALT_FAN6_ENABLE_BIT: u8 = 3;
const ITE_BASE_ALIGNMENT_MASK: u64 = 0xF007;

/// With two chips, LpcIO has to switch its port allow-list to read the second one. The chip on
/// the first slot is read on every poll, any other only on every Nth poll (its last values are
/// reused in between), so the slot switch and config-mode round trip happen less often.
const SECONDARY_CHIP_EVERY_POLLS: u32 = 3;

/// ID values an empty bus returns: nothing answered, so nothing needs leaving config mode.
fn chip_answered(id: u64) -> bool {
    id != 0 && id != 0xFFFF
}

/// One detected chip: where its hardware monitor lives.
#[derive(Clone, Debug)]
pub(crate) struct SioDevice {
    chip: SioChip,
    slot: u64,
    /// I/O base of the hardware monitor logical device.
    base: u16,
    /// Nuvoton: (temperature register, what it measures), resolved once after detection. The
    /// source-select registers are set by the BIOS, so re-reading them every poll was wasted
    /// bus time. Empty until resolved (and for ITE chips, which claim no roles).
    temp_channels: Vec<(u16, SioTempRole)>,
}

#[derive(Clone, Debug)]
pub(crate) struct SioTemp {
    pub(crate) label: String,
    pub(crate) role: Option<SioTempRole>,
    pub(crate) celsius: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct SioFan {
    pub(crate) label: String,
    /// True for the tachometer on the CPU_FAN header.
    pub(crate) is_cpu: bool,
    pub(crate) rpm: f64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SuperIoReading {
    pub(crate) temps: Vec<SioTemp>,
    pub(crate) fans: Vec<SioFan>,
}

pub(crate) struct SuperIo {
    module: PawnModule,
    devices: Vec<SioDevice>,
    /// Chip IDs that answered but that this reader does not know (shown for bug reports).
    unsupported: Vec<String>,
    /// LpcIO keeps one allow-list of ports; this is the slot it currently holds.
    active_slot: Option<u64>,
    /// Nuvoton bank currently selected, while the ISA bus lock is held. Reset at the start of
    /// every read: another tool may have switched banks while we did not hold the lock.
    bank: std::cell::Cell<Option<u64>>,
    /// Last reading of each device (same order as `devices`), for chips read every Nth poll.
    last: Vec<SuperIoReading>,
    polls: u32,
}

impl SuperIo {
    pub(crate) fn disabled_by_user() -> bool {
        [SUPERIO_DISABLE_ENV, SUPERIO_DISABLE_ENV_LEGACY]
            .iter()
            .any(|name| env_flag(name))
    }

    pub(crate) fn forced_by_user() -> bool {
        env_flag(SUPERIO_FORCE_ENV)
    }

    /// Opens LpcIO.bin and detects the chips. `Ok` with no devices means "no supported chip".
    pub(crate) fn open() -> Result<Self, PawnErr> {
        let module = open_pawn_module("LpcIO.bin")?;
        let mut sio = Self {
            module,
            devices: Vec::new(),
            unsupported: Vec::new(),
            active_slot: None,
            bank: std::cell::Cell::new(None),
            last: Vec::new(),
            polls: 0,
        };
        let _bus = NamedMutexGuard::isa_bus()?;
        for slot in 0..SLOT_COUNT {
            sio.detect_slot(slot);
        }
        for i in 0..sio.devices.len() {
            let (slot, family) = (sio.devices[i].slot, sio.devices[i].chip.family);
            if family == SioFamily::Nuvoton && sio.activate(slot, family) {
                sio.devices[i].temp_channels = sio.nuvoton_resolve_channels(&sio.devices[i]);
            }
        }
        sio.last = vec![SuperIoReading::default(); sio.devices.len()];
        Ok(sio)
    }

    /// Chip IDs that answered but are not supported, for the Sensors tab.
    pub(crate) fn unsupported_notes(&self) -> &[String] {
        &self.unsupported
    }

    pub(crate) fn chip_names(&self) -> Vec<&'static str> {
        self.devices.iter().map(|d| d.chip.name).collect()
    }

    pub(crate) fn has_devices(&self) -> bool {
        !self.devices.is_empty()
    }

    // ----- raw LpcIO calls -----

    fn call(&self, name: &std::ffi::CStr, input: &[u64], out: usize) -> Option<Vec<u64>> {
        self.module.call(name, input, out)
    }

    fn select_slot(&self, slot: u64) -> bool {
        self.call(c"ioctl_select_slot", &[slot], 0).is_some()
    }

    fn find_bars(&self) -> bool {
        self.call(c"ioctl_find_bars", &[], 0).is_some()
    }

    fn port_write(&self, port: u64, value: u64) -> bool {
        self.call(c"ioctl_pio_outb", &[port, value], 0).is_some()
    }

    fn port_read(&self, port: u64) -> Option<u64> {
        self.call(c"ioctl_pio_inb", &[port], 1).map(|o| o[0] & 0xFF)
    }

    fn config_read(&self, reg: u64) -> Option<u64> {
        self.call(c"ioctl_superio_inb", &[reg], 1)
            .map(|o| o[0] & 0xFF)
    }

    fn config_read_word(&self, reg: u64) -> Option<u64> {
        self.call(c"ioctl_superio_inw", &[reg], 1)
            .map(|o| o[0] & 0xFFFF)
    }

    fn config_write(&self, reg: u64, value: u64) -> bool {
        self.call(c"ioctl_superio_outb", &[reg, value], 0).is_some()
    }

    /// Selects a logical device and reads its base address twice; both reads must agree.
    fn logical_device_base(&self, ldn: u64) -> Option<u64> {
        self.config_write(REG_LOGICAL_DEVICE, ldn);
        let first = self.config_read_word(REG_BASE_ADDRESS)?;
        thread::sleep(ADDRESS_VERIFY_DELAY);
        let second = self.config_read_word(REG_BASE_ADDRESS)?;
        (first == second).then_some(first)
    }

    // ----- detection -----

    fn detect_slot(&mut self, slot: u64) {
        if !self.select_slot(slot) {
            return;
        }
        let port = SLOT_PORTS[slot as usize];
        self.active_slot = Some(slot);
        if self.try_nuvoton(slot, port) || self.try_ite(slot, port) {
            return;
        }
        // Nothing recognized: leave the slot without a stale allow-list.
        self.active_slot = None;
    }

    /// Records a chip ID neither family knows. Both probes can see the same unknown chip, so
    /// each note is kept once.
    fn note_unsupported(&mut self, port: u64, id: u64) {
        let known = nuvoton_chip(id as u16).is_some() || ite_chip(id as u16).is_some();
        if !chip_answered(id) || known {
            return;
        }
        let note = format!("unrecognized chip ID {id:#06X} at port {port:#X}");
        if !self.unsupported.contains(&note) {
            self.unsupported.push(note);
        }
    }

    // ----- configuration mode -----

    fn enter_nuvoton(&self, port: u64) {
        for key in NUVOTON_ENTER_KEY {
            self.port_write(port, key);
        }
    }

    fn exit_nuvoton(&self, port: u64) {
        self.port_write(port, NUVOTON_EXIT_KEY);
    }

    fn enter_ite(&self, slot: u64, port: u64) {
        for key in ITE_ENTER_KEY {
            self.port_write(port, key);
        }
        let last = if slot == 0 {
            ITE_ENTER_LAST_KEY_SLOT0
        } else {
            ITE_ENTER_LAST_KEY_SLOT1
        };
        self.port_write(port, last);
    }

    fn exit_ite(&self) {
        self.config_write(ITE_REG_CONFIG_CONTROL, ITE_EXIT_VALUE);
    }

    /// Every path after the enter key leaves configuration mode again (the exit key is a
    /// harmless index write when no Nuvoton chip is listening).
    fn try_nuvoton(&mut self, slot: u64, port: u64) -> bool {
        self.enter_nuvoton(port);
        let id = self.config_read_word(REG_CHIP_ID);
        let device = match id.map(|id| (id, nuvoton_chip(id as u16))) {
            Some((_, Some(chip))) => self.nuvoton_device(chip, slot),
            // An ITE chip still in configuration mode (left there by another tool, or by this
            // app for slot 1) answers here with its own ID; that is the ITE probe's business.
            Some((id, None)) => {
                self.note_unsupported(port, id);
                None
            }
            None => None,
        };
        self.exit_nuvoton(port);
        self.push_device(device)
    }

    fn push_device(&mut self, device: Option<SioDevice>) -> bool {
        match device {
            Some(d) => {
                self.devices.push(d);
                true
            }
            None => false,
        }
    }

    /// Runs inside configuration mode: finds the hardware monitor base and unlocks its I/O space.
    fn nuvoton_device(&self, chip: SioChip, slot: u64) -> Option<SioDevice> {
        let base = self.logical_device_base(NUVOTON_HWM_LDN)? & !0x7;
        let enabled = self.config_read(REG_DEVICE_ENABLE)? & 1 != 0;
        if base < MIN_PLAUSIBLE_BASE || !enabled {
            return None;
        }
        // NCT6791 and newer can lock the hardware monitor's I/O space; the Linux driver clears
        // the same bit before using it.
        if chip.name != NCT6779_NAME {
            let lock = self.config_read(NUVOTON_REG_IO_SPACE_LOCK)?;
            if lock & NUVOTON_IO_SPACE_LOCK_BIT != 0 {
                self.config_write(NUVOTON_REG_IO_SPACE_LOCK, lock & !NUVOTON_IO_SPACE_LOCK_BIT);
            }
        }
        self.find_bars().then_some(SioDevice {
            chip,
            slot,
            base: base as u16,
            temp_channels: Vec::new(),
        })
    }

    fn try_ite(&mut self, slot: u64, port: u64) -> bool {
        self.enter_ite(slot, port);
        let id = self.config_read_word(REG_CHIP_ID);
        let device = match id.map(|id| (id, ite_chip(id as u16))) {
            Some((_, Some(chip))) => self
                .ite_device(chip, slot)
                .filter(|d| self.ite_looks_valid(d)),
            Some((id, None)) => {
                self.note_unsupported(port, id);
                None
            }
            None => None,
        };
        let keep_config_mode = slot == 1 && device.is_some();
        if id.is_some_and(chip_answered) && !keep_config_mode {
            self.exit_ite();
        }
        self.push_device(device)
    }

    fn ite_device(&self, chip: SioChip, slot: u64) -> Option<SioDevice> {
        let base = self.logical_device_base(ITE_HWM_LDN)?;
        let enabled = self.config_read(REG_DEVICE_ENABLE)? & 1 != 0;
        if base < MIN_PLAUSIBLE_BASE || base & ITE_BASE_ALIGNMENT_MASK != 0 || !enabled {
            return None;
        }
        self.find_bars().then_some(SioDevice {
            chip,
            slot,
            base: base as u16,
            temp_channels: Vec::new(),
        })
    }

    /// The ITE hardware monitor carries a vendor ID and a "configured" bit; refuse ports that don't.
    fn ite_looks_valid(&self, d: &SioDevice) -> bool {
        let vendor = self.ite_read(d, ITE_VENDOR_ID_REG);
        let config = self.ite_read(d, ITE_CONFIG_REG);
        let relaxed = matches!(d.chip.name, "IT8655E" | "IT8665E");
        vendor.is_some_and(|v| ITE_VENDOR_IDS.contains(&v))
            && config.is_some_and(|c| relaxed || c & ITE_CONFIG_REQUIRED_BIT != 0)
    }

    // ----- polling -----

    /// LpcIO holds one allow-list; with two chips, re-detect the ports of the one that is not active.
    fn activate(&mut self, slot: u64, family: SioFamily) -> bool {
        if self.active_slot == Some(slot) {
            return true;
        }
        let port = SLOT_PORTS[slot as usize];
        // Whatever happens next, LpcIO no longer holds the previous slot's allow-list.
        self.active_slot = None;
        if !self.select_slot(slot) {
            return false;
        }
        self.bank.set(None);
        let ok = match family {
            SioFamily::Nuvoton => {
                self.enter_nuvoton(port);
                let ok = self.find_bars();
                self.exit_nuvoton(port);
                ok
            }
            SioFamily::Ite => {
                self.enter_ite(slot, port);
                let ok = self.find_bars();
                if slot == 0 {
                    self.exit_ite();
                }
                ok
            }
        };
        // Only a slot whose ports were found counts as active; otherwise the next poll retries.
        if ok {
            self.active_slot = Some(slot);
        }
        ok
    }

    /// Reads the detected chips. An error when the bus lock is not available this tick or no chip
    /// answers (the caller keeps its previous values for a while). A chip on another slot than the first is read every
    /// `SECONDARY_CHIP_EVERY_POLLS` polls and its last values reused in between.
    pub(crate) fn read(&mut self) -> Result<SuperIoReading, PawnErr> {
        let _bus = NamedMutexGuard::isa_bus()?;
        self.bank.set(None);
        let poll = self.polls;
        self.polls = self.polls.wrapping_add(1);
        let primary_slot = self.devices.first().map(|d| d.slot);

        for i in 0..self.devices.len() {
            let (slot, family) = (self.devices[i].slot, self.devices[i].chip.family);
            let secondary = Some(slot) != primary_slot;
            if secondary && !poll.is_multiple_of(SECONDARY_CHIP_EVERY_POLLS) {
                continue;
            }
            if !self.activate(slot, family) {
                self.last[i] = SuperIoReading::default();
                continue;
            }
            let device = &self.devices[i];
            let mut fresh = SuperIoReading::default();
            match family {
                SioFamily::Nuvoton => self.read_nuvoton(device, &mut fresh),
                SioFamily::Ite => self.read_ite(device, &mut fresh),
            }
            self.last[i] = fresh;
        }

        let mut out = SuperIoReading::default();
        for r in &self.last {
            out.temps.extend(r.temps.iter().cloned());
            out.fans.extend(r.fans.iter().cloned());
        }
        // A working chip always reports at least one temperature. After sleep the firmware can lock
        // the chip's I/O space again, and every register then reads as 0xFF.
        if out.temps.is_empty() && out.fans.is_empty() {
            return Err(PawnErr::Failed("no readings".into()));
        }
        Ok(out)
    }

    // ----- Nuvoton -----

    /// Selects `bank` unless it is already selected (two port writes saved per register).
    fn nuvoton_select_bank(&self, d: &SioDevice, bank: u64) {
        if self.bank.get() == Some(bank) {
            return;
        }
        let base = d.base as u64;
        self.port_write(base + NUVOTON_ADDR_PORT_OFFSET, NUVOTON_REG_BANK_SELECT);
        self.port_write(base + NUVOTON_DATA_PORT_OFFSET, bank);
        self.bank.set(Some(bank));
    }

    fn nuvoton_read(&self, d: &SioDevice, reg: u16) -> Option<u64> {
        let base = d.base as u64;
        let (addr, data) = (
            base + NUVOTON_ADDR_PORT_OFFSET,
            base + NUVOTON_DATA_PORT_OFFSET,
        );
        self.nuvoton_select_bank(d, (reg >> NUVOTON_BANK_SHIFT) as u64);
        self.port_write(addr, (reg & 0xFF) as u64);
        self.port_read(data)
    }

    fn nuvoton_read_word(&self, d: &SioDevice, reg: u16) -> Option<u16> {
        let hi = self.nuvoton_read(d, reg)?;
        let lo = self.nuvoton_read(d, reg + 1)?;
        Some(((hi << 8) | lo) as u16)
    }

    /// Temperature registers are left-aligned 16-bit values; single-byte ones are shifted up.
    fn nuvoton_temp_raw(&self, d: &SioDevice, reg: u16) -> Option<u16> {
        if NUVOTON_WORD_TEMP_REGS.contains(&reg) {
            self.nuvoton_read_word(d, reg)
        } else {
            self.nuvoton_read(d, reg).map(|b| (b as u16) << 8)
        }
    }

    /// Which temperature registers to read and what each measures, first channel per role that
    /// reads a plausible temperature wins (a disconnected fixed register must not shadow a live one). Run once after detection, with the bus lock held and the chip's slot active.
    fn nuvoton_resolve_channels(&self, d: &SioDevice) -> Vec<(u16, SioTempRole)> {
        let monitors = if d.chip.name == NCT6779_NAME {
            NCT6779_MONITOR_TEMPS
        } else {
            NUVOTON_MONITOR_TEMPS.len()
        };
        let candidates = NUVOTON_FIXED_TEMPS
            .iter()
            .chain(NUVOTON_MONITOR_TEMPS.iter().take(monitors));
        let mut channels: Vec<(u16, SioTempRole)> = Vec::new();
        for &(temp_reg, source_reg) in candidates {
            let source = self
                .nuvoton_read(d, source_reg)
                .map(|s| (s as u16 & NUVOTON_SOURCE_MASK) as u8);
            if let Some(role) = source.and_then(nuvoton_temp_role)
                && !channels.iter().any(|(_, r)| *r == role)
                && self
                    .nuvoton_temp_raw(d, temp_reg)
                    .and_then(nuvoton_temp_celsius)
                    .is_some()
            {
                channels.push((temp_reg, role));
            }
        }
        self.nuvoton_select_bank(d, 0);
        channels
    }

    fn read_nuvoton(&self, d: &SioDevice, out: &mut SuperIoReading) {
        // Resolution can fail if the bus misbehaved during detection; resolve on the fly then.
        let resolved;
        let channels = if d.temp_channels.is_empty() {
            resolved = self.nuvoton_resolve_channels(d);
            &resolved
        } else {
            &d.temp_channels
        };
        for &(temp_reg, role) in channels {
            if let Some(celsius) = self
                .nuvoton_temp_raw(d, temp_reg)
                .and_then(nuvoton_temp_celsius)
            {
                out.temps.push(SioTemp {
                    label: format!("{} {}", d.chip.name, role.label()),
                    role: Some(role),
                    celsius,
                });
            }
        }
        for (i, reg) in NUVOTON_FAN_REGS.iter().enumerate().take(d.chip.fans) {
            let rpm = self.nuvoton_read_word(d, *reg).and_then(nuvoton_fan_rpm);
            if let Some(rpm) = rpm {
                let is_cpu = i == d.chip.family.cpu_fan_index();
                out.fans.push(SioFan {
                    label: format!("{} fan {}", d.chip.name, i + 1),
                    is_cpu,
                    rpm,
                });
            }
        }
        // Leave the bank selector at 0 for whoever uses the chip next (ACPI methods, other tools).
        self.nuvoton_select_bank(d, 0);
    }

    // ----- ITE -----

    fn ite_read(&self, d: &SioDevice, reg: u8) -> Option<u8> {
        let base = d.base as u64;
        self.port_write(base + ITE_ADDR_PORT_OFFSET, reg as u64);
        self.port_read(base + ITE_DATA_PORT_OFFSET).map(|v| v as u8)
    }

    /// Fans 4-6 only have a 16-bit counter when the chip says so.
    fn ite_fan_enabled(&self, d: &SioDevice, index: usize, modes: u8) -> bool {
        let bit = |b: u8| modes & (1 << b) != 0;
        match index {
            3 => bit(ITE_FAN4_ENABLE_BIT),
            4 => bit(ITE_FAN5_ENABLE_BIT),
            5 if d.chip.alt_sixth_fan => self
                .ite_read(d, ITE_ALT_FAN6_ENABLE_REG)
                .is_some_and(|m| m & (1 << ITE_ALT_FAN6_ENABLE_BIT) != 0),
            5 => bit(ITE_FAN6_ENABLE_BIT),
            _ => true,
        }
    }

    fn read_ite(&self, d: &SioDevice, out: &mut SuperIoReading) {
        for i in 0..d.chip.temps {
            let celsius = self
                .ite_read(d, ITE_TEMP_BASE_REG + i as u8)
                .and_then(ite_temp_celsius);
            if let Some(celsius) = celsius {
                // Which input is CPU / system / VRM differs per board, so no role is claimed.
                out.temps.push(SioTemp {
                    label: format!("{} temp {}", d.chip.name, i + 1),
                    role: None,
                    celsius,
                });
            }
        }
        let Some(modes) = self.ite_read(d, ITE_FAN_16BIT_REG) else {
            return;
        };
        let (lows, highs) = if d.chip.alt_sixth_fan {
            (ITE_FAN_LOW_REGS_ALT, ITE_FAN_HIGH_REGS_ALT)
        } else {
            (ITE_FAN_LOW_REGS, ITE_FAN_HIGH_REGS)
        };
        for i in 0..d.chip.fans.min(lows.len()) {
            if !self.ite_fan_enabled(d, i, modes) {
                continue;
            }
            let (Some(lo), Some(hi)) = (self.ite_read(d, lows[i]), self.ite_read(d, highs[i]))
            else {
                continue;
            };
            if let Some(rpm) = ite_fan_rpm(u16::from(hi) << 8 | u16::from(lo)) {
                let is_cpu = i == d.chip.family.cpu_fan_index();
                out.fans.push(SioFan {
                    label: format!("{} fan {}", d.chip.name, i + 1),
                    is_cpu,
                    rpm,
                });
            }
        }
    }
}

/// True when the environment variable is set to a non-empty value other than "0".
fn env_flag(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Bus lock attempts (25 ms each) before the cleanup below is given up.
const DROP_LOCK_ATTEMPTS: u32 = 20;

/// An ITE chip on slot 1 is deliberately left in MB PnP configuration mode while the reader
/// lives (see `try_ite`); take it out again when the reader goes away.
impl Drop for SuperIo {
    fn drop(&mut self) {
        if self.devices.iter().any(|d| d.chip.family == SioFamily::Ite && d.slot == 1)
            // There is no next poll to make up for a busy bus, so try a few times.
            && let Some(_bus) = (0..DROP_LOCK_ATTEMPTS).find_map(|_| NamedMutexGuard::isa_bus().ok())
            && self.select_slot(1)
        {
            self.exit_ite();
        }
    }
}
