use gem5rs::{
    devices::{Kind, Platform},
    memory::*,
    timer::ClockConfig,
};
use std::{cell::RefCell, num::NonZeroU64};

#[test]
fn live_input_and_output_follow_the_same_uart_fifo_and_shift_register() {
    #[derive(Clone, Default)]
    struct Sink(std::rc::Rc<RefCell<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let p = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::MIN,
        },
        10,
        95,
        NonZeroU64::MIN,
        NonZeroU64::new(256).unwrap(),
        vec![],
        vec![],
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let sink = Sink::default();
    p.attach_serial(rx, Box::new(sink.clone()));
    let output = RefCell::default();
    let mut uart = p.target(Kind::Uart, NonZeroU64::MIN, &output);
    tx.send(b'H').unwrap();
    access(&mut uart, 0, 3, write(3, 1));
    access(&mut uart, 0, 0, write(u64::from(b'!'), 1));
    assert!(sink.0.borrow().is_empty());
    assert_eq!(
        access(&mut uart, 1, 0, Operation::Read { size: 1 }),
        u64::from(b'H')
    );
    assert_eq!(*sink.0.borrow(), [b'!']);
}

#[test]
fn a_full_receive_register_backpressures_a_live_host() {
    let p = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::MIN,
        },
        10,
        95,
        NonZeroU64::MIN,
        NonZeroU64::new(256).unwrap(),
        vec![],
        vec![],
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    p.attach_serial(rx, Box::new(std::io::sink()));
    for b in b"abcd" {
        tx.send(*b).unwrap();
    }
    let output = RefCell::default();
    let mut uart = p.target(Kind::Uart, NonZeroU64::MIN, &output);
    let read = Operation::Read { size: 1 };
    access(&mut uart, 0, 3, write(3, 1));
    access(&mut uart, 0, 5, read.clone());
    assert_eq!(access(&mut uart, 10, 5, read.clone()) & 1, 1);
    tx.try_send(b'e').unwrap();
    assert!(matches!(
        tx.try_send(b'f'),
        Err(std::sync::mpsc::TrySendError::Full(_))
    ));
    for (index, byte) in b"abcde".iter().enumerate() {
        let at = 10 + index as u64 * 2;
        if index != 0 {
            p.timer().borrow().interrupts(at - 1);
        }
        assert_eq!(access(&mut uart, at, 0, read.clone()), u64::from(*byte));
    }
}

#[test]
fn uart_line_control_selects_the_transmitted_and_received_data_bits() {
    for format in 0..4 {
        let p = Platform::new(
            ClockConfig::Simulated {
                tick_period: NonZeroU64::MIN,
            },
            10,
            95,
            NonZeroU64::MIN,
            NonZeroU64::new(256).unwrap(),
            vec![0xff],
            vec![],
        )
        .unwrap();
        let output = RefCell::default();
        let mut uart = p.target(Kind::Uart, NonZeroU64::MIN, &output);
        access(&mut uart, 0, 3, write(format, 1));
        access(&mut uart, 0, 0, write(0xff, 1));
        let mask = u8::MAX >> (3 - format);
        assert_eq!(
            access(&mut uart, 1, 0, Operation::Read { size: 1 }),
            u64::from(mask)
        );
        assert_eq!(output.borrow()[0].value, mask);
    }
}

#[test]
fn uart_fifo_trigger_timeout_loopback_modem_delta_and_tx_interrupt_acknowledgement() {
    let platform = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::MIN,
        },
        10,
        95,
        NonZeroU64::MIN,
        NonZeroU64::new(56).unwrap(),
        vec![],
        vec![],
    )
    .unwrap();
    let output = RefCell::default();
    let mut uart = platform.target(Kind::Uart, NonZeroU64::new(2).unwrap(), &output);
    let read = Operation::Read { size: 1 };
    access(&mut uart, 0, 4, write(0x10, 1));
    access(&mut uart, 0, 6, read.clone());
    access(&mut uart, 0, 4, write(0x13, 1));
    assert_eq!(access(&mut uart, 0, 6, read.clone()), 0x33);
    assert_eq!(access(&mut uart, 0, 6, read.clone()), 0x30);
    access(&mut uart, 0, 2, write(0x41, 1));
    access(&mut uart, 0, 1, write(3, 1));
    assert_eq!(access(&mut uart, 0, 2, read.clone()), 0xc2);
    assert_eq!(access(&mut uart, 0, 2, read.clone()), 0xc1);
    access(&mut uart, 1, 0, write(0x0b, 1));
    assert_eq!(access(&mut uart, 1, 2, read.clone()), 0xc2);
    assert_eq!(access(&mut uart, 2, 2, read.clone()), 0xc1);
    assert_eq!(access(&mut uart, 10, 2, read.clone()), 0xc1);
    assert_eq!(access(&mut uart, 11, 2, read.clone()), 0xcc);
    assert_eq!(access(&mut uart, 11, 0, read.clone()), 0x0b);
    assert_eq!(access(&mut uart, 11, 2, read), 0xc1);
    assert!(output.borrow().is_empty());
}

#[test]
fn uart_loopback_ri_edges_set_modem_delta() {
    let platform = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::MIN,
        },
        10,
        95,
        NonZeroU64::MIN,
        NonZeroU64::new(56).unwrap(),
        vec![],
        vec![],
    )
    .unwrap();
    let output = RefCell::default();
    let mut uart = platform.target(Kind::Uart, NonZeroU64::new(2).unwrap(), &output);
    let read = Operation::Read { size: 1 };
    access(&mut uart, 0, 4, write(0x10, 1));
    access(&mut uart, 0, 6, read.clone());
    access(&mut uart, 0, 4, write(0x14, 1));
    assert_eq!(access(&mut uart, 0, 6, read.clone()), 0x44);
    access(&mut uart, 0, 4, write(0x10, 1));
    assert_eq!(access(&mut uart, 0, 6, read), 0x04);
}

#[test]
fn uart_deadlines_preserve_the_last_tick_and_reject_later_completions() {
    for (start, frames, delivered) in [(u64::MAX - 1, 1, 1), (u64::MAX, 1, 0), (u64::MAX - 1, 2, 1)]
    {
        let platform = Platform::new(
            ClockConfig::Simulated {
                tick_period: NonZeroU64::MIN,
            },
            1,
            1,
            NonZeroU64::MIN,
            NonZeroU64::new(256).unwrap(),
            vec![],
            vec![],
        )
        .unwrap();
        let output = RefCell::default();
        let mut uart = platform.target(Kind::Uart, NonZeroU64::MIN, &output);
        for _ in 0..frames {
            access(&mut uart, start, 0, write(1, 1));
        }
        let result = platform.flush_console(u64::MAX, &output);
        assert_eq!(output.borrow().len(), delivered);
        if delivered == frames {
            result.unwrap();
            assert_eq!(output.borrow()[0].at, u64::MAX);
        } else {
            assert!(result.unwrap_err().contains("UART"));
            assert_eq!(
                access(&mut uart, u64::MAX, 5, Operation::Read { size: 1 }) & 0x40,
                0
            );
        }
    }
}

#[test]
fn uart_receive_timeout_beyond_last_tick_is_not_an_immediate_interrupt() {
    let platform = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::MIN,
        },
        1,
        1,
        NonZeroU64::MIN,
        NonZeroU64::new(256).unwrap(),
        vec![],
        vec![],
    )
    .unwrap();
    let output = RefCell::default();
    let mut uart = platform.target(Kind::Uart, NonZeroU64::MIN, &output);
    for (register, value) in [(4, 0x10), (2, 0x41), (1, 1), (0, 7)] {
        access(&mut uart, u64::MAX - 1, register, write(value, 1));
    }
    assert_eq!(
        access(&mut uart, u64::MAX, 2, Operation::Read { size: 1 }),
        0xc1
    );
    assert!(
        platform
            .flush_console(u64::MAX, &output)
            .unwrap_err()
            .contains("UART")
    );
    assert_eq!(
        access(&mut uart, u64::MAX, 0, Operation::Read { size: 1 }),
        7
    );
    platform.flush_console(u64::MAX, &output).unwrap();
}

#[test]
fn uart_rejects_an_input_frame_longer_than_the_tick_domain() {
    let platform = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::MIN,
        },
        1,
        1,
        NonZeroU64::MAX,
        NonZeroU64::MIN,
        vec![1],
        vec![],
    );
    assert!(platform.is_err_and(|error| error.contains("UART")));
}

#[test]
fn serial_shift_obeys_dlab_and_dt_clock_independently_of_pio_latency() {
    let p = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::new(100).unwrap(),
        },
        10,
        95,
        NonZeroU64::new(1_000_000_000).unwrap(),
        NonZeroU64::new(3_686_400).unwrap(),
        vec![],
        vec![],
    )
    .unwrap();
    let output = RefCell::default();
    let mut uart = p.target(Kind::Uart, NonZeroU64::new(3).unwrap(), &output);
    for (reg, byte) in [(3, 0x83), (0, 2), (1, 0), (3, 3), (2, 1)] {
        access(&mut uart, 0, reg, write(byte, 1));
    }
    for (at, byte) in [(10, b'A'), (11, b'B'), (12, b'C')] {
        access(&mut uart, at, 0, write(u64::from(byte), 1));
    }
    let frame = 86_806;
    assert_eq!(
        access(&mut uart, 10 + frame - 1, 5, Operation::Read { size: 1 }) & 0x60,
        0
    );
    assert!(output.borrow().is_empty());
    assert_eq!(
        access(&mut uart, 10 + frame * 2, 5, Operation::Read { size: 1 }) & 0x60,
        0x20
    );
    assert_eq!(
        access(&mut uart, 10 + frame * 3, 5, Operation::Read { size: 1 }) & 0x60,
        0x60
    );
    assert_eq!(
        output
            .borrow()
            .iter()
            .map(|b| (b.at, b.value))
            .collect::<Vec<_>>(),
        [
            (10 + frame, b'A'),
            (10 + frame * 2, b'B'),
            (10 + frame * 3, b'C')
        ]
    );
}

fn access(
    target: &mut impl gem5rs::memory::FixedDevice,
    at: u64,
    offset: usize,
    op: Operation,
) -> u64 {
    let request = Request {
        source: 0,
        initiator: Some(0),
        id: 1,
        address: gem5rs::address::PhysicalAddress(offset as u64),
        operation: op,
        priority: 0,
    };
    assert_eq!(target.select_lane(offset, &request), Ok(0));
    match target.complete(gem5rs::clock::Tick(at), offset, &request) {
        TargetCompletion::Respond(ResponseResult::ReadData(data)) => {
            let mut bytes = [0; 8];
            bytes[..data.len()].copy_from_slice(&data);
            u64::from_le_bytes(bytes)
        }
        TargetCompletion::Respond(ResponseResult::WriteAck) => 0,
        TargetCompletion::Exit(code) => code,
        _ => panic!("unexpected MMIO result"),
    }
}

fn write(value: u64, size: usize) -> Operation {
    Operation::Write {
        data: value.to_le_bytes()[..size].to_vec(),
    }
}

#[test]
fn uart_feeds_plic_gateway_and_level_reasserts_after_completion() {
    let p = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::new(10).unwrap(),
        },
        10,
        95,
        NonZeroU64::MIN,
        NonZeroU64::new(256).unwrap(),
        b"ok".to_vec(),
        b"> ".to_vec(),
    )
    .unwrap();
    let out = RefCell::new(Vec::new());
    let mut uart = p.target(Kind::Uart, NonZeroU64::MIN, &out);
    let mut plic = p.target(Kind::Plic, NonZeroU64::MIN, &out);
    access(&mut uart, 0, 3, write(3, 1));
    let byte = Operation::Read { size: 1 };
    let word = Operation::Read { size: 4 };
    access(&mut plic, 0, 10 * 4, write(3, 4));
    access(&mut plic, 0, 0x2080, write(1 << 10, 4));
    access(&mut uart, 1, 1, write(1, 1));
    access(&mut uart, 2, 0, write(b'>' as u64, 1));
    assert_eq!(access(&mut uart, 2, 5, byte.clone()) & 1, 0);
    access(&mut uart, 3, 0, write(b' ' as u64, 1));
    assert_eq!(access(&mut uart, 3, 5, byte.clone()) & 1, 0);
    access(&mut plic, 3, 0x201000, write(3, 4));
    assert_eq!(p.timer().borrow().interrupts(3), 0);
    assert_eq!(access(&mut uart, 5, 5, byte.clone()) & 1, 1);
    access(&mut plic, 5, 0x201000, write(2, 4));
    assert_eq!(p.timer().borrow().interrupts(5), 1 << 9);
    assert_eq!(access(&mut plic, 5, 0x201004, word.clone()), 10);
    assert_eq!(p.timer().borrow().interrupts(5), 0);
    access(&mut plic, 6, 0x201004, write(10, 4));
    assert_eq!(access(&mut plic, 7, 0x201004, word), 10);
    assert_eq!(access(&mut uart, 8, 0, byte.clone()), b'o' as u64);
    assert_eq!(access(&mut uart, 9, 0, byte), b'k' as u64);
    access(&mut plic, 10, 0x201004, write(10, 4));
    assert_eq!(p.timer().borrow().interrupts(10), 0);
    assert_eq!(
        out.borrow().iter().map(|b| b.value).collect::<Vec<_>>(),
        b"> "
    );
}

#[test]
fn clint_partial_access_software_interrupt_and_finisher_codes() {
    let p = Platform::new(
        ClockConfig::Simulated {
            tick_period: NonZeroU64::new(10).unwrap(),
        },
        10,
        95,
        NonZeroU64::MIN,
        NonZeroU64::MIN,
        vec![],
        vec![],
    )
    .unwrap();
    let out = RefCell::default();
    let mut clint = p.target(Kind::Clint, NonZeroU64::MIN, &out);
    access(&mut clint, 0, 0, write(1, 4));
    access(&mut clint, 0, 0x4004, write(0, 4));
    access(&mut clint, 0, 0x4000, write(25, 4));
    assert_eq!(p.timer().borrow().interrupts(249), 1 << 3);
    assert_eq!(p.timer().borrow().interrupts(250), (1 << 3) | (1 << 7));
    access(&mut clint, 250, 0, write(0, 4));
    assert_eq!(
        access(&mut clint, 258, 0xbff8, Operation::Read { size: 8 }),
        25
    );
    access(&mut clint, 260, 0xbff8, write(1, 8));
    assert_eq!(p.timer().borrow().interrupts(260), 0);
    assert_eq!(
        access(&mut clint, 280, 0xbff8, Operation::Read { size: 4 }),
        3
    );
    let mut fin = p.target(Kind::Finisher, NonZeroU64::MIN, &out);
    assert_eq!(access(&mut fin, 0, 0, write(0x0003_3333, 4)), 3);
    assert_eq!(access(&mut fin, 0, 0, write(0x5555, 4)), 0);
}
