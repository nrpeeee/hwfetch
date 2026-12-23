# HWFetch

A lightweight native hardware monitor for Windows, built with Rust and [Slint](https://slint.dev). It shows live sensors on a dashboard and a detailed hardware report that you can copy or save as text.

## Download

**[Download hwfetch-setup.exe](https://github.com/nrpeeee/hwfetch/releases/latest/download/hwfetch-setup.exe)** (64-bit Windows), or see [all releases](https://github.com/nrpeeee/hwfetch/releases).

The setup can also install the [PawnIO](https://pawnio.eu) driver, which HWFetch needs for direct CPU and motherboard sensors. Reading them requires running HWFetch as administrator; without those rights, the app offers to relaunch itself. Everything else works without the driver.

## Sensors

| Source | Readings |
| --- | --- |
| PawnIO, CPU (Intel, AMD, Zhaoxin) | Temperatures; power and voltage where the CPU supports it |
| PawnIO, Super I/O (Nuvoton NCT67xx, ITE IT86xx/87xx) | Motherboard temperatures and fan speeds |
| NVML (NVIDIA) | GPU temperature, load, clock, power, fan and VRAM |
| PDH (Windows performance counters) | CPU load and per-core clocks, disk throughput, GPU load and VRAM for any vendor |
| WMI | Hardware inventory, ACPI thermal zones, battery |
| Windows storage and network APIs | Drive temperatures and usage, network traffic |
| Laptop vendors | Dell / Alienware (SMM, through PawnIO) and Acer gaming models (WMI): temperatures and fans |

Which readings appear depends on the hardware and its firmware.

Super I/O probing is skipped by default on laptops. Set `HWFETCH_FORCE_SUPERIO=1` to probe anyway, or `HWFETCH_NO_SUPERIO=1` to turn it off everywhere.

## Building from source

You need [Rust](https://rustup.rs) (stable) with the MSVC build tools.

```powershell
git clone https://github.com/nrpeeee/hwfetch.git
cd hwfetch
cargo build --release   # target\release\hwfetch.exe
cargo test --workspace
```

To build the setup program, install [Inno Setup](https://jrsoftware.org/isinfo.php) 6 or 7 and run:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
```

The script:

1. Downloads `PawnIO_setup.exe` into `installer\` if it is missing. The file is not in the repository; its version and SHA-256 are pinned to the same values as in [CI](.github/workflows/ci.yml), and a mismatch stops the build.
2. Runs `cargo build --release`.
3. Compiles `installer\HWFetch.iss` with `ISCC.exe` into `installer\Output\hwfetch-setup.exe`.

## License

[GPL-3.0](LICENSE). Bundled components are listed in [THIRD_PARTY_NOTICES.txt](installer/THIRD_PARTY_NOTICES.txt).
