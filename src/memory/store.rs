use super::StorageDomain;
use super::{Request, ResponseResult};

pub(super) struct RamStore {
    domain: StorageDomain,
    bytes: Vec<u8>,
}

impl RamStore {
    pub fn new(size: usize, domain: StorageDomain) -> Result<Self, String> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|err| err.to_string())?;
        bytes.resize(size, 0);
        Ok(Self { domain, bytes })
    }

    pub fn observe(&self, offset: usize) -> Option<u8> {
        self.bytes.get(offset).copied()
    }

    pub fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
        let end = offset
            .checked_add(data.len())
            .ok_or_else(|| format!("RAM initialization at offset {offset:#x} overflows"))?;
        let len = self.bytes.len();
        let area = self.bytes.get_mut(offset..end).ok_or_else(|| {
            format!("RAM initialization at offset {offset:#x} exceeds {len} bytes")
        })?;
        area.copy_from_slice(data);
        Ok(())
    }

    pub fn apply(&mut self, offset: usize, request: &Request) -> Result<ResponseResult, String> {
        let end = offset
            .checked_add(request.operation.size())
            .ok_or_else(|| format!("RAM access at offset {offset:#x} overflows"))?;
        let len = self.bytes.len();
        let area = self
            .bytes
            .get_mut(offset..end)
            .ok_or_else(|| format!("RAM access at offset {offset:#x} exceeds {len} bytes"))?;
        Ok(self
            .domain
            .access(
                request.initiator,
                request.address.0,
                &request.operation,
                area,
            )
            .0)
    }
}
