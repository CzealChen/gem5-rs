use super::{Block, CowImage, REGISTER_BYTES};
use crate::{
    clock::Tick,
    devices::PlicInput,
    memory::{
        DeviceState, Fault, FixedDevice, Operation, Request, ResponseResult, TargetCompletion,
    },
};
use std::{cell::RefCell, num::NonZeroU64, rc::Rc, sync::Arc};
use std::{collections::BTreeMap, ops::Range};
use virtio_bindings::virtio_mmio::*;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct BlockState {
    transport: super::Transport,
    sectors: BTreeMap<u64, Vec<u8>>,
}

pub(crate) struct Mmio {
    block: Rc<RefCell<Block<CowImage>>>,
    irq: Rc<PlicInput>,
    latency: NonZeroU64,
    ram: Range<u64>,
}

impl Mmio {
    pub fn new(
        base: Arc<[u8]>,
        irq: PlicInput,
        latency: NonZeroU64,
        ram: Range<u64>,
    ) -> Result<Self, String> {
        let block = Block::new(CowImage::new(base)).map_err(|e| e.to_string())?;
        Ok(Self {
            block: Rc::new(RefCell::new(block)),
            irq: Rc::new(irq),
            latency,
            ram,
        })
    }
}

impl FixedDevice for Mmio {
    fn save_device(&self) -> Result<DeviceState, String> {
        let block = self.block.borrow();
        Ok(DeviceState::VirtioBlock(Box::new(BlockState {
            transport: block.transport.clone(),
            sectors: block.disk.image.snapshot(),
        })))
    }

    fn restore_device(&mut self, state: DeviceState) -> Result<(), String> {
        let DeviceState::VirtioBlock(saved) = state else {
            return Err("expected VirtIO block checkpoint".into());
        };
        let mut block = self.block.borrow_mut();
        let t = &saved.transport;
        if t.interrupt & !(VIRTIO_MMIO_INT_VRING | VIRTIO_MMIO_INT_CONFIG) != 0
            || t.status != t.negotiated_status()
            || t.queue.ready
                && !t
                    .queue
                    .valid(|base, len| self.ram.contains(&base) && len <= self.ram.end - base)
        {
            return Err("invalid VirtIO block checkpoint".into());
        }
        block.disk.image.restore(saved.sectors)?;
        block.transport = saved.transport;
        self.irq.set(block.transport.interrupt != 0);
        Ok(())
    }

    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        if offset as u64 >= REGISTER_BYTES || !offset.is_multiple_of(4) {
            return Err(Fault::InvalidMmioAccess);
        }
        match &request.operation {
            Operation::Read { size: 4 } => Ok(0),
            Operation::Write { data } if data.len() == 4 => Ok(0),
            _ => Err(Fault::InvalidMmioAccess),
        }
    }

    fn service_latency(&self, _: Tick, _: usize, _: &Request) -> NonZeroU64 {
        self.latency
    }

    fn complete(&mut self, _: Tick, offset: usize, request: &Request) -> TargetCompletion {
        let offset = offset as u32;
        let Operation::Write { data } = &request.operation else {
            return TargetCompletion::Respond(ResponseResult::ReadData(
                self.block.borrow().read(offset).to_le_bytes().into(),
            ));
        };
        let value = u32::from_le_bytes(data.as_slice().try_into().unwrap());
        let block = self.block.clone();
        let irq = self.irq.clone();
        TargetCompletion::Functional(Box::new(move |memory| {
            let mut block = block.borrow_mut();
            let _ = block.write(offset, value, memory);
            irq.set(block.read(VIRTIO_MMIO_INTERRUPT_STATUS) != 0);
            ResponseResult::WriteAck
        }))
    }
}

#[test]
fn checkpoint_restores_virtio_queue_irq_and_dirty_sectors() {
    use crate::{
        address::PhysicalAddress,
        memory::{GuestMemory, Route, System, Target},
        timer::ClockConfig,
    };
    let make = || {
        let platform = crate::devices::Platform::new(
            ClockConfig::Simulated {
                tick_period: NonZeroU64::MIN,
            },
            3,
            5,
            NonZeroU64::new(1_000_000).unwrap(),
            NonZeroU64::new(1_000_000).unwrap(),
            vec![],
            vec![],
        )
        .unwrap();
        Mmio::new(
            vec![0; 1024].into(),
            platform.plic_input(1),
            NonZeroU64::MIN,
            0..4096,
        )
        .unwrap()
    };
    let mut system = System::new(vec![0]).unwrap();
    system
        .mount(Route {
            base: 0,
            target: Target::FixedRam {
                size_bytes: 4096,
                latency: 1,
                capacity: 1,
                bandwidth: None,
                issue_interval: Tick(0),
            },
        })
        .unwrap();
    let mut memory = system.guest_memory().unwrap();
    for (i, (address, len, flags)) in [(768u64, 16u32, 1u16), (1024, 512, 1), (1536, 1, 2)]
        .into_iter()
        .enumerate()
    {
        let mut entry = [0; 16];
        entry[..8].copy_from_slice(&address.to_le_bytes());
        entry[8..12].copy_from_slice(&len.to_le_bytes());
        entry[12..14].copy_from_slice(&flags.to_le_bytes());
        entry[14..].copy_from_slice(&(i as u16 + 1).to_le_bytes());
        memory
            .write(PhysicalAddress(i as u64 * 16), &entry)
            .unwrap();
    }
    memory.write(PhysicalAddress(768), &[1]).unwrap();
    memory.write(PhysicalAddress(1024), &[42; 512]).unwrap();
    memory.write(PhysicalAddress(258), &[1]).unwrap();
    let write = |device: &mut Mmio, offset, value: u32, memory: &mut dyn GuestMemory| {
        let request = Request {
            source: 0,
            initiator: None,
            id: 0,
            address: PhysicalAddress(offset as u64),
            operation: Operation::Write {
                data: value.to_le_bytes().into(),
            },
            priority: 0,
        };
        let TargetCompletion::Functional(service) = device.complete(Tick(0), offset, &request)
        else {
            panic!()
        };
        assert_eq!(service(memory), ResponseResult::WriteAck);
    };
    let mut incomplete = make();
    for (offset, value) in [(0x24, 1), (0x20, 1), (0x70, 4), (0x20, 0)] {
        write(&mut incomplete, offset, value, &mut memory);
    }
    make()
        .restore_device(incomplete.save_device().unwrap())
        .unwrap();
    let mut original = make();
    for (offset, value) in [
        (0x24, 1),
        (0x20, 1),
        (0x70, 15),
        (0x38, 8),
        (0x90, 256),
        (0xa0, 512),
        (0x44, 1),
        (0x50, 0),
    ] {
        write(&mut original, offset, value, &mut memory);
    }
    let saved = serde_json::to_vec(&original.save_device().unwrap()).unwrap();
    let mut resumed = make();
    resumed
        .restore_device(serde_json::from_slice(&saved).unwrap())
        .unwrap();
    assert_eq!(resumed.block.borrow().read(0x60), 1);
    {
        let plic = &mut resumed.irq.signals.borrow_mut().plic;
        plic.access(4, Some(3));
        plic.access(0x2000, Some(2));
        assert_eq!(plic.access(0x20_0004, None), 1);
    }
    write(&mut resumed, 0x64, 1, &mut memory);
    {
        let plic = &mut resumed.irq.signals.borrow_mut().plic;
        plic.access(0x20_0004, Some(1));
        assert_eq!(plic.interrupts(), 0);
    }
    memory.write(PhysicalAddress(1024), &[99; 512]).unwrap();
    write(&mut resumed, 0x50, 0, &mut memory);
    assert_eq!(resumed.block.borrow().read(0x60), 0);
    memory.write(PhysicalAddress(768), &[0]).unwrap();
    memory.write(PhysicalAddress(28), &[3]).unwrap();
    memory.write(PhysicalAddress(258), &[2]).unwrap();
    write(&mut resumed, 0x50, 0, &mut memory);
    let mut bytes = [0; 512];
    memory.read(PhysicalAddress(1024), &mut bytes).unwrap();
    assert_eq!(bytes, [42; 512]);
    memory.read(PhysicalAddress(514), &mut bytes[..2]).unwrap();
    assert_eq!(bytes[..2], [2, 0]);
    assert_eq!(resumed.irq.signals.borrow().plic.interrupts(), 1 << 11);
    for corrupt in 0..3 {
        let DeviceState::VirtioBlock(mut state) = original.save_device().unwrap() else {
            panic!()
        };
        match corrupt {
            0 => state.transport.queue.desc = 4096,
            1 => state.transport.interrupt = 4,
            _ => state.sectors.get_mut(&0).unwrap().clear(),
        }
        assert!(
            resumed
                .restore_device(DeviceState::VirtioBlock(state))
                .is_err()
        );
    }
}
