//! Lightweight host hardware probe and the adaptive OCR budget.
//!
//! Nothing here starts a child process: no PowerShell, WMI or vendor tool is
//! invoked. Every probe is best-effort and returns an empty result on failure,
//! so a locked-down or unusual machine still gets a usable CPU budget.

use std::path::{Path, PathBuf};
use std::time::Duration;

const MIB: u64 = 1024 * 1024;

/// Highest detection budget a host may request. Matches the protocol cap.
pub const MAX_DET_PIXELS: u64 = 4 * 1024 * 1024;
/// Lowest detection budget the worker accepts.
pub const MIN_DET_PIXELS: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareTier {
    Low,
    Standard,
    Accelerated,
}

impl HardwareTier {
    pub fn as_str(self) -> &'static str {
        match self {
            HardwareTier::Low => "low",
            HardwareTier::Standard => "standard",
            HardwareTier::Accelerated => "accelerated",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "low" => Some(HardwareTier::Low),
            "standard" | "normal" => Some(HardwareTier::Standard),
            "accelerated" | "high" => Some(HardwareTier::Accelerated),
            _ => None,
        }
    }
}

/// The execution provider preference, mirroring the worker's `--backend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendPreference {
    #[default]
    Auto,
    Cpu,
    Cuda,
    DirectMl,
    OpenVino,
    Npu,
}

impl BackendPreference {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendPreference::Auto => "auto",
            BackendPreference::Cpu => "cpu",
            BackendPreference::Cuda => "cuda",
            BackendPreference::DirectMl => "directml",
            BackendPreference::OpenVino => "openvino",
            BackendPreference::Npu => "npu",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(BackendPreference::Auto),
            "cpu" => Some(BackendPreference::Cpu),
            "cuda" | "nvidia" => Some(BackendPreference::Cuda),
            "directml" | "dml" => Some(BackendPreference::DirectMl),
            "openvino" => Some(BackendPreference::OpenVino),
            "npu" => Some(BackendPreference::Npu),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInfo {
    pub name: String,
    pub vendor: GpuVendor,
    /// Dedicated video memory when the driver reports it.
    pub vram_mib: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NpuVendor {
    Intel,
    Amd,
    Qualcomm,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpuInfo {
    pub name: String,
    pub vendor: NpuVendor,
}

impl NpuInfo {
    /// Classifies a device description. Returns `None` when the text does not
    /// describe a neural accelerator, so a generic PCI scan cannot invent one.
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        let lowered = name.to_ascii_lowercase();
        let mentions = |needle: &str| lowered.contains(needle);
        let vendor = if mentions("ai boost") || (mentions("intel") && mentions("npu")) {
            NpuVendor::Intel
        } else if mentions("amd ipu") || mentions(" ipu") || mentions("ryzen ai") {
            NpuVendor::Amd
        } else if mentions("hexagon") || (mentions("qualcomm") && mentions("npu")) {
            NpuVendor::Qualcomm
        } else if mentions("npu") || mentions("neural") || mentions("vpu") {
            NpuVendor::Other
        } else {
            return None;
        };
        Some(Self {
            name: name.trim().to_owned(),
            vendor,
        })
    }
}

/// Which accelerated execution providers are plausible on this host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EpAvailability {
    pub cuda: bool,
    pub directml: bool,
    pub openvino: bool,
    pub qnn: bool,
}

impl EpAvailability {
    pub fn any(self) -> bool {
        self.cuda || self.directml || self.openvino || self.qnn
    }
}

/// Everything the budget classifier may look at.
#[derive(Debug, Clone)]
pub struct HardwareProbe {
    pub logical_cores: usize,
    /// `0` when the platform could not report it.
    pub total_ram_mib: u64,
    /// `0` when the platform could not report it.
    pub available_ram_mib: u64,
    pub gpus: Vec<GpuInfo>,
    pub npus: Vec<NpuInfo>,
    pub eps: EpAvailability,
}

impl HardwareProbe {
    pub fn new(logical_cores: usize, total_ram_mib: u64, available_ram_mib: u64) -> Self {
        Self {
            logical_cores,
            total_ram_mib,
            available_ram_mib,
            gpus: Vec::new(),
            npus: Vec::new(),
            eps: EpAvailability::default(),
        }
    }

    pub fn with_gpu(mut self, gpu: GpuInfo) -> Self {
        self.gpus.push(gpu);
        self
    }

    pub fn with_npu(mut self, npu: NpuInfo) -> Self {
        self.npus.push(npu);
        self
    }

    pub fn with_eps(mut self, eps: EpAvailability) -> Self {
        self.eps = eps;
        self
    }
}

/// Concurrency and size limits derived from the host, before any environment
/// override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveBudget {
    pub tier: HardwareTier,
    pub threads: usize,
    pub rec_batch_size: usize,
    pub det_max_pixels: u64,
    pub idle_timeout: Duration,
    pub request_timeout: Duration,
    /// Reserved for the PDF stages.
    pub pdf_dpi: u32,
    pub pdf_batch_pages: usize,
}

/// Classifies a machine into the three tiers.
///
/// A missing RAM reading (`0`) is treated as unknown instead of small, so a
/// platform that cannot report memory is not forced into the low tier.
pub fn classify_hardware(probe: &HardwareProbe) -> AdaptiveBudget {
    let accelerated = probe.eps.any();
    let high_spec = probe.logical_cores >= 16 && probe.total_ram_mib >= 24 * 1024;
    let tier = if accelerated || high_spec {
        HardwareTier::Accelerated
    } else if probe.logical_cores <= 4
        || (probe.total_ram_mib > 0 && probe.total_ram_mib <= 8192)
        || (probe.available_ram_mib > 0 && probe.available_ram_mib < 2048)
    {
        HardwareTier::Low
    } else {
        HardwareTier::Standard
    };
    budget_for_tier(probe, tier)
}

/// The fixed budget of one tier. Exposed so an explicit `DC_OCR_TIER` can
/// recompute the same numbers without re-running detection.
pub fn budget_for_tier(probe: &HardwareProbe, tier: HardwareTier) -> AdaptiveBudget {
    match tier {
        HardwareTier::Low => AdaptiveBudget {
            tier,
            threads: if probe.logical_cores >= 4 && probe.available_ram_mib >= 3072 {
                2
            } else {
                1
            },
            rec_batch_size: 1,
            det_max_pixels: 2_621_440,
            idle_timeout: Duration::from_secs(60),
            request_timeout: Duration::from_secs(15),
            pdf_dpi: 120,
            pdf_batch_pages: 3,
        },
        HardwareTier::Standard => AdaptiveBudget {
            tier,
            threads: (probe.logical_cores / 2).clamp(2, 4),
            rec_batch_size: 2,
            det_max_pixels: MAX_DET_PIXELS,
            idle_timeout: Duration::from_secs(120),
            request_timeout: Duration::from_secs(8),
            pdf_dpi: 150,
            pdf_batch_pages: 5,
        },
        HardwareTier::Accelerated => AdaptiveBudget {
            tier,
            // Four threads are plenty beside a GPU/NPU; never fewer than two
            // on a genuinely small machine that still has an accelerator.
            threads: probe.logical_cores.clamp(2, 4),
            rec_batch_size: 4,
            det_max_pixels: MAX_DET_PIXELS,
            idle_timeout: Duration::from_secs(120),
            request_timeout: Duration::from_secs(8),
            pdf_dpi: 150,
            pdf_batch_pages: 8,
        },
    }
}

/// Detects the current machine. `runtime_dir` is where the worker and ONNX
/// Runtime live; it is scanned for co-located provider libraries.
pub fn probe() -> HardwareProbe {
    probe_with_runtime_dir(None)
}

pub fn probe_with_runtime_dir(runtime_dir: Option<&Path>) -> HardwareProbe {
    let logical_cores = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    let (total_ram_mib, available_ram_mib) = memory();
    let gpus = platform::gpus();
    let npus = platform::npus();
    let eps = ep_availability(runtime_dir, &gpus, &npus);
    HardwareProbe {
        logical_cores,
        total_ram_mib,
        available_ram_mib,
        gpus,
        npus,
        eps,
    }
}

fn ep_availability(
    runtime_dir: Option<&Path>,
    gpus: &[GpuInfo],
    npus: &[NpuInfo],
) -> EpAvailability {
    EpAvailability {
        cuda: provider_library(runtime_dir, "cuda")
            && gpus.iter().any(|gpu| gpu.vendor == GpuVendor::Nvidia),
        directml: cfg!(windows)
            && directml_library(runtime_dir)
            && (!gpus.is_empty() || !npus.is_empty()),
        openvino: provider_library(runtime_dir, "openvino")
            && (gpus.iter().any(|gpu| gpu.vendor == GpuVendor::Intel)
                || npus
                    .iter()
                    .any(|npu| matches!(npu.vendor, NpuVendor::Intel | NpuVendor::Other))),
        qnn: provider_library(runtime_dir, "qnn")
            && npus.iter().any(|npu| npu.vendor == NpuVendor::Qualcomm),
    }
}

fn provider_library(directory: Option<&Path>, provider: &str) -> bool {
    let Some(directory) = directory else {
        return false;
    };
    ["dll", "so", "dylib"].iter().any(|extension| {
        let name = if cfg!(windows) {
            format!("onnxruntime_providers_{provider}.{extension}")
        } else {
            format!("libonnxruntime_providers_{provider}.{extension}")
        };
        directory.join(name).is_file()
    })
}

fn directml_library(directory: Option<&Path>) -> bool {
    let beside_runtime =
        directory.is_some_and(|directory| directory.join("DirectML.dll").is_file());
    if beside_runtime {
        return true;
    }
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .map(|root| root.join("System32").join("DirectML.dll").is_file())
        .unwrap_or(false)
}

#[cfg(windows)]
fn memory() -> (u64, u64) {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_err() {
        return (0, 0);
    }
    (status.ullTotalPhys / MIB, status.ullAvailPhys / MIB)
}

#[cfg(target_os = "linux")]
fn memory() -> (u64, u64) {
    let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    let read = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|rest| rest.trim().split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .map(|kib| kib * 1024 / MIB)
    };
    (
        read("MemTotal:").unwrap_or(0),
        read("MemAvailable:").unwrap_or(0),
    )
}

#[cfg(target_os = "macos")]
fn memory() -> (u64, u64) {
    use std::ffi::c_void;
    extern "C" {
        fn sysctlbyname(
            name: *const std::os::raw::c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> std::os::raw::c_int;
    }
    let name = std::ffi::CString::new("hw.memsize").expect("static name");
    let mut total: u64 = 0;
    let mut length = std::mem::size_of::<u64>();
    let status = unsafe {
        sysctlbyname(
            name.as_ptr(),
            (&mut total) as *mut u64 as *mut c_void,
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return (0, 0);
    }
    // Free-page accounting is not exposed through a single sysctl; report the
    // total so the low-memory clause stays unknown rather than false.
    (total / MIB, total / MIB)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn memory() -> (u64, u64) {
    (0, 0)
}

#[cfg(windows)]
mod platform {
    use super::{GpuInfo, GpuVendor, NpuInfo, MIB};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ, REG_BINARY, REG_DWORD, REG_QWORD, REG_SZ, REG_VALUE_TYPE,
    };

    const DISPLAY_CLASS: &str =
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    const ACCELERATOR_CLASS: &str =
        r"SYSTEM\CurrentControlSet\Control\Class\{f01a9d53-3ff6-48d2-9f97-c8a7004be10c}";
    const PCI_ENUM: &str = r"SYSTEM\CurrentControlSet\Enum\PCI";

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn open(path: &str) -> Option<Key> {
        let name = wide(path);
        let mut key = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(name.as_ptr()),
                0,
                KEY_READ,
                &mut key,
            )
        };
        (status == ERROR_SUCCESS).then_some(Key(key))
    }

    fn subkeys(key: &Key, limit: usize) -> Vec<String> {
        let mut names = Vec::new();
        for index in 0..limit as u32 {
            let mut buffer = [0u16; 256];
            let mut length = buffer.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(
                    key.0,
                    index,
                    PWSTR(buffer.as_mut_ptr()),
                    &mut length,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            };
            if status == ERROR_NO_MORE_ITEMS || status != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(
                &buffer[..(length as usize).min(buffer.len())],
            ));
        }
        names
    }

    enum Value {
        Text(String),
        Number(u64),
        Bytes(Vec<u8>),
    }

    fn value(key: &Key, name: &str) -> Option<Value> {
        let name = wide(name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut size),
            )
        };
        if status != ERROR_SUCCESS || size == 0 || size > 64 * 1024 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        let mut read = size;
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut kind),
                Some(data.as_mut_ptr()),
                Some(&mut read),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        data.truncate(read as usize);
        match kind {
            REG_SZ => {
                let units: Vec<u16> = data
                    .chunks_exact(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                let text = String::from_utf16_lossy(&units);
                let text = text.trim_end_matches('\0').trim().to_owned();
                (!text.is_empty()).then_some(Value::Text(text))
            }
            REG_DWORD if data.len() >= 4 => Some(Value::Number(u32::from_le_bytes(
                data[..4].try_into().ok()?,
            ) as u64)),
            REG_QWORD if data.len() >= 8 => Some(Value::Number(u64::from_le_bytes(
                data[..8].try_into().ok()?,
            ))),
            REG_BINARY => Some(Value::Bytes(data)),
            _ => None,
        }
    }

    fn text(key: &Key, name: &str) -> Option<String> {
        match value(key, name)? {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    fn number(key: &Key, name: &str) -> Option<u64> {
        match value(key, name)? {
            Value::Number(number) => Some(number),
            // A few drivers store the 64-bit VRAM as raw bytes.
            Value::Bytes(bytes) if bytes.len() >= 8 => {
                Some(u64::from_le_bytes(bytes[..8].try_into().ok()?))
            }
            Value::Bytes(bytes) if bytes.len() >= 4 => {
                Some(u32::from_le_bytes(bytes[..4].try_into().ok()?) as u64)
            }
            Value::Text(text) => text.trim().parse().ok(),
            _ => None,
        }
    }

    fn is_software_renderer(name: &str) -> bool {
        let lowered = name.to_ascii_lowercase();
        [
            "microsoft basic",
            "remote display",
            "render only",
            "indirect display",
            "idd ",
            "virtual",
        ]
        .iter()
        .any(|marker| lowered.contains(marker))
    }

    fn gpu_vendor(from_provider: &str, name: &str) -> GpuVendor {
        let provider = from_provider.to_ascii_lowercase();
        let name = name.to_ascii_lowercase();
        if provider.contains("nvidia") || name.contains("nvidia") || name.contains("geforce") {
            GpuVendor::Nvidia
        } else if provider.contains("advanced micro devices")
            || provider.contains("amd")
            || name.contains("radeon")
        {
            GpuVendor::Amd
        } else if provider.contains("intel") || name.contains("intel") {
            GpuVendor::Intel
        } else {
            GpuVendor::Other
        }
    }

    pub(super) fn gpus() -> Vec<GpuInfo> {
        let Some(class) = open(DISPLAY_CLASS) else {
            return Vec::new();
        };
        let mut gpus = Vec::new();
        for name in subkeys(&class, 64) {
            let Some(key) = open(&format!(r"{DISPLAY_CLASS}\{name}")) else {
                continue;
            };
            let Some(description) = text(&key, "DriverDesc") else {
                continue;
            };
            if is_software_renderer(&description) {
                continue;
            }
            let provider = text(&key, "ProviderName").unwrap_or_default();
            let vram = number(&key, "HardwareInformation.qwMemorySize")
                .or_else(|| number(&key, "HardwareInformation.MemorySize"))
                .filter(|bytes| *bytes >= MIB)
                .map(|bytes| bytes / MIB);
            gpus.push(GpuInfo {
                name: description.clone(),
                vendor: gpu_vendor(&provider, &description),
                vram_mib: vram,
            });
        }
        gpus.sort_by(|left, right| {
            right
                .vram_mib
                .cmp(&left.vram_mib)
                .then_with(|| left.name.cmp(&right.name))
        });
        gpus
    }

    pub(super) fn npus() -> Vec<NpuInfo> {
        if let Some(class) = open(ACCELERATOR_CLASS) {
            for name in subkeys(&class, 32) {
                let Some(key) = open(&format!(r"{ACCELERATOR_CLASS}\{name}")) else {
                    continue;
                };
                if let Some(npu) =
                    text(&key, "DriverDesc").and_then(|desc| NpuInfo::from_name(&desc))
                {
                    return vec![npu];
                }
            }
        }
        // Older drivers that do not register the compute-accelerator class
        // still expose a friendly name in the PCI tree.
        let Some(pci) = open(PCI_ENUM) else {
            return Vec::new();
        };
        for device in subkeys(&pci, 256) {
            let Some(device_key) = open(&format!(r"{PCI_ENUM}\{device}")) else {
                continue;
            };
            for instance in subkeys(&device_key, 8) {
                let Some(key) = open(&format!(r"{PCI_ENUM}\{device}\{instance}")) else {
                    continue;
                };
                for value_name in ["FriendlyName", "DeviceDesc"] {
                    if let Some(npu) =
                        text(&key, value_name).and_then(|desc| NpuInfo::from_name(&desc))
                    {
                        return vec![npu];
                    }
                }
            }
        }
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{GpuInfo, GpuVendor, NpuInfo, MIB};

    pub(super) fn gpus() -> Vec<GpuInfo> {
        let mut gpus = Vec::new();
        let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
            return gpus;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("card") || name.contains('-') {
                continue;
            }
            let device = entry.path().join("device");
            let vendor = match std::fs::read_to_string(device.join("vendor"))
                .ok()
                .map(|value| value.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("0x10de") => GpuVendor::Nvidia,
                Some("0x1002") => GpuVendor::Amd,
                Some("0x8086") => GpuVendor::Intel,
                _ => GpuVendor::Other,
            };
            let vram = std::fs::read_to_string(device.join("mem_info_vram_total"))
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(|bytes| bytes / MIB);
            gpus.push(GpuInfo {
                name,
                vendor,
                vram_mib: vram,
            });
        }
        gpus
    }

    pub(super) fn npus() -> Vec<NpuInfo> {
        let mut npus = Vec::new();
        let Ok(entries) = std::fs::read_dir("/sys/class/accel") else {
            return npus;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let driver = std::fs::read_to_string(entry.path().join("device/uevent"))
                .ok()
                .and_then(|text| {
                    text.lines()
                        .find_map(|line| line.strip_prefix("DRIVER=").map(str::to_owned))
                });
            if let Some(npu) = NpuInfo::from_name(driver.as_deref().unwrap_or(&name)) {
                npus.push(npu);
            }
        }
        npus
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use super::{GpuInfo, NpuInfo};

    pub(super) fn gpus() -> Vec<GpuInfo> {
        Vec::new()
    }

    pub(super) fn npus() -> Vec<NpuInfo> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nvidia() -> GpuInfo {
        GpuInfo {
            name: "NVIDIA GeForce RTX 4070".into(),
            vendor: GpuVendor::Nvidia,
            vram_mib: Some(12282),
        }
    }

    fn intel_npu() -> NpuInfo {
        NpuInfo {
            name: "Intel(R) AI Boost".into(),
            vendor: NpuVendor::Intel,
        }
    }

    #[test]
    fn a_two_core_four_gigabyte_machine_gets_the_low_tier() {
        let budget = classify_hardware(&HardwareProbe::new(2, 4096, 1500));
        assert_eq!(budget.tier, HardwareTier::Low);
        assert_eq!(budget.threads, 1);
        assert_eq!(budget.rec_batch_size, 1);
        assert_eq!(budget.det_max_pixels, 2_621_440);
        assert_eq!(budget.idle_timeout, Duration::from_secs(60));
        assert_eq!(budget.request_timeout, Duration::from_secs(15));
        assert_eq!(budget.pdf_dpi, 120);
        assert_eq!(budget.pdf_batch_pages, 3);
    }

    #[test]
    fn a_four_core_eight_gigabyte_machine_with_headroom_gets_two_threads() {
        let budget = classify_hardware(&HardwareProbe::new(4, 8192, 4096));
        assert_eq!(budget.tier, HardwareTier::Low);
        assert_eq!(budget.threads, 2);
    }

    #[test]
    fn low_available_memory_forces_the_low_tier_even_with_many_cores() {
        let budget = classify_hardware(&HardwareProbe::new(12, 32768, 1024));
        assert_eq!(budget.tier, HardwareTier::Low);
        assert_eq!(budget.threads, 1);
        // An unknown (0) available reading must not be read as "low memory".
        let unknown = classify_hardware(&HardwareProbe::new(8, 16384, 0));
        assert_eq!(unknown.tier, HardwareTier::Standard);
    }

    #[test]
    fn a_six_core_sixteen_gigabyte_machine_gets_the_standard_tier() {
        let budget = classify_hardware(&HardwareProbe::new(6, 16384, 8192));
        assert_eq!(budget.tier, HardwareTier::Standard);
        assert_eq!(budget.threads, 3);
        assert_eq!(budget.rec_batch_size, 2);
        assert_eq!(budget.det_max_pixels, MAX_DET_PIXELS);
        assert_eq!(budget.idle_timeout, Duration::from_secs(120));
        assert_eq!(budget.request_timeout, Duration::from_secs(8));
        assert_eq!(budget.pdf_dpi, 150);
        assert_eq!(budget.pdf_batch_pages, 5);
    }

    #[test]
    fn a_twenty_four_core_thirty_two_gigabyte_machine_is_accelerated() {
        let probe = HardwareProbe::new(24, 32768, 20000);
        assert!(!probe.eps.any());
        let budget = classify_hardware(&probe);
        assert_eq!(budget.tier, HardwareTier::Accelerated);
        assert_eq!(budget.threads, 4);
        assert_eq!(budget.rec_batch_size, 4);
        assert_eq!(budget.pdf_batch_pages, 8);
    }

    #[test]
    fn a_detected_accelerator_promotes_a_small_machine() {
        let nvidia = HardwareProbe::new(2, 8192, 3000)
            .with_gpu(nvidia())
            .with_eps(EpAvailability {
                cuda: true,
                ..EpAvailability::default()
            });
        let budget = classify_hardware(&nvidia);
        assert_eq!(budget.tier, HardwareTier::Accelerated);
        // Two cores with an accelerator keep the documented floor of two.
        assert_eq!(budget.threads, 2);
        assert_eq!(budget.rec_batch_size, 4);

        let npu = HardwareProbe::new(4, 8192, 4096)
            .with_npu(intel_npu())
            .with_eps(EpAvailability {
                openvino: true,
                ..EpAvailability::default()
            });
        assert_eq!(classify_hardware(&npu).tier, HardwareTier::Accelerated);
    }

    #[test]
    fn forced_tiers_reuse_the_same_numbers() {
        let probe = HardwareProbe::new(24, 32768, 20000);
        assert_eq!(budget_for_tier(&probe, HardwareTier::Low).rec_batch_size, 1);
        assert_eq!(budget_for_tier(&probe, HardwareTier::Standard).threads, 4);
        assert_eq!(
            budget_for_tier(&probe, HardwareTier::Low).tier.as_str(),
            "low"
        );
    }

    #[test]
    fn backend_and_tier_names_round_trip() {
        for backend in [
            BackendPreference::Auto,
            BackendPreference::Cpu,
            BackendPreference::Cuda,
            BackendPreference::DirectMl,
            BackendPreference::OpenVino,
            BackendPreference::Npu,
        ] {
            assert_eq!(
                BackendPreference::parse(backend.as_str()),
                Some(backend),
                "{}",
                backend.as_str()
            );
        }
        assert_eq!(
            BackendPreference::parse(" nvidia "),
            Some(BackendPreference::Cuda)
        );
        assert_eq!(BackendPreference::parse("tensorrt"), None);
        for tier in [
            HardwareTier::Low,
            HardwareTier::Standard,
            HardwareTier::Accelerated,
        ] {
            assert_eq!(HardwareTier::parse(tier.as_str()), Some(tier));
        }
        assert_eq!(HardwareTier::parse("massive"), None);
    }

    #[test]
    fn a_device_description_is_only_an_npu_when_it_says_so() {
        assert_eq!(
            NpuInfo::from_name("Intel(R) AI Boost").unwrap().vendor,
            NpuVendor::Intel
        );
        assert_eq!(
            NpuInfo::from_name("AMD IPU Device").unwrap().vendor,
            NpuVendor::Amd
        );
        assert_eq!(
            NpuInfo::from_name("Qualcomm Hexagon NPU").unwrap().vendor,
            NpuVendor::Qualcomm
        );
        assert!(NpuInfo::from_name("NVIDIA GeForce RTX 4070").is_none());
        assert!(NpuInfo::from_name("Intel(R) UHD Graphics").is_none());
    }

    /// Diagnostic: `cargo test -p deepseek-code-core --lib hardware::tests::report_this_machine -- --nocapture`
    #[test]
    fn report_this_machine() {
        let probe = probe();
        eprintln!(
            "ocr hardware: cores={} ram_total={} MiB ram_available={} MiB gpus={:?} npus={:?} eps={:?}",
            probe.logical_cores,
            probe.total_ram_mib,
            probe.available_ram_mib,
            probe.gpus,
            probe.npus,
            probe.eps
        );
        let budget = classify_hardware(&probe);
        eprintln!(
            "ocr budget: tier={} threads={} rec_batch={} det_pixels={} idle={:?} timeout={:?}",
            budget.tier.as_str(),
            budget.threads,
            budget.rec_batch_size,
            budget.det_max_pixels,
            budget.idle_timeout,
            budget.request_timeout
        );
        assert!(probe.logical_cores >= 1);
        assert!(budget.threads >= 1);
    }
}
