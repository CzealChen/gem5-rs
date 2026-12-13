use super::SECTOR;
use std::{
    collections::BTreeMap,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    sync::Arc,
};

pub struct CowImage {
    base: Cursor<Arc<[u8]>>,
    sectors: BTreeMap<u64, Vec<u8>>,
}

impl CowImage {
    pub(super) fn snapshot(&self) -> BTreeMap<u64, Vec<u8>> {
        self.sectors.clone()
    }

    pub(super) fn restore(&mut self, sectors: BTreeMap<u64, Vec<u8>>) -> Result<(), String> {
        let bytes = self.base.get_ref().len() as u64;
        if sectors.iter().any(|(&index, data)| {
            index >= bytes.div_ceil(SECTOR)
                || data.len() as u64 != SECTOR.min(bytes - index * SECTOR)
        }) {
            return Err("invalid disk sector in checkpoint".into());
        }
        self.sectors = sectors;
        Ok(())
    }

    pub fn new(base: Arc<[u8]>) -> Self {
        Self {
            base: Cursor::new(base),
            sectors: BTreeMap::new(),
        }
    }
}

impl Seek for CowImage {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.base.seek(pos)
    }
}

impl Read for CowImage {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pos = self.base.position();
        if pos >= self.base.get_ref().len() as u64 {
            return Ok(0);
        }
        let offset = (pos % SECTOR) as usize;
        let len = buf.len().min(SECTOR as usize - offset);
        let Some(data) = self.sectors.get(&(pos / SECTOR)) else {
            return self.base.read(&mut buf[..len]);
        };
        let len = len.min(data.len() - offset);
        buf[..len].copy_from_slice(&data[offset..offset + len]);
        self.base.set_position(pos + len as u64);
        Ok(len)
    }
}

impl Write for CowImage {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let pos = self.base.position();
        if buf.is_empty() || pos >= self.base.get_ref().len() as u64 {
            return Ok(0);
        }
        let offset = (pos % SECTOR) as usize;
        let start = pos as usize - offset;
        let data = self.sectors.entry(pos / SECTOR).or_insert_with(|| {
            let sector = &self.base.get_ref()[start..];
            sector[..sector.len().min(SECTOR as usize)].to_vec()
        });
        let len = buf.len().min(data.len() - offset);
        data[offset..offset + len].copy_from_slice(&buf[..len]);
        self.base.set_position(pos + len as u64);
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
