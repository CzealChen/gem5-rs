use crate::{cpu::PipelineConfig, devices::Kind, elf, machine::Sv39Config};
use serde::Deserialize;
use std::{fs, num::NonZeroU64, ops::Range, path::PathBuf};

#[cfg(test)]
mod tests;
mod tree;

const SUPERPAGE: u64 = 2 * 1024 * 1024;

fn cpu_period() -> NonZeroU64 {
    super::performance::MEMORY.cpu_period
}

fn ram_latency() -> NonZeroU64 {
    super::performance::MEMORY.ram_latency
}

fn pio_latency() -> NonZeroU64 {
    NonZeroU64::new(super::performance::MEMORY.ticks_per_second.get() / 50_000_000).unwrap()
}

#[cfg(feature = "python")]
pub(crate) fn configuration_defaults() -> serde_json::Value {
    serde_json::json!({
        "cpu_period": cpu_period(),
        "ram_latency": ram_latency(),
        "pio_latency": pio_latency(),
        "ticks_per_second": super::performance::MEMORY.ticks_per_second,
    })
}

fn pipeline() -> PipelineConfig {
    super::performance::MEMORY.pipeline
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Memory {
    Fixed {
        #[serde(default = "ram_latency")]
        latency: NonZeroU64,
    },
    #[cfg(feature = "ramulator")]
    Ramulator {
        preset: crate::memory::ramulator::RamulatorPreset,
    },
    NativeDram {
        #[serde(default)]
        controller: Option<crate::memory::dram::ControllerSettings>,
    },
}

impl Default for Memory {
    fn default() -> Self {
        Self::Fixed {
            latency: ram_latency(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    firmware: PathBuf,
    dtb: PathBuf,
    disk: Option<PathBuf>,
    payload: Payload,
    #[serde(default = "cpu_period")]
    cpu_period: NonZeroU64,
    #[serde(default)]
    memory: Memory,
    #[serde(default = "pio_latency")]
    pio_latency: NonZeroU64,
    events: NonZeroU64,
    ticks: NonZeroU64,
    instructions: NonZeroU64,
    #[serde(default)]
    rx: Vec<u8>,
    #[serde(default)]
    rx_after_tx: Vec<u8>,
    #[serde(default = "pipeline")]
    pipeline: PipelineConfig,
    #[serde(default)]
    sv39: Sv39Config,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Payload {
    Linux {
        image: PathBuf,
        initramfs: Option<PathBuf>,
    },
    SupervisorElf(PathBuf),
}

pub(super) struct Dma {
    pub registers: Range<u64>,
    pub shared: Range<u64>,
    pub interrupt: u32,
}

pub(super) struct BlockDevice {
    pub registers: Range<u64>,
    pub interrupt: u32,
}

pub(super) struct Platform {
    pub block: Option<BlockDevice>,
    pub dma: Option<Dma>,
    pub ram: Range<u64>,
    pub reserved: Vec<Range<u64>>,
    pub devices: [(Kind, Range<u64>); 4],
    pub timer_period: NonZeroU64,
    pub uart_hz: NonZeroU64,
    pub uart_source: u32,
    pub plic_sources: u32,
    pub hart: u64,
}

pub(super) struct Boot {
    pub platform: Platform,
    pub disk: Option<std::sync::Arc<[u8]>>,
    pub dtb: u64,
    pub payload_entry: u64,
    pub rx: Vec<u8>,
    pub rx_after_tx: Vec<u8>,
    pub cpu_period: NonZeroU64,
    pub memory: Memory,
    pub pio_latency: NonZeroU64,
    pub instructions: NonZeroU64,
    pub archive: Option<Range<u64>>,
}

fn linux(
    image: Vec<u8>,
    archive: Option<&[u8]>,
    ram: u64,
) -> Result<(elf::Segment, Option<Range<u64>>), String> {
    if image.len() < 64 || &image[48..56] != b"RISCV\0\0\0" || &image[56..60] != b"RSC\x05" {
        return Err("invalid RV64 Linux Image header".into());
    }
    let field = |start| u64::from_le_bytes(image[start..start + 8].try_into().unwrap());
    let offset = field(8);
    let size = field(16);
    if offset != SUPERPAGE || field(24) & 1 != 0 || size < image.len() as u64 {
        return Err("unsupported Linux Image offset, byte order or memory footprint".into());
    }
    let address = ram.checked_add(offset).ok_or("Linux placement overflow")?;
    let zero_fill = size - image.len() as u64;
    let archive = archive
        .map(|archive| -> Result<_, String> {
            if !archive.starts_with(b"070701") {
                return Err("initramfs must be an uncompressed newc archive".into());
            }
            let index = memchr::memmem::find(&image, archive)
                .ok_or("initramfs missing from Linux Image")?;
            let start = address
                .checked_add(index as u64)
                .ok_or("initramfs address overflow")?;
            let end = start
                .checked_add(archive.len() as u64)
                .ok_or("initramfs end overflow")?;
            Ok(start..end)
        })
        .transpose()?;
    Ok((
        elf::Segment {
            address,
            data: image,
            zero_fill,
        },
        archive,
    ))
}

fn check_ranges(
    ram: &Range<u64>,
    ranges: &[Range<u64>],
    reserved: &[Range<u64>],
) -> Result<(), String> {
    let mut ordered = ranges.to_vec();
    ordered.sort_by_key(|range| range.start);
    let mut previous = ram.start;
    for range in ordered {
        if range.is_empty()
            || range.start < previous
            || range.end > ram.end
            || reserved
                .iter()
                .any(|r| r.start < range.end && range.start < r.end)
        {
            return Err(format!(
                "invalid or overlapping footprint {range:#x?} in RAM {ram:#x?}"
            ));
        }
        previous = range.end;
    }
    Ok(())
}

impl Platform {
    pub(super) fn cached_end(&self) -> u64 {
        self.dma
            .as_ref()
            .map_or(self.ram.end, |dma| dma.shared.start)
    }
}

impl Config {
    fn load(self) -> Result<(Boot, elf::Image), String> {
        let read = |path: &PathBuf| fs::read(path).map_err(|e| format!("{}: {e}", path.display()));
        let dtb = read(&self.dtb)?;
        let platform = Platform::parse(&dtb)?;
        let ram = &platform.ram;
        let dtb_addr = platform
            .cached_end()
            .checked_sub(dtb.len() as u64)
            .ok_or("DTB exceeds RAM")?
            & !(SUPERPAGE - 1);
        let payload_entry = ram
            .start
            .checked_add(SUPERPAGE)
            .ok_or("FW_JUMP address overflow")?;
        let firmware = read(&self.firmware)?;
        if firmware.len() < 4
            || firmware.len() as u64 > SUPERPAGE
            || !ram.start.is_multiple_of(SUPERPAGE)
        {
            return Err("FW_JUMP binary must fit the aligned firmware reservation".into());
        }
        let (mut segments, archive) = match self.payload {
            Payload::Linux { image, initramfs } => {
                if initramfs.is_none() && self.disk.is_none() {
                    return Err("Linux requires an initramfs or a disk image".into());
                }
                let archive = initramfs.as_ref().map(read).transpose()?;
                let (segment, range) = linux(read(&image)?, archive.as_deref(), ram.start)?;
                (vec![segment], range)
            }
            Payload::SupervisorElf(path) => {
                let image = elf::load_without_stack(&read(&path)?, ram.clone())
                    .map_err(|e| e.to_string())?;
                if image.entry != payload_entry {
                    return Err(format!(
                        "supervisor ELF must enter at FW_JUMP destination {payload_entry:#x}"
                    ));
                }
                (image.segments, None)
            }
        };
        let mut ranges = vec![ram.start..payload_entry, dtb_addr..platform.cached_end()];
        for segment in &segments {
            let end = segment
                .address
                .checked_add(segment.data.len() as u64)
                .and_then(|end| end.checked_add(segment.zero_fill))
                .ok_or("payload footprint overflow")?;
            ranges.push(segment.address..end);
        }
        check_ranges(ram, &ranges, &platform.reserved)?;
        segments.extend([
            elf::Segment {
                address: ram.start,
                data: firmware,
                zero_fill: 0,
            },
            elf::Segment {
                address: dtb_addr,
                data: dtb,
                zero_fill: 0,
            },
        ]);
        let image = elf::Image {
            entry: ram.start,
            stack: 0..0,
            segments,
        };
        Ok((
            Boot {
                disk: self.disk.as_ref().map(read).transpose()?.map(Into::into),
                platform,
                payload_entry,
                dtb: dtb_addr,
                rx: self.rx,
                rx_after_tx: self.rx_after_tx,
                cpu_period: self.cpu_period,
                memory: self.memory,
                pio_latency: self.pio_latency,
                instructions: self.instructions,
                archive,
            },
            image,
        ))
    }
}

pub struct Serial {
    pub rx: std::sync::mpsc::Receiver<u8>,
    pub tx: Box<dyn std::io::Write>,
}

pub(super) struct Execution<'a> {
    pub boot: &'a Boot,
    pub serial: Option<Serial>,
}

fn assemble(
    boot: Boot,
    image: elf::Image,
    pipeline: PipelineConfig,
    sv39: Sv39Config,
) -> Result<super::Configuration, super::ConfigError> {
    use sha2::{Digest, Sha256};
    if boot.disk.is_some() != boot.platform.block.is_some() {
        return Err("P6 disk image and virtio,mmio device must be configured together".into());
    }
    let graph = super::Graph::p6(&boot, pipeline, sv39);
    let mut digest = Sha256::new();
    if let Some(disk) = &boot.disk {
        crate::devices::virtio::Block::new(crate::devices::virtio::CowImage::new(disk.clone()))
            .map_err(|e| super::ConfigError::from(e.to_string()))?;
        digest.update(Sha256::digest(disk));
    }
    digest.update(boot.instructions.get().to_le_bytes());
    digest.update(boot.pio_latency.get().to_le_bytes());
    digest.update(Sha256::digest(&boot.rx));
    digest.update(Sha256::digest(&boot.rx_after_tx));
    if let Some(archive) = &boot.archive {
        digest.update(archive.start.to_le_bytes());
        digest.update(archive.end.to_le_bytes());
    }
    for segment in &image.segments {
        digest.update(segment.address.to_le_bytes());
        digest.update(segment.zero_fill.to_le_bytes());
        digest.update(Sha256::digest(&segment.data));
    }
    let plan = graph.plan_with_image(Some(image))?;
    let snapshot = graph.snapshot(&plan)?;
    digest.update(graph.identity(&snapshot));
    Ok(super::Configuration {
        boot: Some(boot.into()),
        plan: plan.into(),
        snapshot,
        identity: digest.finalize().into(),
    })
}

pub fn configure(
    json: &str,
) -> Result<
    (super::Configuration, crate::memory::RunLimits),
    Box<dyn std::error::Error + Send + Sync>,
> {
    let config: Config = serde_json::from_str(json)?;
    let limits = crate::memory::RunLimits {
        events: config.events.get(),
        ticks: config.ticks.get(),
    };
    let (pipeline, sv39) = (config.pipeline, config.sv39);
    let (boot, image) = config.load()?;
    Ok((assemble(boot, image, pipeline, sv39)?, limits))
}

pub fn run(
    json: &str,
    serial: Option<Serial>,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let (machine, limits) = configure(json)?;
    let snapshot: serde_json::Value = serde_json::from_str(machine.snapshot())?;
    let encoded = super::run::run(
        &machine.plan,
        limits.events,
        limits.ticks,
        false,
        super::DEFAULT_DRAIN_EVENTS,
        Some(Execution {
            boot: machine.boot.as_deref().unwrap(),
            serial,
        }),
    )?;
    let mut report: serde_json::Value = serde_json::from_str(&encoded)?;
    report["configuration"] = snapshot;
    report["ticks_per_second"] = super::performance::MEMORY.ticks_per_second.get().into();
    Ok(serde_json::to_string(&report)?)
}
