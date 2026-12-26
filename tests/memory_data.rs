use gem5rs::address::PhysicalAddress;
use gem5rs::clock::Tick;
use gem5rs::memory::{Fault, Operation, ReadData, Request, ResponseResult, Route, System, Target};

#[test]
fn read_data_owns_arbitrary_length_byte_sequences() {
    for length in [0, 1, 4, 8, 16, 17, 31, 32, 4096] {
        let mut source: Vec<_> = (0..length).map(|i| (i % 251) as u8).collect();
        let expected = source.clone();
        let data = ReadData::from(source.as_slice());
        source.fill(0xff);
        assert_eq!(data.as_slice(), expected);
        assert_eq!(data.clone().into_vec(), expected);
        assert_eq!(data.into_vec(), expected);
    }
}

#[test]
fn owned_large_read_data_transfers_its_allocation() {
    let mut bytes = Vec::with_capacity(8192);
    bytes.resize(4096, 0xa5);
    let allocation = bytes.as_ptr();
    let data = ReadData::from(bytes);
    assert_eq!(data.as_ptr(), allocation);
    let bytes = data.into_vec();
    assert_eq!(bytes.as_ptr(), allocation);
    assert_eq!(bytes, vec![0xa5; 4096]);
}

fn ram(base: u64) -> Route {
    Route {
        base,
        target: Target::FixedRam {
            size_bytes: 16,
            latency: 7,
            capacity: 1,
            issue_interval: Tick(4),
            bandwidth: None,
        },
    }
}

#[test]
fn port_announces_current_target_boundaries_in_address_order() {
    let mut system = System::new(vec![3]).unwrap();
    assert!(system.address_ranges(3).unwrap().is_empty());
    assert!(system.address_ranges(4).is_err());
    system.mount(ram(u64::MAX - 15)).unwrap();
    system
        .mount(Route {
            base: 16,
            target: Target::ExitMmio {
                width: 4,
                latency: 2,
            },
        })
        .unwrap();
    system.mount(ram(0)).unwrap();
    assert_eq!(
        system.address_ranges(3).unwrap(),
        [
            PhysicalAddress(0)..=PhysicalAddress(15),
            PhysicalAddress(16)..=PhysicalAddress(19),
            PhysicalAddress(u64::MAX - 15)..=PhysicalAddress(u64::MAX),
        ]
    );
}

fn request(address: u64, operation: Operation) -> Request {
    Request {
        source: 3,
        initiator: Some(3),
        id: 11,
        address: PhysicalAddress(address),
        operation,
        priority: 0,
    }
}

#[test]
fn functional_byte_access_rejects_invalid_spans_before_mutation() {
    let mut system = System::new(vec![3]).unwrap();
    system.mount(ram(0)).unwrap();
    let write = |address, data| request(address, Operation::Write { data });
    assert_eq!(
        system.functional_access(&write(13, vec![1, 2, 3])).unwrap(),
        ResponseResult::WriteAck
    );
    for (address, data, fault) in [
        (14, vec![0; 3], Fault::CrossesRoute),
        (0, vec![], Fault::ZeroSize),
        (u64::MAX, vec![0; 2], Fault::AddressOverflow),
        (16, vec![0], Fault::Unmapped),
    ] {
        assert_eq!(
            system.functional_access(&write(address, data)).unwrap(),
            ResponseResult::Fault(fault)
        );
    }
    assert_eq!(
        system
            .functional_access(&request(13, Operation::Read { size: 3 }))
            .unwrap(),
        ResponseResult::ReadData([1, 2, 3].into())
    );
}

#[test]
fn atomic_mode_returns_latency_without_scheduling_or_executing_isa_atomics() {
    let mut system = System::new(vec![3]).unwrap().with_response_latency(Tick(5));
    system.mount(ram(0)).unwrap();
    system
        .mount(Route {
            base: 16,
            target: Target::ExitMmio {
                width: 4,
                latency: 2,
            },
        })
        .unwrap();
    let write = |address| {
        request(
            address,
            Operation::Write {
                data: vec![1, 2, 3, 4],
            },
        )
    };
    assert_eq!(
        system.atomic_access(&write(4)).unwrap(),
        (ResponseResult::WriteAck, Tick(12))
    );
    assert_eq!(
        system.atomic_access(&write(5)).unwrap(),
        (ResponseResult::Fault(Fault::Misaligned), Tick(0))
    );
    assert!(
        system
            .atomic_access(&request(
                0,
                Operation::CompareExchange {
                    expected: 0,
                    replacement: 1
                }
            ))
            .is_err()
    );
    assert!(system.atomic_access(&write(16)).is_err());
    assert_eq!(
        system
            .atomic_access(&request(4, Operation::Read { size: 4 }))
            .unwrap(),
        (ResponseResult::ReadData([1, 2, 3, 4].into()), Tick(12))
    );
    use gem5rs::memory::{RunLimits, Source, SourceAction, SourceEvent, StopReason};
    struct Idle;
    impl Source for Idle {
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            assert_eq!((at, event), (0, SourceEvent::Wake));
            Vec::new()
        }
    }
    system.add_source(3, 0, Idle).unwrap();
    let result = system
        .run(RunLimits {
            ticks: 100,
            events: 100,
        })
        .unwrap();
    assert_eq!(result.stop, StopReason::Idle);
    assert_eq!(
        (result.events, result.tick, result.stats.accepted),
        (1, 0, 0)
    );
    assert!(result.transactions.is_empty());
}
