mod block;
mod image;
mod mmio;
pub use mmio::BlockState;
pub(crate) use mmio::Mmio;
mod queue;
pub use image::CowImage;

use crate::{address::PhysicalAddress, memory::GuestMemory};
use queue::Queue;
use std::io::{self, Read, Seek, SeekFrom, Write};
use virtio_bindings::{virtio_config::*, virtio_ids::VIRTIO_ID_BLOCK, virtio_mmio::*};

pub(crate) const REGISTER_BYTES: u64 = VIRTIO_MMIO_CONFIG as u64 + 8;
const SECTOR: u64 = 512;
const FEATURES: u64 = 1 << VIRTIO_F_VERSION_1;
const RUNNING: u32 = VIRTIO_CONFIG_S_ACKNOWLEDGE
    | VIRTIO_CONFIG_S_DRIVER
    | VIRTIO_CONFIG_S_FEATURES_OK
    | VIRTIO_CONFIG_S_DRIVER_OK;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Transport {
    device_sel: u32,
    driver_sel: u32,
    features: u64,
    status: u32,
    interrupt: u32,
    selected: u32,
    queue: Queue,
}

impl Transport {
    fn negotiated_status(&self) -> u32 {
        let mut status =
            self.status & (RUNNING | VIRTIO_CONFIG_S_FAILED | VIRTIO_CONFIG_S_NEEDS_RESET);
        if self.features != FEATURES {
            status &= !VIRTIO_CONFIG_S_FEATURES_OK;
        }
        if status & VIRTIO_CONFIG_S_FEATURES_OK == 0 {
            status &= !VIRTIO_CONFIG_S_DRIVER_OK;
        }
        status
    }
}

pub struct Block<D> {
    disk: block::Disk<D>,
    transport: Transport,
}

fn set_word(value: &mut u64, high: bool, word: u32) {
    let shift = if high { 32 } else { 0 };
    *value = (*value & !((u32::MAX as u64) << shift)) | (u64::from(word) << shift);
}

impl<D: Read + Write + Seek> Block<D> {
    pub fn new(mut image: D) -> io::Result<Self> {
        let bytes = image.seek(SeekFrom::End(0))?;
        if bytes == 0 || !bytes.is_multiple_of(SECTOR) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected whole disk sectors",
            ));
        }
        Ok(Self {
            disk: block::Disk {
                image,
                sectors: bytes / SECTOR,
            },
            transport: Transport::default(),
        })
    }

    pub fn read(&self, offset: u32) -> u32 {
        let t = &self.transport;
        match offset {
            VIRTIO_MMIO_MAGIC_VALUE => u32::from_le_bytes(*b"virt"),
            VIRTIO_MMIO_VERSION => 2,
            VIRTIO_MMIO_DEVICE_ID => VIRTIO_ID_BLOCK,
            VIRTIO_MMIO_VENDOR_ID => 0x1af4,
            VIRTIO_MMIO_DEVICE_FEATURES if t.device_sel < 2 => {
                (FEATURES >> (32 * t.device_sel)) as u32
            }
            VIRTIO_MMIO_QUEUE_NUM_MAX if t.selected == 0 => queue::MAX,
            VIRTIO_MMIO_QUEUE_READY if t.selected == 0 => t.queue.ready.into(),
            VIRTIO_MMIO_INTERRUPT_STATUS => t.interrupt,
            VIRTIO_MMIO_STATUS => t.status,
            VIRTIO_MMIO_CONFIG => self.disk.sectors as u32,
            high if high == VIRTIO_MMIO_CONFIG + 4 => (self.disk.sectors >> 32) as u32,
            _ => 0,
        }
    }

    pub fn write(
        &mut self,
        offset: u32,
        value: u32,
        memory: &mut dyn GuestMemory,
    ) -> io::Result<()> {
        let t = &mut self.transport;
        let q = &mut t.queue;
        match offset {
            VIRTIO_MMIO_DEVICE_FEATURES_SEL => t.device_sel = value,
            VIRTIO_MMIO_DRIVER_FEATURES_SEL => t.driver_sel = value,
            VIRTIO_MMIO_DRIVER_FEATURES
                if t.driver_sel < 2 && t.status & VIRTIO_CONFIG_S_FEATURES_OK == 0 =>
            {
                set_word(&mut t.features, t.driver_sel == 1, value)
            }
            VIRTIO_MMIO_STATUS if value == 0 => *t = Transport::default(),
            VIRTIO_MMIO_STATUS => {
                t.status |= value & (RUNNING | VIRTIO_CONFIG_S_FAILED);
                t.status = t.negotiated_status();
            }
            VIRTIO_MMIO_INTERRUPT_ACK => t.interrupt &= !value,
            VIRTIO_MMIO_QUEUE_SEL => t.selected = value,
            VIRTIO_MMIO_QUEUE_NOTIFY => {
                if value == 0 && t.status == RUNNING && q.ready {
                    q.process(memory, &mut t.interrupt, |chain, memory| {
                        self.disk.execute(chain, memory)
                    })
                    .inspect_err(|_| {
                        t.status |= VIRTIO_CONFIG_S_NEEDS_RESET;
                        t.interrupt |= VIRTIO_MMIO_INT_CONFIG;
                    })?;
                }
            }
            _ if t.selected != 0 => (),
            VIRTIO_MMIO_QUEUE_READY => {
                let ready =
                    value == 1 && q.valid(|base, len| memory.contains(PhysicalAddress(base), len));
                if !ready {
                    q.reset();
                }
                q.ready = ready;
            }
            _ if q.ready => (),
            VIRTIO_MMIO_QUEUE_NUM => q.size = value,
            VIRTIO_MMIO_QUEUE_DESC_LOW | VIRTIO_MMIO_QUEUE_DESC_HIGH => {
                set_word(&mut q.desc, offset == VIRTIO_MMIO_QUEUE_DESC_HIGH, value)
            }
            VIRTIO_MMIO_QUEUE_AVAIL_LOW | VIRTIO_MMIO_QUEUE_AVAIL_HIGH => {
                set_word(&mut q.avail, offset == VIRTIO_MMIO_QUEUE_AVAIL_HIGH, value)
            }
            VIRTIO_MMIO_QUEUE_USED_LOW | VIRTIO_MMIO_QUEUE_USED_HIGH => {
                set_word(&mut q.used, offset == VIRTIO_MMIO_QUEUE_USED_HIGH, value)
            }
            _ => (),
        }
        Ok(())
    }
}
