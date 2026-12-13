use super::{GuestMemory, PhysicalAddress, SECTOR, queue::Chain};
use std::io::{self, ErrorKind::InvalidData, Read, Seek, SeekFrom, Write};
use virtio_bindings::virtio_blk::*;

pub(super) struct Disk<D> {
    pub image: D,
    pub sectors: u64,
}

const CHUNK: usize = 4096;

fn chunks(spans: &[std::ops::Range<u64>]) -> impl Iterator<Item = (PhysicalAddress, usize)> {
    spans.iter().flat_map(|span| {
        span.clone().step_by(CHUNK).map(|pos| {
            (
                PhysicalAddress(pos),
                (span.end - pos).min(CHUNK as u64) as usize,
            )
        })
    })
}

impl Chain {
    fn header(&mut self, memory: &impl GuestMemory) -> io::Result<[u8; 16]> {
        let mut header = [0; 16];
        let mut remaining = &mut header[..];
        for span in &mut self.readable {
            let len = remaining.len().min((span.end - span.start) as usize);
            memory.read(PhysicalAddress(span.start), &mut remaining[..len])?;
            span.start += len as u64;
            remaining = &mut remaining[len..];
            if remaining.is_empty() {
                break;
            }
        }
        if !remaining.is_empty() {
            return Err(InvalidData.into());
        }
        self.readable.retain(|span| !span.is_empty());
        Ok(header)
    }
}

impl<D: Read + Write + Seek> Disk<D> {
    pub fn execute(&mut self, chain: &mut Chain, memory: &mut impl GuestMemory) -> io::Result<u32> {
        let last = chain.writable.last_mut().ok_or(InvalidData)?;
        last.end -= 1;
        let status_addr = PhysicalAddress(last.end);
        if last.is_empty() {
            chain.writable.pop();
        }
        let len = chain.writable.iter().map(|r| r.end - r.start).sum::<u64>() + 1;
        let len = u32::try_from(len).map_err(|_| InvalidData)?;

        let header = chain.header(memory)?;
        let op = u32::from_le_bytes(header[..4].try_into().unwrap());
        let sector = u64::from_le_bytes(header[8..].try_into().unwrap());
        let status = match op {
            VIRTIO_BLK_T_IN if chain.readable.is_empty() => {
                self.transfer(sector, &chain.writable, memory, true)?
            }
            VIRTIO_BLK_T_OUT if chain.writable.is_empty() => {
                self.transfer(sector, &chain.readable, memory, false)?
            }
            VIRTIO_BLK_T_IN | VIRTIO_BLK_T_OUT => VIRTIO_BLK_S_IOERR,
            VIRTIO_BLK_T_FLUSH if chain.writable.is_empty() && chain.readable.is_empty() => {
                if self.image.flush().is_ok() {
                    VIRTIO_BLK_S_OK
                } else {
                    VIRTIO_BLK_S_IOERR
                }
            }
            VIRTIO_BLK_T_FLUSH => VIRTIO_BLK_S_IOERR,
            _ => VIRTIO_BLK_S_UNSUPP,
        };
        if status != VIRTIO_BLK_S_OK {
            for (address, n) in chunks(&chain.writable) {
                memory.write(address, &[0; CHUNK][..n])?;
            }
        }
        memory.write(status_addr, &[status as u8])?;
        Ok(len)
    }

    fn transfer(
        &mut self,
        sector: u64,
        spans: &[std::ops::Range<u64>],
        memory: &mut impl GuestMemory,
        read: bool,
    ) -> io::Result<u32> {
        let len = spans.iter().map(|span| span.end - span.start).sum::<u64>();
        if !len.is_multiple_of(SECTOR)
            || sector > self.sectors
            || len / SECTOR > self.sectors - sector
            || self.image.seek(SeekFrom::Start(sector * SECTOR)).is_err()
        {
            return Ok(VIRTIO_BLK_S_IOERR);
        }
        let mut buf = [0; CHUNK];
        for (address, n) in chunks(spans) {
            let bytes = &mut buf[..n];
            if read {
                if self.image.read_exact(bytes).is_err() {
                    return Ok(VIRTIO_BLK_S_IOERR);
                }
                memory.write(address, bytes)?;
            } else {
                memory.read(address, bytes)?;
                if self.image.write_all(bytes).is_err() {
                    return Ok(VIRTIO_BLK_S_IOERR);
                }
            }
        }
        if !read && self.image.flush().is_err() {
            return Ok(VIRTIO_BLK_S_IOERR);
        }
        Ok(VIRTIO_BLK_S_OK)
    }
}
