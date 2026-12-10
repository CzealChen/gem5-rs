use super::*;

#[test]
fn linux_layout_includes_bss_and_embedded_archive() {
    let mut image = [0_u8; 128];
    image[8..16].copy_from_slice(&0x20_0000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&0x40_0000_u64.to_le_bytes());
    image[48..56].copy_from_slice(b"RISCV\0\0\0");
    image[56..60].copy_from_slice(b"RSC\x05");
    image[72..80].copy_from_slice(b"070701!!");
    let (segment, cpio) = linux(image.into(), b"070701!!", 0x8000_0000).unwrap();
    assert_eq!(segment.address, 0x8020_0000);
    assert_eq!(segment.zero_fill, 0x40_0000 - 128);
    assert_eq!(cpio, 0x8020_0048..0x8020_0050);
    assert!(linux(image.into(), b"070701??", 0x8000_0000).is_err());
    image[56] = 0;
    assert!(linux(image.into(), b"070701!!", 0x8000_0000).is_err());
}

#[test]
fn disjoint_footprints_must_fit_in_ram() {
    assert!(check_ranges(&(128..1024), &[128..256, 256..400, 512..1024], &[]).is_ok());
    assert!(check_ranges(&(128..1024), &[128..257, 256..400], &[]).is_err());
    assert!(check_ranges(&(128..1024), &[0..129, 500..1024], &[]).is_err());
    assert!(check_ranges(&(128..1024), &[128..256, 1024..1025], &[]).is_err());
    assert!(check_ranges(&(128..1024), &[128..192, 256..400], &[399..500, 720..740]).is_err());
    assert!(check_ranges(&(128..1024), &[128..192, 256..400], &[400..500, 720..740]).is_ok());
}

#[test]
fn boot_registers_and_standard_isa_apply_under_all_three_limits() {
    let boot = Boot {
        platform: Platform {
            ram: 0x8000_0000..0x8000_4000,
            devices: [
                (Kind::Uart, 0x1000..0x1100),
                (Kind::Clint, 0x2000..0x3000),
                (Kind::Plic, 0x4000..0x5000),
                (Kind::Finisher, 0x6000..0x7000),
            ],
            reserved: Vec::new(),
            timebase: NonZeroU64::new(10_000_000).unwrap(),
            uart_hz: NonZeroU64::new(3_686_400).unwrap(),
            uart_source: 3,
            plic_sources: 5,
            hart: 0,
        },
        dtb: 0x8000_1000,
        payload_entry: 0x8000_2000,
        rx: vec![],
        rx_after_tx: vec![],
        tick_period: 100,
        cpu_period: super::super::performance::MEMORY.cpu_period,
        ram_latency: NonZeroU64::MIN,
        ramulator: None,
        pio_latency: NonZeroU64::MIN,
        instructions: NonZeroU64::new(18).unwrap(),
        archive: None,
    };
    let instructions = [
        0x00000297,
        0x02428293,
        0x30529073,
        0x00051363,
        0x00001297,
        0xff028293,
        0x00559663,
        crate::m5::Operation::Exit.instruction(),
        0x00100073,
        0x0000006f,
    ];
    let image = elf::Image {
        entry: boot.platform.ram.start,
        stack: 0..0,
        segments: vec![elf::Segment {
            address: boot.platform.ram.start,
            data: instructions
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect(),
            zero_fill: 0,
        }],
    };
    let graph = super::super::Graph::p6(&boot, PipelineConfig::default(), Sv39Config::default());
    let plan = graph.plan_with_image(Some(image)).unwrap();
    let snapshot: serde_json::Value =
        serde_json::from_str(&graph.snapshot(&plan).unwrap()).unwrap();
    assert_eq!(snapshot["instances"]["uart"]["device"], "uart");
    assert_eq!(plan.caches.len(), 3);
    for (events, ticks, reason) in [
        (2, 1000, "event_limit"),
        (1000, 2, "tick_limit"),
        (10000, 1000000, "instruction_limit"),
    ] {
        let encoded = super::super::run::run(
            &plan,
            events,
            ticks,
            false,
            0,
            Some(Execution {
                boot: &boot,
                serial: None,
            }),
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(result["stop_reason"], reason);
        assert!(result["stats"]["events"].as_u64().unwrap() <= events);
        assert!(result["final_tick"].as_u64().unwrap() <= ticks);
        if reason == "instruction_limit" {
            assert_eq!(result["stats"]["committed"], 18);
            assert!(result["caches"]["icache"]["hits"].as_u64().unwrap() > 0);
            assert!(result["caches"]["l2"]["misses"].as_u64().unwrap() > 0);
            assert_eq!(result["boot"]["traps"]["machine"]["2"], 1);
            assert_eq!(
                result["boot"]["recent_traps"][0]["pc"],
                boot.platform.ram.start + 28
            );
        }
    }
}

#[test]
fn uart_requires_unshifted_byte_registers() {
    let mut uart = device_tree::Node {
        name: "serial".into(),
        props: vec![],
        children: vec![],
    };
    assert!(Platform::validate_uart(&uart).is_ok());
    for (property, value) in [("reg-shift", 2_u32), ("reg-io-width", 4)] {
        uart.props = vec![(property.into(), value.to_be_bytes().into())];
        assert!(Platform::validate_uart(&uart).is_err());
    }
}
