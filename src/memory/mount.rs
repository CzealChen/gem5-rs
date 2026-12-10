use crate::address::PhysicalAddress;

use super::dram;
use super::{MemoryTarget, Route, Target};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryKind {
    Ram,
    Device,
}

impl MemoryKind {
    pub(crate) fn supports_atomics(self) -> bool {
        matches!(self, Self::Ram)
    }
}

impl Target {
    pub fn kind(self) -> MemoryKind {
        match self {
            Self::FixedRam { .. } | Self::BankedRam { .. } => MemoryKind::Ram,
            #[cfg(feature = "ramulator")]
            Self::Ramulator { .. } => MemoryKind::Ram,
            Self::ExitMmio { .. } => MemoryKind::Device,
        }
    }
}

#[derive(Clone)]
pub enum MemoryConfig {
    Route(Route),
    NativeDram {
        config: dram::Config,
        settings: dram::ControllerSettings,
    },
}

impl MemoryConfig {
    pub fn kind(&self) -> MemoryKind {
        match self {
            Self::Route(route) => route.target.kind(),
            Self::NativeDram { .. } => MemoryKind::Ram,
        }
    }
}

pub enum MemoryMount<'a> {
    Configured(MemoryConfig),
    Device {
        base: PhysicalAddress,
        size_bytes: usize,
        target: Box<dyn MemoryTarget + 'a>,
    },
}

impl<'a> MemoryMount<'a> {
    pub fn device(
        base: PhysicalAddress,
        size_bytes: usize,
        target: impl MemoryTarget + 'a,
    ) -> Self {
        Self::Device {
            base,
            size_bytes,
            target: Box::new(target),
        }
    }

    pub fn kind(&self) -> MemoryKind {
        match self {
            Self::Configured(config) => config.kind(),
            Self::Device { .. } => MemoryKind::Device,
        }
    }
}

impl<'a> From<Route> for MemoryMount<'a> {
    fn from(route: Route) -> Self {
        Self::Configured(MemoryConfig::Route(route))
    }
}

impl<'a> From<MemoryConfig> for MemoryMount<'a> {
    fn from(config: MemoryConfig) -> Self {
        Self::Configured(config)
    }
}
