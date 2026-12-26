use super::mount::MemoryKind;
use super::{Fault, SourceId, cache, fabric::Network, fabric::Receiver};
use crate::address::PhysicalAddress;
use std::{collections::BTreeMap, ops::Range};

#[derive(Clone, Copy)]
pub(crate) struct AccessSpan {
    pub start: PhysicalAddress,
    pub last: PhysicalAddress,
    size: usize,
}

impl AccessSpan {
    pub fn new(start: PhysicalAddress, size: usize) -> Result<Self, Fault> {
        let width = size.checked_sub(1).ok_or(Fault::ZeroSize)?;
        let width = u64::try_from(width).map_err(|_| Fault::AddressOverflow)?;
        let last = start.0.checked_add(width).ok_or(Fault::AddressOverflow)?;
        Ok(Self {
            start,
            last: PhysicalAddress(last),
            size,
        })
    }

    pub fn within(self, range: &Range<u64>) -> Result<(), Fault> {
        if !range.contains(&self.start.0) {
            Err(Fault::Unmapped)
        } else if !range.contains(&self.last.0) {
            Err(Fault::CrossesRoute)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ReadPolicy {
    Forward,
    #[default]
    Response,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum WritePolicy {
    Buffered,
    #[default]
    Response,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct AccessPolicy {
    pub read: ReadPolicy,
    pub write: WritePolicy,
}

impl MemoryKind {
    pub(crate) fn access_policy(self) -> AccessPolicy {
        match self {
            Self::Ram => AccessPolicy {
                read: ReadPolicy::Forward,
                write: WritePolicy::Buffered,
            },
            Self::Device => AccessPolicy::default(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RamPath {
    Direct,
    Cached { first: SourceId, line_bytes: usize },
}

struct Region {
    range: Range<u64>,
    policy: AccessPolicy,
    path: RamPath,
}

#[derive(Default)]
pub(crate) struct PortAccess {
    regions: Vec<Region>,
}

impl PortAccess {
    #[cfg(test)]
    pub(crate) fn test_ram(range: Range<u64>) -> Self {
        Self {
            regions: vec![Region {
                range,
                policy: MemoryKind::Ram.access_policy(),
                path: RamPath::Direct,
            }],
        }
    }

    pub fn compile(
        port: SourceId,
        network: &Network,
        caches: &BTreeMap<SourceId, (String, cache::Config)>,
        targets: &BTreeMap<u64, (Range<u64>, AccessPolicy)>,
    ) -> Self {
        let Some(&entry) = network.entries.get(&port) else {
            return Self::default();
        };
        let mut regions = Vec::new();
        let mut pending = vec![(entry, 0..u64::MAX, false, RamPath::Direct)];
        while let Some((receiver, range, read_only, path)) = pending.pop() {
            match receiver {
                Receiver::Router(input) => {
                    for link in &network.hops[input.hop].links {
                        let part = range.start.max(link.range.start)..range.end.min(link.range.end);
                        if !part.is_empty() {
                            pending.push((link.receiver, part, read_only, path));
                        }
                    }
                }
                Receiver::Cache(id) => {
                    let cfg = &caches[&id].1;
                    let next = network.entries[&id];
                    let mut cuts = vec![range.start, range.end];
                    cuts.extend(
                        [cfg.start, cfg.start + cfg.size_bytes]
                            .into_iter()
                            .filter(|v| *v > range.start && *v < range.end),
                    );
                    cuts.sort_unstable();
                    for ends in cuts.windows(2) {
                        let cached = (cfg.start..cfg.start + cfg.size_bytes).contains(&ends[0]);
                        let next_path = match (cached, path) {
                            (true, RamPath::Direct) => RamPath::Cached {
                                first: id,
                                line_bytes: cfg.line_bytes,
                            },
                            _ => path,
                        };
                        pending.push((
                            next,
                            ends[0]..ends[1],
                            read_only || cfg.read_only,
                            next_path,
                        ));
                    }
                }
                Receiver::Target(_) | Receiver::DirectRouter => {
                    for (&base, (target_range, policy)) in targets {
                        let connected = match receiver {
                            Receiver::Target(target) => target == base,
                            _ => network.direct_targets.contains(&base),
                        };
                        if !connected {
                            continue;
                        }
                        let part =
                            range.start.max(target_range.start)..range.end.min(target_range.end);
                        if !part.is_empty() {
                            let mut policy = *policy;
                            if read_only {
                                policy.write = WritePolicy::Response;
                            }
                            regions.push(Region {
                                range: part,
                                policy,
                                path,
                            });
                        }
                    }
                }
            }
        }
        Self { regions }
    }

    pub(crate) fn ram_path(&self, range: &Range<u64>) -> Option<RamPath> {
        self.regions
            .iter()
            .find(|region| {
                region.policy.write == WritePolicy::Buffered
                    && region.range.start <= range.start
                    && range.end <= region.range.end
            })
            .map(|region| region.path)
    }

    pub(crate) fn snoop_shift(&self, address: PhysicalAddress) -> u8 {
        match self
            .regions
            .iter()
            .find(|region| region.range.contains(&address.0))
            .map(|region| region.path)
        {
            Some(RamPath::Cached { line_bytes, .. }) => line_bytes.trailing_zeros() as u8,
            _ => 0,
        }
    }

    pub(crate) fn fetch_size(&self, address: PhysicalAddress, mut size: usize) -> usize {
        let Some(region) = self.regions.iter().find(|r| r.range.contains(&address.0)) else {
            return 4;
        };
        if let RamPath::Cached { line_bytes, .. } = region.path {
            size = size.min(line_bytes);
        }
        while size > 4 {
            let base = address.0 & !(size as u64 - 1);
            if base >= region.range.start && size as u64 <= region.range.end - base {
                break;
            }
            size /= 2;
        }
        size.max(4)
    }

    pub(crate) fn bypasses_cache(
        &self,
        range: &Range<u64>,
        id: SourceId,
        paths: &BTreeMap<SourceId, Vec<SourceId>>,
    ) -> bool {
        self.regions.iter().any(|region| {
            region.policy.write == WritePolicy::Buffered
                && region.range.start < range.end
                && range.start < region.range.end
                && match region.path {
                    RamPath::Direct => true,
                    RamPath::Cached { first, .. } => !paths[&first].contains(&id),
                }
        })
    }

    pub(crate) fn conflicts_with(&self, range: &Range<u64>, path: RamPath) -> bool {
        self.regions.iter().any(|region| {
            region.range.start < range.end && range.start < region.range.end && region.path != path
        })
    }

    pub fn policy(&self, span: AccessSpan) -> AccessPolicy {
        if !span.start.0.is_multiple_of(span.size as u64) {
            return AccessPolicy::default();
        }
        self.regions
            .iter()
            .find(|region| {
                span.within(&region.range).is_ok()
                    && match region.path {
                        RamPath::Direct => true,
                        RamPath::Cached { line_bytes, .. } => {
                            span.start.0 / line_bytes as u64 == span.last.0 / line_bytes as u64
                        }
                    }
            })
            .map_or_else(AccessPolicy::default, |region| region.policy)
    }
}
