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

struct Region {
    range: Range<u64>,
    policy: AccessPolicy,
    line_bytes: Option<usize>,
}

#[derive(Default)]
pub(crate) struct PortAccess {
    regions: Vec<Region>,
}

impl PortAccess {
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
        let mut pending = vec![(entry, 0..u64::MAX, false, None)];
        while let Some((receiver, range, read_only, line_bytes)) = pending.pop() {
            match receiver {
                Receiver::Router(input) => {
                    for link in &network.hops[input.hop].links {
                        let part = range.start.max(link.range.start)..range.end.min(link.range.end);
                        if !part.is_empty() {
                            pending.push((link.receiver, part, read_only, line_bytes));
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
                        let line =
                            if cached {
                                Some(line_bytes.map_or(cfg.line_bytes, |bytes: usize| {
                                    bytes.min(cfg.line_bytes)
                                }))
                            } else {
                                line_bytes
                            };
                        pending.push((next, ends[0]..ends[1], read_only || cfg.read_only, line));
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
                                line_bytes,
                            });
                        }
                    }
                }
            }
        }
        Self { regions }
    }

    pub(crate) fn uncached_ram_covers(&self, range: &Range<u64>) -> bool {
        self.regions.iter().any(|region| {
            region.line_bytes.is_none()
                && region.policy.write == WritePolicy::Buffered
                && region.range.start <= range.start
                && range.end <= region.range.end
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
                    && region.line_bytes.is_none_or(|bytes| {
                        span.start.0 / bytes as u64 == span.last.0 / bytes as u64
                    })
            })
            .map_or_else(AccessPolicy::default, |region| region.policy)
    }
}
