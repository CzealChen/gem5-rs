use super::*;
use crate::address::PhysicalAddress;
use crate::memory::{Operation, ResponseResult};

fn configured() -> Machine {
    let mut m = Machine::with_sv39(Sv39Config::default());
    m.pmp.write(0x3b0, u64::MAX);
    m.pmp.write(0x3a0, 0x1f);
    m.mode = Privilege::Supervisor;
    m.mmu.as_mut().unwrap().set_satp(8 << 60 | 1);
    m
}

#[test]
fn concurrent_superpage_fill_replaces_overlapping_small_pages() {
    for kind in [AccessKind::Fetch, AccessKind::Read] {
        let mut m = configured();
        let small = request(0x3000, kind);
        let first = m.translate(small, 0);
        let second = m.translate(request(0, kind), 1);
        let first = pte(&mut m, first, 0x1000, (2 << 10) | 1);
        let first = pte(&mut m, first, 0x2000, (3 << 10) | 1);
        assert!(matches!(
            pte(&mut m, first, 0x3018, 0x4b),
            Translation::Physical(PhysicalAddress(0))
        ));
        assert!(matches!(
            pte(&mut m, second, 0x1000, 0x4b),
            Translation::Physical(PhysicalAddress(0))
        ));
        m.mmu.as_mut().unwrap().fence(Some(VirtualAddress(0)), None);
        assert!(matches!(m.translate(small, 11), Translation::Walk(..)));
    }
}

#[test]
fn canonical_endpoints_of_each_half_and_forbidden_gap() {
    let mut m = configured();
    for va in [0, (1 << 38) - 4, u64::MAX << 38, u64::MAX - 3] {
        let Translation::Walk(walk, ..) = m.translate(request(va, AccessKind::Fetch), 0) else {
            panic!("{va:#x}")
        };
        m.cancel_walk(walk, None, 0);
    }
    for va in [1 << 38, (u64::MAX << 38) - 4] {
        assert!(
            matches!(m.translate(request(va, AccessKind::Fetch), 0), Translation::Fault(Fault {reason: FaultReason::PageFault(AccessKind::Fetch), address: Some(failed), ..}) if failed == va)
        );
    }
}

#[test]
fn misaligned_crossing_accesses_fault_before_the_walk_and_ptw_credits_are_bounded() {
    let edge = 1 << 38;
    let mut registers = [0u64; 32];
    registers[1] = edge - 4;
    let store_double = 1 << 15 | 3 << 12 | 0x23;
    assert!(matches!(crate::riscv::execute(0, store_double, &registers),
        Err(Fault { reason: FaultReason::Misaligned(AccessKind::Write), address: Some(va), .. }) if va == edge - 4));
    assert!(matches!(crate::riscv::fetch_address(edge - 2),
        Err(Fault { reason: FaultReason::Misaligned(AccessKind::Fetch), address: Some(va), .. }) if va == edge - 2));
    let mut m = configured();
    m.mmu.as_mut().unwrap().config.walkers = std::num::NonZeroUsize::MIN;
    let Translation::Walk(walk, ..) = m.translate(request(0, AccessKind::Fetch), 1) else {
        panic!()
    };
    assert!(matches!(
        m.translate(request(4096, AccessKind::Read), 2),
        Translation::Busy
    ));
    m.cancel_walk(walk, None, 3);
    assert!(matches!(
        m.translate(request(4096, AccessKind::Read), 3),
        Translation::Walk(..)
    ));
}

fn request(va: u64, kind: AccessKind) -> TranslationRequest {
    TranslationRequest {
        pc: 0x1000,
        virtual_address: VirtualAddress(va),
        size: 4,
        kind,
        read_modify_write: false,
    }
}

fn pte(m: &mut Machine, step: Translation, address: u64, value: u64) -> Translation {
    let Translation::Walk(walk, PhysicalAddress(actual), Operation::PageTableRead) = step else {
        panic!("expected PTE read, got {step:?}")
    };
    assert_eq!(actual, address);
    m.resume_walk(
        walk,
        &ResponseResult::ReadData(value.to_le_bytes().to_vec().into()),
        10,
    )
}

#[test]
fn three_levels_ad_cas_retries_changed_pte_and_never_installs_an_obsolete_mapping() {
    let mut m = configured();
    let access = request(0x4000_3000, AccessKind::Write);
    let mut step = m.translate(access, 0);
    step = pte(&mut m, step, 0x1008, (2 << 10) | 1);
    step = pte(&mut m, step, 0x2000, (3 << 10) | 1);
    let old = 7 | (0x55 << 10);
    step = pte(&mut m, step, 0x3018, old);
    let Translation::Walk(
        walk,
        PhysicalAddress(0x3018),
        Operation::CompareExchange {
            expected,
            replacement,
        },
    ) = step
    else {
        panic!("{step:?}")
    };
    assert_eq!((expected, replacement), (old, old | 0xc0));
    let new: u64 = 0xc7 | (0x44 << 10);
    step = m.resume_walk(
        walk,
        &ResponseResult::ReadData(new.to_le_bytes().to_vec().into()),
        20,
    );
    step = pte(&mut m, step, 0x1008, (2 << 10) | 1);
    step = pte(&mut m, step, 0x2000, (3 << 10) | 1);
    step = pte(&mut m, step, 0x3018, new);
    assert!(matches!(
        step,
        Translation::Physical(PhysicalAddress(0x44000))
    ));
    assert!(matches!(
        m.translate(access, 21),
        Translation::Physical(PhysicalAddress(0x44000))
    ));
}

#[test]
fn stale_ad_cas_counts_its_physical_write_without_installing_a_translation() {
    let mut m = configured();
    let req = request(0x100, AccessKind::Fetch);
    let step = m.translate(req, 0);
    let Translation::Walk(walk, _, Operation::CompareExchange { expected, .. }) =
        pte(&mut m, step, 0x1000, 9)
    else {
        panic!()
    };
    m.mmu.as_mut().unwrap().fence(None, None);
    let completed = ResponseResult::ReadData(expected.to_le_bytes().to_vec().into());
    assert!(matches!(
        m.resume_walk(walk, &completed, 12),
        Translation::Stale
    ));
    let counters = m.translation_counters().unwrap();
    assert_eq!(
        (
            counters["ptw_ad_updates"],
            counters["ptw_stale"],
            counters["ptw_1g_leaves"]
        ),
        (1, 1, 0)
    );
    assert!(matches!(m.translate(req, 13), Translation::Walk(..)));
}

#[test]
fn sv39_user_superpage_permissions_rechecked_on_hit_and_noncanonical_va_faults() {
    let mut m = configured();
    let va = 0xffff_ffff_8000_0200;
    let access = request(va, AccessKind::Read);
    m.status = SUM | MXR;
    let step = m.translate(access, 0);
    let leaf = (0x40000 << 10) | 0x59;
    assert!(matches!(
        pte(&mut m, step, 0x1ff0, leaf),
        Translation::Physical(PhysicalAddress(0x4000_0200))
    ));
    m.status = SUM;
    assert!(matches!(
        m.translate(access, 1),
        Translation::Fault(Fault {
            reason: FaultReason::PageFault(AccessKind::Read),
            ..
        })
    ));
    m.status = MXR;
    assert!(matches!(m.translate(access, 2), Translation::Fault(_)));
    let noncanonical = request(1 << 38, AccessKind::Read);
    assert!(
        matches!(m.translate(noncanonical, 3), Translation::Fault(Fault{address: Some(a), ..}) if a==1<<38)
    );
    m.mode = Privilege::User;
    assert!(matches!(m.translate(access, 4), Translation::Physical(_)));
}

#[test]
fn fence_asid_and_global_superpage_lifetime_and_stale_walk_completion() {
    let mut m = configured();
    let r = request(0x4000_0080, AccessKind::Fetch);
    let step = m.translate(r, 0);
    assert!(matches!(
        pte(&mut m, step, 0x1008, 0x69),
        Translation::Physical(PhysicalAddress(0x80))
    ));
    m.mmu
        .as_mut()
        .unwrap()
        .fence(Some(r.virtual_address), Some(0));
    assert!(matches!(m.translate(r, 1), Translation::Physical(_)));
    m.mmu.as_mut().unwrap().fence(Some(r.virtual_address), None);
    let Translation::Walk(walk, _, _) = m.translate(r, 2) else {
        panic!()
    };
    m.mmu.as_mut().unwrap().set_satp((8 << 60) | (1 << 44) | 2);
    assert!(matches!(
        m.resume_walk(
            walk,
            &ResponseResult::ReadData(0x69u64.to_le_bytes().to_vec().into()),
            3
        ),
        Translation::Stale
    ));
    assert!(matches!(
        m.translate(r, 4),
        Translation::Walk(_, PhysicalAddress(0x2008), _)
    ));
}

#[test]
fn malformed_walk_responses_release_the_walker_without_entering_a_guest_trap() {
    for kind in [AccessKind::Fetch, AccessKind::Read, AccessKind::Write] {
        for update in [false, true] {
            for response in [
                ResponseResult::WriteAck,
                ResponseResult::ReadData([0; 7].into()),
                ResponseResult::ReadData([0; 9].into()),
            ] {
                let mut m = configured();
                let req = request(0x40, kind);
                let mut step = m.translate(req, 0);
                if update {
                    step = pte(&mut m, step, 0x1000, 0x0f);
                    assert!(matches!(
                        step,
                        Translation::Walk(_, _, Operation::CompareExchange { .. })
                    ));
                }
                let Translation::Walk(walk, ..) = step else {
                    panic!("{step:?}")
                };
                let before = m.snapshot();
                let Translation::Fault(fault) = m.resume_walk(walk, &response, 20) else {
                    panic!("accepted {response:?}")
                };
                assert_eq!(fault.reason, FaultReason::ResponseMismatch(kind));
                assert_eq!(
                    (fault.pc, fault.address),
                    (req.pc, Some(req.virtual_address.0))
                );
                assert_eq!(m.enter(&fault), None);
                assert_eq!(m.snapshot(), before);
                assert!(m.mmu.as_ref().unwrap().checkpoint_ready());
                assert!(matches!(m.translate(req, 21), Translation::Walk(..)));
            }
        }
    }
}

#[test]
fn pte_and_final_physical_failures_report_original_access_type_and_virtual_address() {
    let r = request(0x4000_0040, AccessKind::Write);
    let expected = Fault {
        pc: r.pc,
        reason: FaultReason::AccessFault(r.kind),
        address: Some(r.virtual_address.0),
    };
    let mut m = configured();
    m.pmp.write(0x3b0, 0x1000 >> 2);
    m.pmp.write(0x3a0, 0x0f);
    assert!(matches!(m.translate(r, 0), Translation::Fault(f) if f == expected));
    m.pmp.write(0x3b0, 0x2000 >> 2);
    m.pmp.write(0x3a0, 0x09);
    let step = m.translate(r, 1);
    assert!(matches!(pte(&mut m, step, 0x1008, 0x07), Translation::Fault(f) if f == expected));
    let step = m.translate(r, 2);
    assert!(matches!(pte(&mut m, step, 0x1008, 0xc7), Translation::Fault(f) if f == expected));
    let Translation::Walk(walk, _, _) = m.translate(request(0, AccessKind::Fetch), 3) else {
        panic!()
    };
    let result = m.resume_walk(
        walk,
        &ResponseResult::Fault(crate::memory::Fault::Unmapped),
        5,
    );
    assert!(matches!(
        result,
        Translation::Fault(Fault {
            reason: FaultReason::AccessFault(AccessKind::Fetch),
            address: Some(0),
            ..
        })
    ));
}

#[test]
fn read_only_page_table_distinguishes_disabled_and_denied_ad_updates() {
    for (kind, leaf) in [
        (AccessKind::Fetch, 0x09),
        (AccessKind::Read, 0x03),
        (AccessKind::Write, 0x47),
    ] {
        let mut m = configured();
        m.pmp.write(0x3b0, 0x1008 >> 2);
        m.pmp.write(0x3b1, u64::MAX);
        m.pmp.write(0x3a0, 0x1f19);
        let req = request(0x4000_0040, kind);
        for (env, reason) in [
            (0, FaultReason::PageFault(kind)),
            (sv39::ADUE, FaultReason::AccessFault(kind)),
        ] {
            m.mmu.as_mut().unwrap().menvcfg = env;
            let step = m.translate(req, 10);
            let Translation::Fault(fault) = pte(&mut m, step, 0x1008, leaf) else {
                panic!("expected {reason:?} for {kind:?}")
            };
            assert_eq!(fault.reason, reason);
            assert_eq!(
                (fault.pc, fault.address),
                (req.pc, Some(req.virtual_address.0))
            );
            assert!(m.mmu.as_ref().unwrap().checkpoint_ready());
        }
        let step = m.translate(req, 10);
        assert!(matches!(
            pte(&mut m, step, 0x1008, leaf | 0xc0),
            Translation::Physical(PhysicalAddress(0x40))
        ));
        let stats = m.translation_counters().unwrap();
        assert_eq!(stats["ptw_ad_updates"], 0);
        assert_eq!(stats["ptw_1g_leaves"], 1);
    }
}

#[test]
fn malformed_leaves_pointers_and_disabled_ad_updates_raise_page_fault_without_a_write() {
    for value in [
        0,
        5,
        1 << 54 | 0xc3,
        1 << 63 | 0xc3,
        1 << 10 | 0xc3,
        0x11,
        0x41,
        0x81,
    ] {
        let mut m = configured();
        let req = request(0, AccessKind::Read);
        let step = m.translate(req, 0);
        assert!(matches!(
            pte(&mut m, step, 0x1000, value),
            Translation::Fault(Fault {
                reason: FaultReason::PageFault(AccessKind::Read),
                ..
            })
        ));
    }
    let mut m = configured();
    m.mmu.as_mut().unwrap().menvcfg = 0;
    let step = m.translate(request(0, AccessKind::Read), 0);
    assert!(matches!(
        pte(&mut m, step, 0x1000, 3),
        Translation::Fault(Fault {
            reason: FaultReason::PageFault(AccessKind::Read),
            ..
        })
    ));
}

#[test]
fn asid_fence_preserves_other_roots_and_ancestor_global_mappings() {
    let mut m = configured();
    let r = request(0, AccessKind::Read);
    for asid in [1, 2] {
        m.mmu.as_mut().unwrap().set_satp(8 << 60 | asid << 44 | 1);
        let step = m.translate(r, 0);
        assert!(matches!(
            pte(&mut m, step, 0x1000, (asid << 28) | 0x43),
            Translation::Physical(_)
        ));
    }
    m.mmu.as_mut().unwrap().fence(None, Some(1));
    assert!(matches!(
        m.translate(r, 1),
        Translation::Physical(PhysicalAddress(0x8000_0000))
    ));
    m.mmu.as_mut().unwrap().set_satp(8 << 60 | 1 << 44 | 1);
    let step = m.translate(r, 2);
    let step = pte(&mut m, step, 0x1000, (2 << 10) | 0x21);
    assert!(matches!(
        pte(&mut m, step, 0x2000, 0x43),
        Translation::Physical(PhysicalAddress(0))
    ));
    m.mmu.as_mut().unwrap().fence(None, Some(1));
    m.mmu.as_mut().unwrap().set_satp(8 << 60 | 7 << 44 | 5);
    assert!(matches!(
        m.translate(r, 3),
        Translation::Physical(PhysicalAddress(0))
    ));
}

#[test]
fn cpu_restore_rejects_impossible_sv39_translations() {
    use crate::clock::{CpuClock, Tick};
    use crate::cpu::{ArchState, FiveStageCore};
    use crate::memory::CpuSource;

    let mut machine = configured();
    for kind in [AccessKind::Fetch, AccessKind::Read] {
        let step = machine.translate(request(0, kind), 0);
        assert!(matches!(
            pte(&mut machine, step, 0x1000, 0x4b),
            Translation::Physical(_)
        ));
        let step = machine.translate(request(1 << 30, kind), 10);
        assert!(matches!(
            pte(&mut machine, step, 0x1008, 0x6b),
            Translation::Physical(_)
        ));
        let step = machine.translate(request(u64::MAX << 38, kind), 10);
        let step = pte(&mut machine, step, 0x1800, (2 << 10) | 0x21);
        let flags = if kind == AccessKind::Fetch {
            0x49
        } else {
            0x43
        };
        assert!(matches!(
            pte(&mut machine, step, 0x2000, flags),
            Translation::Physical(_)
        ));
    }
    let mut arch = ArchState::new(0, 0);
    arch.machine = Some(machine);
    let mut cpu = FiveStageCore::new(arch, CpuClock::new(Tick(1)).unwrap());
    let saved = cpu.save_cpu().unwrap();
    cpu.restore_cpu(saved.clone()).unwrap();
    let mut no_execute = saved.clone();
    no_execute["arch"]["machine"]["mmu"]["instruction"][0]["flags"] = 0x43.into();
    assert!(cpu.restore_cpu(no_execute).is_err());
    for tlb in ["instruction", "data"] {
        let mut invalid = saved.clone();
        invalid["arch"]["machine"]["mmu"][tlb][0]["global"] = true.into();
        assert!(cpu.restore_cpu(invalid).is_err(), "{tlb} root inherited G");
        for (field, value) in [
            ("ppn", 1u64),
            ("ppn", 1 << 44),
            ("level", 255),
            ("va_base", 4096),
            ("va_base", 1 << 38),
            ("flags", 0x4a),
            ("flags", 0x0b),
            ("flags", 0x41),
            ("flags", 0x4d),
            ("flags", 0x6b),
        ] {
            let mut invalid = saved.clone();
            invalid["arch"]["machine"]["mmu"][tlb][0][field] = serde_json::Value::from(value);
            assert!(
                cpu.restore_cpu(invalid).is_err(),
                "{tlb} {field}={value:#x}"
            );
            assert_eq!(cpu.save_cpu().unwrap(), saved);
        }
    }
}

#[test]
fn tlb_hits_refresh_recency_without_an_extra_walk() {
    for kind in [AccessKind::Fetch, AccessKind::Read] {
        let mut m = configured();
        let config = &mut m.mmu.as_mut().unwrap().config;
        config.data_entries = std::num::NonZeroUsize::new(2).unwrap();
        config.instruction_entries = config.data_entries;
        for (page, miss) in [
            (0, true),
            (1, true),
            (0, false),
            (2, true),
            (0, false),
            (1, true),
        ] {
            let step = m.translate(request(page << 30, kind), 0);
            let result = if miss {
                pte(&mut m, step, 0x1000 + page * 8, 0x4b)
            } else {
                step
            };
            assert!(
                matches!(result, Translation::Physical(PhysicalAddress(0))),
                "{kind:?} page {page}: {result:?}"
            );
        }
        let stats = m.translation_counters().unwrap();
        assert_eq!(
            (
                stats["ptw_started"],
                stats["ptw_pte_reads"],
                stats["ptw_ticks"]
            ),
            (4, 4, 40)
        );
    }
}
