use super::{Kind, Platform};
use device_tree::{DeviceTree, Node};
use std::{collections::BTreeSet, num::NonZeroU64, ops::Range};

fn available(node: &Node) -> bool {
    !node.has_prop("status") || matches!(node.prop_str("status"), Ok("ok" | "okay"))
}

fn word(node: &Node, name: &str) -> Result<u32, String> {
    node.prop_raw(name)
        .and_then(|p| p.as_slice().try_into().ok())
        .map(u32::from_be_bytes)
        .ok_or_else(|| format!("{}.{} must be a single DT cell", node.name, name))
}

fn span(node: &Node) -> Result<Range<u64>, String> {
    let bytes: &[u8; 16] = node
        .prop_raw("reg")
        .and_then(|r| r.as_slice().try_into().ok())
        .ok_or_else(|| {
            format!(
                "{}.reg must describe one 64-bit address and size",
                node.name
            )
        })?;
    let start = u64::from_be_bytes(bytes[..8].try_into().unwrap());
    let size = u64::from_be_bytes(bytes[8..].try_into().unwrap());
    let end = start
        .checked_add(size)
        .filter(|_| size != 0)
        .ok_or("invalid DT register range")?;
    Ok(start..end)
}

impl Platform {
    pub(super) fn validate_uart(node: &Node) -> Result<(), String> {
        for (property, value) in [("reg-shift", 0), ("reg-io-width", 1), ("reg-offset", 0)] {
            if node.has_prop(property) && word(node, property)? != value {
                return Err(format!("P6 UART requires {property}={value}"));
            }
        }
        Ok(())
    }

    pub(super) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let tree = DeviceTree::load(bytes).map_err(|e| format!("DTB: {e:?}"))?;
        let node = |path: &str| tree.find(path).ok_or_else(|| format!("DTB missing {path}"));
        let soc = node("/soc")?;
        if [soc, &tree.root]
            .iter()
            .any(|n| word(n, "#address-cells") != Ok(2) || word(n, "#size-cells") != Ok(2))
            || soc
                .prop_raw("ranges")
                .is_none_or(|ranges| !ranges.is_empty())
        {
            return Err("P6 requires a 64-bit identity-mapped soc bus".into());
        }
        let optional_device = |compat: &str| {
            let mut matches = soc.children.iter().filter(|n| {
                available(n)
                    && n.prop_str("compatible")
                        .is_ok_and(|v| v.split('\0').any(|v| v == compat))
            });
            let device = matches.next();
            if matches.next().is_some() {
                return Err(format!("duplicate DT device {compat}"));
            }
            Ok(device)
        };
        let device = |compat: &str| {
            optional_device(compat)?.ok_or_else(|| format!("DTB missing device {compat}"))
        };
        let cpus = node("/cpus")?;
        let mut harts = cpus
            .children
            .iter()
            .filter(|child| child.prop_str("device_type").ok() == Some("cpu"));
        let cpu = harts.next().ok_or("DTB missing CPU")?;
        let hart = word(cpu, "reg")?;
        if harts.next().is_some()
            || hart != 0
            || tree.boot_cpuid_phys != hart
            || cpu.prop_str("mmu-type").ok() != Some("riscv,sv39")
        {
            return Err("P6 requires one Sv39 hart with ID zero".into());
        }
        let (base, extensions) = crate::riscv::isa::ISA
            .split_once('_')
            .expect("P6 ISA profile");
        let expected: BTreeSet<_> = base
            .trim_start_matches("rv64")
            .chars()
            .map(|c| c.to_string())
            .chain(extensions.split('_').map(str::to_owned))
            .chain(["svadu".to_owned()])
            .collect();
        let actual: BTreeSet<_> = cpu
            .prop_str("riscv,isa-extensions")
            .map_err(|_| "DTB lacks ISA extensions")?
            .split('\0')
            .map(str::to_owned)
            .collect();
        if expected != actual || cpu.prop_str("riscv,isa-base").ok() != Some("rv64i") {
            return Err("DT CPU extensions disagree with the frozen P6 ISA".into());
        }
        let uart = device("ns16550a")?;
        Self::validate_uart(uart)?;
        let plic = device("riscv,plic0")?;
        let clint = device("riscv,clint0")?;
        let finisher = device("sifive,test1")?;
        let cpu_intc = cpu
            .children
            .iter()
            .find(|n| n.has_prop("interrupt-controller"))
            .ok_or("missing CPU interrupt controller")?;
        let intc = word(cpu_intc, "phandle")?;
        let extended = |n: &Node, low: u32, high: u32| {
            let expected = [intc, low, intc, high].map(u32::to_be_bytes).concat();
            n.prop_raw("interrupts-extended") == Some(&expected)
        };
        if word(uart, "interrupt-parent")? != word(plic, "phandle")?
            || !extended(clint, 3, 7)
            || !extended(plic, 11, 9)
        {
            return Err(
                "DT interrupt topology must route UART via PLIC and CLINT to hart 0".into(),
            );
        }
        let poweroff = node("/poweroff")?;
        if word(poweroff, "regmap")? != word(finisher, "phandle")?
            || word(poweroff, "offset")? != 0
            || word(poweroff, "value")? != 0x5555
        {
            return Err("invalid DT finisher shutdown mapping".into());
        }
        let mut memories = tree
            .root
            .children
            .iter()
            .filter(|n| n.prop_str("device_type").ok() == Some("memory"));
        let ram = span(memories.next().ok_or("DTB missing RAM")?)?;
        if memories.next().is_some() {
            return Err("P6 supports one RAM region".into());
        }
        let uart_source = word(uart, "interrupts")?;
        let plic_sources = word(plic, "riscv,ndev")?;
        let mut reserved = Vec::new();
        for (address, size) in tree.reserved.iter().copied().filter(|(_, size)| *size != 0) {
            reserved.push(address..address.checked_add(size).ok_or("DT reservation overflow")?);
        }
        let reservations = tree.find("/reserved-memory").filter(|node| available(node));
        if let Some(node) = reservations {
            if node
                .prop_raw("ranges")
                .is_none_or(|ranges| !ranges.is_empty())
                || word(node, "#address-cells")? != 2
                || word(node, "#size-cells")? != 2
            {
                return Err("P6 requires identity-mapped static DT reservations".into());
            }
            for child in &node.children {
                if available(child) {
                    reserved.push(span(child)?);
                }
            }
        }
        let mut assigned = BTreeSet::from([uart_source]);
        let mut irq = |device: &Node, name: &str| {
            let interrupt = word(device, "interrupts")?;
            if word(device, "interrupt-parent")? != word(plic, "phandle")?
                || !(1..=plic_sources).contains(&interrupt)
                || !assigned.insert(interrupt)
            {
                return Err(format!("{name} requires a dedicated PLIC source"));
            }
            Ok(interrupt)
        };
        let block = if let Some(node) = optional_device("virtio,mmio")? {
            let registers = span(node)?;
            if !registers.start.is_multiple_of(4)
                || registers.end - registers.start < crate::devices::virtio::REGISTER_BYTES
            {
                return Err("invalid VirtIO register range".into());
            }
            Some(super::BlockDevice {
                registers,
                interrupt: irq(node, "VirtIO")?,
            })
        } else {
            None
        };
        let dma = if let Some(mover) = optional_device("gem5rs,memory-mover")? {
            let interrupt = irq(mover, "DMA")?;
            let handle = word(mover, "memory-region")?;
            let mut pools = reservations
                .into_iter()
                .flat_map(|parent| &parent.children)
                .filter(|pool| word(pool, "phandle") == Ok(handle) && available(pool));
            let pool = pools
                .next()
                .ok_or("DMA requires a reserved memory-region")?;
            let shared = span(pool)?;
            if pools.next().is_some()
                || matches!(handle, 0 | u32::MAX)
                || pool
                    .prop_raw("no-map")
                    .is_none_or(|value| !value.is_empty())
                || pool.has_prop("reusable")
                || shared.start <= ram.start
                || shared.end != ram.end
                || !shared.start.is_multiple_of(4096)
                || reserved
                    .iter()
                    .filter(|r| r.start < shared.end && shared.start < r.end)
                    .count()
                    != 1
            {
                return Err(
                    "DMA requires an exclusive no-map reservation at the end of RAM".into(),
                );
            }
            Some(super::Dma {
                registers: span(mover)?,
                shared,
                interrupt,
            })
        } else {
            None
        };
        let timebase = NonZeroU64::new(u64::from(word(cpus, "timebase-frequency")?))
            .ok_or("timebase-frequency must be positive")?;
        let ticks = super::super::performance::MEMORY.ticks_per_second.get();
        let timer_period = NonZeroU64::new(ticks / timebase)
            .filter(|_| ticks.is_multiple_of(timebase.get()))
            .ok_or("DT timebase must resolve to an integer number of simulation ticks")?;
        Ok(Self {
            ram,
            reserved,
            block,
            dma,
            hart: u64::from(hart),
            timer_period,
            uart_hz: NonZeroU64::new(u64::from(word(uart, "clock-frequency")?))
                .ok_or("UART clock must be positive")?,
            uart_source,
            plic_sources,
            devices: [
                (Kind::Uart, span(uart)?),
                (Kind::Plic, span(plic)?),
                (Kind::Clint, span(clint)?),
                (Kind::Finisher, span(finisher)?),
            ],
        })
    }
}
