use super::StorageDomain;
use super::{Request, ResponseResult};

const PAGE_BYTES: usize = 4096;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RamImage {
    size: usize,
    pages: Vec<(usize, Vec<u8>)>,
}

pub(super) struct RamStore {
    domain: StorageDomain,
    bytes: Vec<u8>,
}

impl RamStore {
    pub fn save(&self) -> RamImage {
        RamImage {
            size: self.bytes.len(),
            pages: self
                .bytes
                .chunks(PAGE_BYTES)
                .enumerate()
                .filter(|(_, bytes)| bytes.iter().any(|&b| b != 0))
                .map(|(index, bytes)| (index, bytes.to_vec()))
                .collect(),
        }
    }

    pub fn restore(&mut self, image: RamImage) -> Result<(), String> {
        if image.size != self.bytes.len() {
            return Err("RAM checkpoint size mismatch".into());
        }
        let mut previous = None;
        for (index, page) in &image.pages {
            if *index >= image.size.div_ceil(PAGE_BYTES)
                || previous.is_some_and(|p| *index <= p)
                || page.len() != PAGE_BYTES.min(image.size - index * PAGE_BYTES)
            {
                return Err("invalid RAM checkpoint page".into());
            }
            previous = Some(*index);
        }
        self.bytes.fill(0);
        for (index, page) in image.pages {
            let start = index * PAGE_BYTES;
            self.bytes[start..start + page.len()].copy_from_slice(&page);
        }
        Ok(())
    }

    pub fn new(size: usize, domain: StorageDomain) -> Result<Self, String> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|err| err.to_string())?;
        bytes.resize(size, 0);
        Ok(Self { domain, bytes })
    }

    pub fn slice(&self, offset: usize, len: usize) -> Option<&[u8]> {
        self.bytes.get(offset..offset.checked_add(len)?)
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
