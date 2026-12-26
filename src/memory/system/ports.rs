use super::SourceId;
use crate::clock::CpuClock;
use std::{collections::BTreeMap, num::NonZeroUsize};

struct Output {
    rank: usize,
    owner: SourceId,
    index: usize,
    name: Option<String>,
    window: Option<NonZeroUsize>,
    clock: Option<CpuClock>,
}

pub(super) struct Ports {
    ports: BTreeMap<SourceId, Output>,
    additional: BTreeMap<(SourceId, usize), SourceId>,
}

impl Ports {
    pub fn new(order: Vec<SourceId>) -> Result<Self, String> {
        let mut ports = BTreeMap::new();
        for (rank, id) in order.into_iter().enumerate() {
            let output = Output {
                rank,
                owner: id,
                index: 0,
                name: None,
                window: None,
                clock: None,
            };
            if ports.insert(id, output).is_some() {
                return Err(format!("duplicate request port for source {id}"));
            }
        }
        Ok(Self {
            ports,
            additional: BTreeMap::new(),
        })
    }

    pub fn ids(&self) -> impl ExactSizeIterator<Item = SourceId> + '_ {
        self.ports.keys().copied()
    }

    pub fn rank(&self, id: SourceId) -> usize {
        self.ports[&id].rank
    }

    pub fn owner(&self, id: SourceId) -> SourceId {
        self.ports[&id].owner
    }

    pub fn name(&mut self, id: SourceId, name: &str) {
        self.ports.get_mut(&id).unwrap().name = Some(name.to_owned());
    }

    pub fn label(&self, id: SourceId) -> String {
        let port = &self.ports[&id];
        let name = self.ports[&port.owner]
            .name
            .clone()
            .unwrap_or_else(|| port.owner.to_string());
        format!("{name}.{}", port.index)
    }

    pub fn clock(&self, port: SourceId) -> Option<CpuClock> {
        self.ports[&self.owner(port)].clock
    }

    pub fn set_clock(&mut self, owner: SourceId, clock: CpuClock) {
        self.ports.get_mut(&owner).unwrap().clock = Some(clock);
    }

    pub fn window(&self, port: SourceId) -> NonZeroUsize {
        self.ports[&port].window.unwrap_or(NonZeroUsize::MIN)
    }

    pub fn set_window(&mut self, port: SourceId, capacity: NonZeroUsize) -> Result<(), String> {
        self.ports
            .get_mut(&port)
            .ok_or_else(|| format!("unknown request port {port}"))?
            .window = Some(capacity);
        Ok(())
    }

    pub fn register(&mut self, id: SourceId, window: NonZeroUsize) -> Result<usize, String> {
        let port = self
            .ports
            .get_mut(&id)
            .ok_or_else(|| format!("source {id} has no request port"))?;
        if port.owner != id {
            return Err(format!("source {id} is already registered"));
        }
        port.window.get_or_insert(window);
        Ok(port.rank)
    }

    pub fn bind(&mut self, owner: SourceId, index: usize, id: SourceId) -> Result<(), String> {
        if index == 0
            || self.additional.contains_key(&(owner, index))
            || self.ports.get(&id).is_none_or(|p| p.index != 0)
        {
            return Err(format!("invalid output {owner}.{index} for port {id}"));
        }
        let window = self.window(owner);
        let port = self.ports.get_mut(&id).unwrap();
        port.owner = owner;
        port.index = index;
        port.window.get_or_insert(window);
        self.additional.insert((owner, index), id);
        Ok(())
    }

    pub fn resolve(&self, owner: SourceId, index: usize) -> Option<SourceId> {
        if index == 0 {
            Some(owner)
        } else {
            self.additional.get(&(owner, index)).copied()
        }
    }

    pub fn outputs(&self, owner: SourceId) -> impl Iterator<Item = SourceId> + '_ {
        std::iter::once(owner).chain(
            self.additional
                .range((owner, 1)..=(owner, usize::MAX))
                .map(|(_, &port)| port),
        )
    }
}
