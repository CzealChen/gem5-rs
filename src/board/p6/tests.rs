use super::*;

fn fixture(memory: Memory) -> (Boot, elf::Image) {
    let boot = Boot {
        disk: None,
        platform: Platform {
            dma: None,
            block: None,
            ram: 0x8000_0000..0x8000_4000,
            devices: [
                (Kind::Uart, 0x1000..0x1100),
                (Kind::Clint, 0x2000..0x3000),
                (Kind::Plic, 0x4000..0x5000),
                (Kind::Finisher, 0x6000..0x7000),
            ],
            reserved: Vec::new(),
            timer_period: NonZeroU64::new(100).unwrap(),
            uart_hz: NonZeroU64::new(3_686_400).unwrap(),
            uart_source: 3,
            plic_sources: 5,
            hart: 0,
        },
        dtb: 0x8000_1000,
        payload_entry: 0x8000_2000,
        rx: vec![],
        rx_after_tx: vec![],
        cpu_period: super::super::performance::MEMORY.cpu_period,
        pio_latency: NonZeroU64::MIN,
        instructions: NonZeroU64::new(18).unwrap(),
        archive: None,
        memory,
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
    (boot, image)
}

fn config_value(memory: Option<serde_json::Value>) -> serde_json::Value {
    let mut value = serde_json::json!({
        "firmware": "firmware.bin",
        "dtb": "board.dtb",
        "payload": {"supervisor_elf": "payload.elf"},
        "events": 1,
        "ticks": 1,
        "instructions": 1,
    });
    if let Some(memory) = memory {
        value["memory"] = memory;
    }
    value
}

fn parse(memory: Option<serde_json::Value>) -> Result<Config, serde_json::Error> {
    serde_json::from_value(config_value(memory))
}

#[test]
fn linux_layout_includes_bss_and_embedded_archive() {
    let mut image = [0_u8; 128];
    image[8..16].copy_from_slice(&0x20_0000_u64.to_le_bytes());
    image[16..24].copy_from_slice(&0x40_0000_u64.to_le_bytes());
    image[48..56].copy_from_slice(b"RISCV\0\0\0");
    image[56..60].copy_from_slice(b"RSC\x05");
    image[72..80].copy_from_slice(b"070701!!");
    let (segment, cpio) = linux(image.into(), Some(b"070701!!"), 0x8000_0000).unwrap();
    assert_eq!(segment.address, 0x8020_0000);
    assert_eq!(segment.zero_fill, 0x40_0000 - 128);
    assert_eq!(cpio, Some(0x8020_0048..0x8020_0050));
    assert!(linux(image.into(), Some(b"070701??"), 0x8000_0000).is_err());
    image[56] = 0;
    assert!(linux(image.into(), Some(b"070701!!"), 0x8000_0000).is_err());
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
    let (boot, image) = fixture(Memory::Fixed {
        latency: NonZeroU64::MIN,
    });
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
                result["boot"]["csr_serialization_ticks"],
                result["layers"]["cpu/cpu"]["csr_serialization_ticks"]
            );
            assert_eq!(
                result["boot"]["recent_traps"][0]["pc"],
                boot.platform.ram.start + 28
            );
        }
    }
}

#[test]
fn native_memory_runs_cpu_cache_and_ram_and_reports_effective_snapshot() {
    let (boot, image) = fixture(Memory::NativeDram { controller: None });
    let graph = super::super::Graph::p6(&boot, PipelineConfig::default(), Sv39Config::default());
    let plan = graph.plan_with_image(Some(image)).unwrap();
    let snapshot: serde_json::Value =
        serde_json::from_str(&graph.snapshot(&plan).unwrap()).unwrap();
    let ram = &snapshot["instances"]["ram"];
    assert_eq!(ram["kind"], "native_dram");
    assert_eq!(ram["controller"]["read_buffer"], 64);
    assert_eq!(ram["controller"]["write_buffer"], 128);
    assert_eq!(ram["controller"]["max_parent_requests"], 192);
    assert_eq!(ram["device"]["aperture_start"], boot.platform.ram.start);
    assert_eq!(ram["device"]["aperture_end"], boot.platform.ram.end);
    assert_eq!(
        ram["device"]["ticks_per_second"],
        super::super::performance::MEMORY.ticks_per_second.get()
    );
    let encoded = super::super::run::run(
        &plan,
        100_000,
        100_000_000,
        false,
        0,
        Some(Execution {
            boot: &boot,
            serial: None,
        }),
    )
    .unwrap();
    let result: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(result["stop_reason"], "instruction_limit");
    assert_eq!(result["stats"]["committed"], 18);
    assert!(result["caches"]["l2"]["misses"].as_u64().unwrap() > 0);
}

#[test]
fn missing_memory_defaults_to_fixed_performance_latency() {
    let config = parse(None).unwrap();
    assert!(matches!(
        config.memory,
        Memory::Fixed { latency }
            if latency == super::super::performance::MEMORY.ram_latency
    ));
}

#[test]
fn memory_selects_fixed_latency_or_native_controller() {
    let fixed = parse(Some(serde_json::json!({"kind": "fixed", "latency": 1234}))).unwrap();
    assert!(matches!(fixed.memory, Memory::Fixed { latency } if latency.get() == 1234));

    let native = parse(Some(serde_json::json!({"kind": "native_dram"}))).unwrap();
    assert!(matches!(
        native.memory,
        Memory::NativeDram { controller: None }
    ));

    let native = parse(Some(serde_json::json!({
        "kind": "native_dram",
        "controller": {
            "read_buffer": 2, "write_buffer": 2,
            "write_low_threshold": 1, "write_high_threshold": 1,
            "min_reads_per_switch": 3, "min_writes_per_switch": 4,
            "max_parent_requests": 8,
            "frontend_latency": 10, "backend_latency": 20
        }
    })))
    .unwrap();
    assert!(matches!(
        native.memory,
        Memory::NativeDram { controller: Some(controller) }
            if controller.frontend_latency.0 == 10
                && controller.backend_latency.0 == 20
                && controller.min_reads_per_switch == 3
                && controller.min_writes_per_switch == 4
    ));
}

#[test]
fn memory_rejects_legacy_and_out_of_place_fields() {
    for memory in [
        serde_json::json!({"kind": "fixed", "controller": {}}),
        serde_json::json!({"kind": "fixed", "size_bytes": 64}),
        serde_json::json!({"kind": "fixed", "ticks_per_second": 1_000_000_000_000u64}),
        serde_json::json!({"kind": "native_dram", "latency": 1}),
        serde_json::json!({"kind": "native_dram", "size_bytes": 64}),
        serde_json::json!({"kind": "native_dram", "ticks_per_second": 1_000_000_000_000u64}),
    ] {
        assert!(parse(Some(memory)).is_err());
    }
    let mut legacy = config_value(None);
    legacy["ram_latency"] = serde_json::json!(50_000);
    assert!(serde_json::from_value::<Config>(legacy).is_err());
}

#[test]
fn invalid_native_controller_is_rejected_by_the_shared_plan() {
    let (mut boot, image) = fixture(Memory::NativeDram { controller: None });
    let mut controller = crate::memory::dram::ControllerSettings::ddr4_2400_8x8(
        super::super::performance::MEMORY.ticks_per_second.get(),
    )
    .unwrap();
    controller.write_low_threshold = controller.write_buffer;
    boot.memory = Memory::NativeDram {
        controller: Some(controller),
    };
    let graph = super::super::Graph::p6(&boot, PipelineConfig::default(), Sv39Config::default());
    let message = graph
        .plan_with_image(Some(image))
        .err()
        .unwrap()
        .to_string();
    assert!(message.contains("write low threshold"), "{message}");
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

#[test]
fn checkpoint_preserves_boot_milestones_traps_and_the_instruction_budget() {
    use crate::board::Outcome;
    use crate::clock::Tick;
    for memory in [
        Memory::Fixed {
            latency: NonZeroU64::MIN,
        },
        Memory::NativeDram { controller: None },
    ] {
        let make = |byte, sector| {
            let (mut boot, image) = fixture(memory);
            boot.rx.push(byte);
            boot.platform.block = Some(BlockDevice {
                registers: 0x8000..0x9000,
                interrupt: 1,
            });
            boot.disk = Some(vec![sector; 512].into());
            boot.instructions = NonZeroU64::new(150).unwrap();
            assemble(boot, image, pipeline(), Sv39Config::default()).unwrap()
        };
        let machine = make(65, 0);
        let mut original = machine.start(false, 10000).unwrap();
        assert!(matches!(
            original.advance(400, Tick(u64::MAX)).unwrap(),
            Outcome::Paused { .. }
        ));
        let Outcome::Paused { events, tick } = original.drain(10000).unwrap() else {
            panic!()
        };
        let saved = original.checkpoint().unwrap();
        assert!(make(66, 0).restore(&saved).is_err());
        assert!(make(65, 1).restore(&saved).is_err());
        let mut restored = make(65, 0).restore(&saved).unwrap();
        assert!(
            matches!(restored.advance(0,tick).unwrap(),Outcome::Paused{events:n,tick:t} if n==events && tick==t)
        );
        let Outcome::Finished(expected) = original.advance(100000, Tick(u64::MAX)).unwrap() else {
            panic!()
        };
        let report: serde_json::Value = serde_json::from_str(&expected).unwrap();
        assert_eq!(report["stats"]["committed"], 150);
        assert_eq!(report["boot"]["milestones"]["firmware"]["retired"], 1);
        assert_eq!(report["boot"]["traps"]["machine"]["2"], 1);
        assert_eq!(
            report["boot"]["csr_serialization_ticks"],
            report["layers"]["cpu/cpu"]["csr_serialization_ticks"]
        );
        let Outcome::Finished(actual) = restored.advance(100000, Tick(u64::MAX)).unwrap() else {
            panic!()
        };
        assert_eq!(actual, expected);
    }
}

#[test]
fn disk_boot_requires_a_matching_virtio_node_and_image() {
    let (mut boot, image) = fixture(Memory::default());
    boot.platform.block = Some(BlockDevice {
        registers: 0x8000..0x9000,
        interrupt: 1,
    });
    assert!(
        assemble(
            boot,
            image,
            PipelineConfig::default(),
            Sv39Config::default()
        )
        .is_err()
    );
    let (mut boot, image) = fixture(Memory::default());
    boot.disk = Some(vec![0; 512].into());
    assert!(
        assemble(
            boot,
            image,
            PipelineConfig::default(),
            Sv39Config::default()
        )
        .is_err()
    );
}

#[test]
fn disk_boot_exposes_virtio_identity_through_cpu_loads() {
    let (mut boot, mut image) = fixture(Memory::default());
    boot.platform.block = Some(BlockDevice {
        registers: 0x8000..0x9000,
        interrupt: 1,
    });
    boot.disk = Some(vec![0; 512].into());
    image.segments[0].data = [
        0x000082b7u32,
        0x0082a303,
        0x00200393,
        0x00731a63,
        0x000062b7,
        0x00005337,
        0x55530313,
        0x0062a023,
        0x0000006f,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let machine = assemble(
        boot,
        image,
        PipelineConfig::default(),
        Sv39Config::default(),
    )
    .unwrap();
    let result = super::super::run::run(
        &machine.plan,
        10000,
        1000000,
        false,
        10000,
        Some(Execution {
            boot: machine.boot.as_deref().unwrap(),
            serial: None,
        }),
    )
    .unwrap();
    let report: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(report["stop_reason"], "exit");
    assert_eq!(report["exit_code"], 0);
}
