use gem5rs::{address::PhysicalAddress, devices::virtio::Block, memory::GuestMemory};
use std::io::{self, Cursor};

struct Ram {
    bytes: [u8; 16384],
    writes: Vec<u64>,
    fail_write: Option<u64>,
}

impl GuestMemory for Ram {
    fn contains(&self, address: PhysicalAddress, length: u64) -> bool {
        address
            .0
            .checked_add(length)
            .is_some_and(|end| end <= self.bytes.len() as u64)
    }
    fn read(&self, address: PhysicalAddress, bytes: &mut [u8]) -> io::Result<()> {
        let start = address.0 as usize;
        bytes.copy_from_slice(
            self.bytes
                .get(start..start.saturating_add(bytes.len()))
                .ok_or(io::ErrorKind::UnexpectedEof)?,
        );
        Ok(())
    }

    fn write(&mut self, address: PhysicalAddress, bytes: &[u8]) -> io::Result<()> {
        let start = address.0 as usize;
        self.writes.push(address.0);
        if self.fail_write == Some(address.0) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.bytes
            .get_mut(start..start.saturating_add(bytes.len()))
            .ok_or(io::ErrorKind::UnexpectedEof)?
            .copy_from_slice(bytes);
        Ok(())
    }
}

impl Ram {
    fn descriptor(&mut self, index: usize, address: u64, len: u32, flags: u16, next: u16) {
        let entry = &mut self.bytes[16 * index..][..16];
        entry[..8].copy_from_slice(&address.to_le_bytes());
        entry[8..12].copy_from_slice(&len.to_le_bytes());
        entry[12..14].copy_from_slice(&flags.to_le_bytes());
        entry[14..].copy_from_slice(&next.to_le_bytes());
    }
}

fn activate<D: io::Read + io::Write + io::Seek>(block: &mut Block<D>, ram: &mut Ram) {
    assert_eq!(block.read(0), 0x74726976);
    assert_eq!(block.read(4), 2);
    assert_eq!(block.read(8), 2);
    assert_eq!(block.read(0x100), 2);
    for (offset, value) in [
        (0x70, 1),
        (0x70, 3),
        (0x24, 1),
        (0x20, 1),
        (0x70, 11),
        (0x30, 0),
        (0x38, 8),
        (0x80, 0),
        (0x90, 0x100),
        (0xa0, 0x200),
        (0x44, 1),
        (0x70, 15),
    ] {
        block.write(offset, value, ram).unwrap();
    }
    assert_eq!(block.read(0x70), 15);
}

fn configure<D: io::Read + io::Write + io::Seek>(image: D) -> (Block<D>, Ram) {
    let mut block = Block::new(image).unwrap();
    let mut ram = Ram {
        bytes: [0; 16384],
        writes: Vec::new(),
        fail_write: None,
    };
    activate(&mut block, &mut ram);
    ram.descriptor(0, 0x300, 16, 1, 1);
    ram.descriptor(1, 0x400, 512, 3, 2);
    ram.descriptor(2, 0x600, 1, 2, 0);
    ram.bytes[0x308] = 1;
    ram.bytes[0x600] = 0xff;
    ram.bytes[0x102] = 1;
    (block, ram)
}

#[test]
fn read_sector_publishes_data_status_used_length_and_level_interrupt() {
    let (mut block, mut ram) = configure(Cursor::new(vec![0x5a; 1024]));
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x400..0x600], [0x5a; 512]);
    assert_eq!(ram.bytes[0x600], 0);
    assert_eq!(&ram.bytes[0x202..0x20c], &[1, 0, 0, 0, 0, 0, 1, 2, 0, 0]);
    assert_eq!(block.read(0x60), 1);
    block.write(0x64, 1, &mut ram).unwrap();
    assert_eq!(block.read(0x60), 0);
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x202], 1);
    assert_eq!(block.read(0x60), 0);
}

#[test]
fn fragmented_write_preserves_adjacent_sector_and_honors_interrupt_suppression() {
    let path = std::env::temp_dir().join(format!("gem5rs-block-{}.img", std::process::id()));
    let mut disk = std::fs::File::create_new(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    disk.set_len(1024).unwrap();
    let (mut block, mut ram) = configure(&mut disk);
    ram.bytes[0x100] = 1;
    ram.bytes[0x300] = 1;
    ram.descriptor(1, 0x400, 123, 1, 3);
    ram.descriptor(3, 0x700, 389, 1, 2);
    ram.bytes[0x400..0x400 + 123].fill(42);
    ram.bytes[0x700..0x700 + 389].fill(85);
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x600], 0);
    assert_eq!(ram.bytes[0x208..0x20c], 1u32.to_le_bytes());
    assert_eq!(block.read(0x60), 0);
    use std::io::{Read, Seek};
    disk.rewind().unwrap();
    let mut bytes = Vec::new();
    disk.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [vec![0; 512], vec![42; 123], vec![85; 389]].concat());
}

#[test]
fn errors_initialize_the_returned_prefix_through_status_and_leave_the_image_intact() {
    for (op, status) in [(0, 1), (1, 1), (8, 2)] {
        let mut image = Cursor::new(vec![0x5a; 1024]);
        let (mut block, mut ram) = configure(&mut image);
        ram.bytes[0x300] = op;
        ram.bytes[0x308..0x310].fill(0xff);
        ram.bytes[0x400..0x600].fill(57);
        if op == 1 {
            ram.descriptor(1, 0x400, 512, 1, 2);
        }
        block.write(0x50, 0, &mut ram).unwrap();
        assert_eq!(ram.bytes[0x600], status);
        assert_eq!(ram.bytes[0x400..0x600], [if op == 1 { 57 } else { 0 }; 512]);
        assert_eq!(ram.bytes[0x202], 1);
        assert_eq!(
            ram.bytes[0x208..0x20c],
            (if op == 1 { 1u32 } else { 513 }).to_le_bytes()
        );
        assert_eq!(image.into_inner(), vec![0x5a; 1024]);
    }
}

#[test]
fn malformed_chain_requires_reset_and_cannot_replay_until_reconfigured() {
    let (mut block, mut ram) = configure(Cursor::new(vec![0; 1024]));
    ram.descriptor(1, 0x400, 512, 3, 1);
    assert!(block.write(0x50, 0, &mut ram).is_err());
    assert_eq!(block.read(0x70), 15 | 64);
    assert_eq!(block.read(0x60), 2);
    ram.descriptor(1, 0x400, 512, 3, 2);
    block.write(0x50, 0, &mut ram).unwrap();
    block.write(0x70, 0, &mut ram).unwrap();
    for register in [0x70, 0x60, 0x44] {
        assert_eq!(block.read(register), 0);
    }
    assert_eq!(ram.bytes[0x202], 0);
    assert_eq!(ram.bytes[0x600], 0xff);
}

#[test]
fn flush_completes_without_advertising_writeback() {
    let (mut block, mut ram) = configure(Cursor::new(vec![0; 1024]));
    assert_eq!(block.read(0x10), 0);
    ram.bytes[0x300] = 4;
    ram.bytes[0x308] = 0;
    ram.descriptor(0, 0x300, 16, 1, 2);
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x600], 0);
    assert_eq!(ram.bytes[0x208..0x20c], 1u32.to_le_bytes());
}

#[test]
fn queue_wraps_without_losing_or_repeating_a_request() {
    let (mut block, mut ram) = configure(Cursor::new(vec![0; 1024]));
    ram.bytes[0x300] = 4;
    ram.bytes[0x308] = 0;
    ram.descriptor(0, 0x300, 16, 1, 2);
    for next in 1..=65537u32 {
        ram.bytes[0x102..0x104].copy_from_slice(&(next as u16).to_le_bytes());
        ram.bytes[0x600] = 0xff;
        block.write(0x50, 0, &mut ram).unwrap();
        assert_eq!(ram.bytes[0x600], 0);
        assert_eq!(ram.bytes[0x202..0x204], (next as u16).to_le_bytes());
    }
}

#[test]
fn reinitialized_queue_restarts_available_index() {
    let (mut block, mut ram) = configure(Cursor::new(vec![0; 1024]));
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x600], 0);
    block.write(0x44, 0, &mut ram).unwrap();
    assert_eq!(block.read(0x44), 0);
    ram.bytes[0x102..0x104].copy_from_slice(&1u16.to_le_bytes());
    ram.bytes[0x600] = 0xff;
    block.write(0x44, 1, &mut ram).unwrap();
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x600], 0);
    assert_eq!(ram.bytes[0x202..0x204], 1u16.to_le_bytes());
}

#[test]
fn invalid_features_and_misaligned_or_oversized_queues_do_not_activate() {
    let (mut block, mut ram) = configure(Cursor::new(vec![0; 1024]));
    block.write(0x70, 0, &mut ram).unwrap();
    for (reg, value) in [(0x70, 3), (0x20, 1), (0x24, 1), (0x20, 1), (0x70, 11)] {
        block.write(reg, value, &mut ram).unwrap();
    }
    assert_eq!(block.read(0x70), 3);
    block.write(0x90, 0x2000, &mut ram).unwrap();
    block.write(0xa0, 0x3000, &mut ram).unwrap();
    block.write(0x38, 8, &mut ram).unwrap();
    block.write(0x44, 1, &mut ram).unwrap();
    assert_eq!(block.read(0x44), 1);
    block.write(0x44, 0, &mut ram).unwrap();
    for (size, desc) in [(0, 0), (3, 0), (256, 0), (8, 1)] {
        block.write(0x38, size, &mut ram).unwrap();
        block.write(0x80, desc, &mut ram).unwrap();
        block.write(0x44, 1, &mut ram).unwrap();
        assert_eq!(block.read(0x44), 0);
    }
    block.write(0x30, 1, &mut ram).unwrap();
    assert_eq!(block.read(0x34), 0);
}

#[test]
fn overlapping_queue_regions_cannot_become_ready() {
    let (mut block, mut ram) = configure(Cursor::new(vec![0; 1024]));
    block.write(0x44, 0, &mut ram).unwrap();
    block.write(0xa0, 0x104, &mut ram).unwrap();
    block.write(0x44, 1, &mut ram).unwrap();
    assert_eq!(block.read(0x44), 0);
}

#[test]
fn unmapped_write_tail_cannot_modify_the_first_part_of_a_sector() {
    let mut image = Cursor::new(vec![0x5a; 1024]);
    let (mut block, mut ram) = configure(&mut image);
    ram.bytes[0x300] = 1;
    ram.descriptor(1, 0x400, 256, 1, 3);
    ram.descriptor(3, 0x4000, 256, 1, 2);
    assert!(block.write(0x50, 0, &mut ram).is_err());
    assert_eq!(
        image
            .into_inner()
            .as_slice()
            .iter()
            .position(|byte| *byte != 0x5a),
        None
    );
}

#[test]
fn failing_used_index_publication_cannot_signal_queue_completion() {
    let (mut block, mut ram) = configure(Cursor::new(vec![0; 1024]));
    ram.fail_write = Some(0x202);
    assert!(block.write(0x50, 0, &mut ram).is_err());
    assert_eq!(ram.writes, [0x400, 0x600, 0x204, 0x202]);
    assert_eq!(block.read(0x60), 2);
    assert_eq!(ram.bytes[0x202], 0);
}

#[test]
fn short_image_read_clears_earlier_fragments_before_publishing_io_error() {
    let path = std::env::temp_dir().join(format!("gem5rs-short-{}.img", std::process::id()));
    let mut disk = std::fs::File::create_new(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    io::Write::write_all(&mut disk, &[0xa5; 1024]).unwrap();
    let handle = disk.try_clone().unwrap();
    let (mut block, mut ram) = configure(disk);
    handle.set_len(768).unwrap();
    ram.descriptor(1, 0x400, 256, 3, 3);
    ram.descriptor(3, 0x500, 256, 3, 2);
    ram.bytes[0x400..0x600].fill(77);
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x400..0x600], [0; 512]);
    assert_eq!(ram.bytes[0x600], 1);
    assert_eq!(ram.bytes[0x208..0x20c], 513u32.to_le_bytes());
}

#[test]
fn queue_runs_on_simulator_ram_and_cannot_access_mmio() {
    use gem5rs::{
        clock::Tick,
        memory::{
            MemoryConfig, Route, System, Target,
            dram::{Config, ControllerSettings},
        },
    };
    const HZ: u64 = 1_000_000_000_000;
    for backend in [
        MemoryConfig::Route(Route {
            base: 0,
            target: Target::FixedRam {
                size_bytes: 16384,
                latency: 10,
                capacity: 1,
                bandwidth: None,
                issue_interval: Tick(0),
            },
        }),
        MemoryConfig::NativeDram {
            config: Config::ddr4_2400_8x8(PhysicalAddress(0)..PhysicalAddress(16384), HZ).unwrap(),
            settings: ControllerSettings::gem5_defaults(HZ).unwrap(),
        },
        #[cfg(feature = "ramulator")]
        MemoryConfig::Route(Route {
            base: 0,
            target: Target::Ramulator {
                size_bytes: 16384,
                ticks_per_second: HZ,
                preset: gem5rs::memory::ramulator::RamulatorPreset::Ddr4_2400r1ch,
            },
        }),
    ] {
        let (mut block, ram) = configure(Cursor::new(vec![0xa5; 1024]));
        let mut system = System::new(vec![]).unwrap();
        system.mount(backend).unwrap();
        system
            .mount(Route {
                base: 16384,
                target: Target::ExitMmio {
                    width: 8,
                    latency: 1,
                },
            })
            .unwrap();
        system.load_ram(0, &ram.bytes).unwrap();
        let mut memory = system.guest_memory().unwrap();
        assert!(!memory.contains(PhysicalAddress(16384), 8));
        assert!(!memory.contains(PhysicalAddress(16383), 2));
        assert!(!memory.contains(PhysicalAddress(u64::MAX), 2));
        assert!(memory.write(PhysicalAddress(16383), &[1, 2]).is_err());
        block.write(0x50, 0, &mut memory).unwrap();
        let mut data = [0; 513];
        memory.read(PhysicalAddress(0x400), &mut data).unwrap();
        assert_eq!(&data[..512], &[0xa5; 512]);
        assert_eq!(data[512], 0);
        memory.read(PhysicalAddress(0x202), &mut data[..2]).unwrap();
        assert_eq!(&data[..2], &[1, 0]);
    }
}

#[test]
fn disk_writes_are_private_to_one_machine_and_survive_queue_reset() {
    use gem5rs::devices::virtio::CowImage;
    use std::sync::Arc;
    let base: Arc<[u8]> = vec![17; 1024].into();
    let mut image = CowImage::new(base.clone());
    let (mut block, mut ram) = configure(&mut image);
    ram.bytes[0x300] = 1;
    ram.descriptor(1, 0x400, 512, 1, 2);
    ram.bytes[0x400..0x600].fill(99);
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x600], 0);
    block.write(0x70, 0, &mut ram).unwrap();
    activate(&mut block, &mut ram);
    ram.bytes[0x300] = 0;
    ram.descriptor(1, 0x400, 512, 3, 2);
    ram.bytes[0x400..0x600].fill(0);
    block.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x400..0x600], [99; 512]);
    use std::io::{Read, Seek};
    image.rewind().unwrap();
    let mut bytes = Vec::new();
    image.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [vec![17; 512], vec![99; 512]].concat());
    let (mut second, mut ram) = configure(CowImage::new(base));
    second.write(0x50, 0, &mut ram).unwrap();
    assert_eq!(ram.bytes[0x400..0x600], [17; 512]);
}

#[test]
fn short_overlay_sector_stops_at_image_end() {
    use gem5rs::devices::virtio::CowImage;
    use std::io::{Read, Seek, Write};
    let mut disk = CowImage::new([1u8].as_slice().into());
    disk.write_all(&[42]).unwrap();
    disk.rewind().unwrap();
    let mut buf = [0; 2];
    assert_eq!(disk.read(&mut buf).unwrap(), 1);
    assert_eq!(buf, [42, 0]);
    assert_eq!(disk.read(&mut buf).unwrap(), 0);
}
