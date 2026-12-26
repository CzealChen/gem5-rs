import json
from collections.abc import Mapping, Sequence
from typing import Literal, get_args

from ._native import OUT_OF_ORDER_BUCKETS
from ._types import (
    AccessKind,
    Address,
    CacheStatistics,
    Commit,
    CommitSlotName,
    ConsoleByte,
    CpuStatistics,
    CycleHistogram,
    DifftestStatistics,
    DramStatistics,
    Fault,
    HopStatistics,
    InterconnectCounters,
    InterconnectStatistics,
    LayerStatistics,
    NativeDramStatistics,
    ObservedByte,
    OccupancyBucket,
    OperandStatistics,
    OutOfOrderStatistics,
    PipelineStatistics,
    PortStatistics,
    Region,
    RegisterWrite,
    RunFailure,
    RunResult,
    StageStatistics,
    Statistics,
    StopReason,
    TargetStatistics,
    Tick,
    Transaction,
    TransactionState,
    TranslationStatistics,
    TransportStatistics,
)


def _cache(value: object) -> CacheStatistics:
    r = _record(value)
    return CacheStatistics(
        accepted=_uint(r["accepted"]),
        rejected=_uint(r["rejected"]),
        occupied_ticks=_uint(r["occupied_ticks"]),
        hits=_uint(r["hits"]),
        misses=_uint(r["misses"]),
        bypasses=_uint(r["bypasses"]),
        write_allocations=_uint(r["write_allocations"]),
        writebacks=_uint(r["writebacks"]),
        fill_bytes=_uint(r["fill_bytes"]),
        writeback_bytes=_uint(r["writeback_bytes"]),
        responses=_uint(r["responses"]),
        retries=_uint(r["retries"]),
        merged=_uint(r["merged"]),
        mshr_full=_uint(r["mshr_full"]),
        target_list_full=_uint(r["target_list_full"]),
        reserved_way_stalls=_uint(r["reserved_way_stalls"]),
        writeback_full=_uint(r["writeback_full"]),
        writeback_conflicts=_uint(r["writeback_conflicts"]),
        prefetches=_uint(r["prefetches"]),
        prefetch_hits=_uint(r["prefetch_hits"]),
        prefetch_merges=_uint(r["prefetch_merges"]),
        prefetch_unused=_uint(r["prefetch_unused"]),
        tag_accesses=_uint(r["tag_accesses"]),
        data_accesses=_uint(r["data_accesses"]),
        tag_wait_ticks=_uint(r["tag_wait_ticks"]),
        data_wait_ticks=_uint(r["data_wait_ticks"]),
    )


def _observed(value: object) -> ObservedByte:
    address, backing, coherent = _items(value)
    return ObservedByte(
        address=Address(_uint(address)),
        backing=_uint(backing, 255),
        coherent=_uint(coherent, 255),
    )


def _record(value: object) -> Mapping[object, object]:
    if not isinstance(value, dict):
        raise ValueError("Native result: expected an object")
    return value


def _items(value: object) -> Sequence[object]:
    if not isinstance(value, list):
        raise ValueError("Native result: expected an array")
    return value


def _uint(value: object, maximum: int = (1 << 64) - 1) -> int:
    if (
        not isinstance(value, int)
        or isinstance(value, bool)
        or not 0 <= value <= maximum
    ):
        raise ValueError(f"Native result: expected an integer between 0 and {maximum}")
    return value


def _text(value: object) -> str:
    if not isinstance(value, str):
        raise ValueError("Native result: expected a string")
    return value


def _address(value: object) -> Address | None:
    return None if value is None else Address(_uint(value))


def _fault(value: object) -> Fault | None:
    if value is None:
        return None
    fault = _record(value)
    return Fault(
        reason=_text(fault["reason"]),
        pc=_address(fault["pc"]),
        addr=_address(fault["addr"]),
    )


def _failure(value: object) -> RunFailure | None:
    if value is None:
        return None
    error = _record(value)
    return RunFailure(
        component=_text(error["component"]),
        source=_uint(error["source"]),
        id=_uint(error["id"]),
        address=Address(_uint(error["address"])),
        writeback_address=_address(error["writeback_address"]),
        message=_text(error["message"]),
    )


def _transaction(value: object) -> Transaction:
    tx = _record(value)
    data = tx["data"]
    fault = tx["fault"]
    merged_into = None
    if tx.get("merged_into") is not None:
        source, request_id = _items(tx["merged_into"])
        merged_into = (_text(source), _uint(request_id))
    return Transaction(
        merged_into=merged_into,
        parent_source=None
        if tx.get("parent_source") is None
        else _text(tx["parent_source"]),
        parent_id=None if tx["parent_id"] is None else _uint(tx["parent_id"]),
        withdrawn_at=None
        if tx["withdrawn_at"] is None
        else Tick(_uint(tx["withdrawn_at"])),
        id=_uint(tx["id"]),
        source=_text(tx["source"]),
        addr=Address(_uint(tx["addr"])),
        kind=AccessKind(_text(tx["kind"])),
        size_bytes=_uint(tx["size_bytes"]),
        state=TransactionState(_text(tx["state"])),
        arrived_at=Tick(_uint(tx["arrived_at"])),
        attempts=tuple(Tick(_uint(at)) for at in _items(tx["attempts"])),
        retries=tuple(Tick(_uint(at)) for at in _items(tx["retries"])),
        accepted_at=None
        if tx["accepted_at"] is None
        else Tick(_uint(tx["accepted_at"])),
        completed_at=None
        if tx["completed_at"] is None
        else Tick(_uint(tx["completed_at"])),
        delivered_at=None
        if tx["delivered_at"] is None
        else Tick(_uint(tx["delivered_at"])),
        data=None if data is None else bytes(_uint(byte, 255) for byte in _items(data)),
        fault=None if fault is None else _text(fault),
    )


def _writeback(value: object) -> RegisterWrite | None:
    if value is None:
        return None
    write = _record(value)
    return RegisterWrite(
        register=_uint(write["register"], 31), value=_uint(write["value"])
    )


def _commit(value: object) -> Commit:
    step = _record(value)
    return Commit(
        at=Tick(_uint(step["at"])),
        pc=Address(_uint(step["pc"])),
        instruction=_uint(step["instruction"], (1 << 32) - 1),
        writeback=_writeback(step["writeback"]),
    )


def _statistics(value: object) -> Statistics:
    stats = _record(value)
    return Statistics(
        events=_uint(stats["events"]),
        accepted=_uint(stats["accepted"]),
        rejected=_uint(stats["rejected"]),
        retries=_uint(stats["retries"]),
        fetches=_uint(stats["fetches"]),
        reads=_uint(stats["reads"]),
        writes=_uint(stats["writes"]),
        committed=_uint(stats["committed"]),
        timer_interrupts=_uint(stats.get("timer_interrupts", 0)),
    )


def _interconnect(value: object) -> InterconnectStatistics:
    stats = _record(value)
    return InterconnectStatistics(
        accepted=_uint(stats["accepted"]),
        rejected=_uint(stats["rejected"]),
        retries=_uint(stats["retries"]),
        forwarded=_uint(stats["forwarded"]),
        responses=_uint(stats["responses"]),
        request_bytes=_uint(stats["request_bytes"]),
        response_bytes=_uint(stats["response_bytes"]),
        peak_occupied=_uint(stats["peak_occupied"]),
        capacity_wait_ticks=_uint(stats["capacity_wait_ticks"]),
        request_wait_ticks=_uint(stats["request_wait_ticks"]),
        response_wait_ticks=_uint(stats["response_wait_ticks"]),
        forward_ticks=_uint(stats["forward_ticks"]),
        round_trip_ticks=_uint(stats["round_trip_ticks"]),
    )


def _pipeline(stats: Mapping[str, int]) -> PipelineStatistics | None:
    if "pipeline.edges" not in stats:
        return None
    stages: dict[Literal["if", "id", "ex", "mem", "wb"], StageStatistics] = {}
    for stage in ("if", "id", "ex", "mem", "wb"):
        stages[stage] = StageStatistics(
            **{
                field: stats[f"pipeline.stage.{stage}.{field}"]
                for field in (
                    "valid",
                    "idle",
                    "advanced",
                    "blocked",
                    "waiting",
                    "flushed",
                )
            }
        )
    bypass: dict[
        Literal["mem_alu", "mem_load", "wb_alu", "wb_load"], OperandStatistics
    ] = {}
    for origin in ("mem_alu", "mem_load", "wb_alu", "wb_load"):
        bypass[origin] = OperandStatistics(
            **{
                field: stats[f"pipeline.bypass.{origin}.{field}"]
                for field in (
                    "alu_rs1",
                    "alu_rs2",
                    "load_address",
                    "store_address",
                    "store_data",
                    "branch_rs1",
                    "branch_rs2",
                    "jalr_target",
                )
            }
        )
    histograms = {
        name: CycleHistogram(
            buckets={
                bucket: stats[f"pipeline.{name}.{bucket}"]
                for bucket in (
                    "1",
                    "2",
                    "3",
                    "4",
                    "5_8",
                    "9_16",
                    "17_32",
                    "33_64",
                    "65_plus",
                )
            },
            total_cycles=stats[f"pipeline.{name}_cycles"],
        )
        for name in ("commit_gap", "recovery", "store_completion", "load_completion")
    }
    occupancy_buckets: tuple[OccupancyBucket, ...] = get_args(OccupancyBucket)
    commit_slots: tuple[CommitSlotName, ...] = get_args(CommitSlotName)
    return PipelineStatistics(
        edges=stats["pipeline.edges"],
        stages=stages,
        bypass=bypass,
        commit_gap=histograms["commit_gap"],
        recovery=histograms["recovery"],
        store_completion=histograms["store_completion"],
        load_completion=histograms["load_completion"],
        load_completed=stats["pipeline.load_completed"],
        load_completion_ticks=Tick(stats["pipeline.load_completion_ticks"]),
        store_completion_ticks=Tick(stats["pipeline.store_completion_ticks"]),
        store_occupancy={
            bucket: stats[f"pipeline.store_occupancy.{bucket}"]
            for bucket in occupancy_buckets
        },
        fetch_requests={
            bucket: stats[f"pipeline.fetch_requests.{bucket}"]
            for bucket in occupancy_buckets
        },
        fetch_slots={
            bucket: stats[f"pipeline.fetch_slots.{bucket}"]
            for bucket in occupancy_buckets
        },
        fetch_stale={
            bucket: stats[f"pipeline.fetch_stale.{bucket}"]
            for bucket in occupancy_buckets
        },
        commit_slots={
            bucket: stats[f"pipeline.commit_slots.{bucket}"] for bucket in commit_slots
        },
        **{
            field: stats[f"pipeline.{field}"]
            for field in (
                "predictions",
                "btb_hits",
                "ras_predictions",
                "ras_errors",
                "direction_errors",
                "target_errors",
                "store_retired",
                "store_completed",
                "store_forwarded",
                "store_full_cycles",
                "store_partial_wait_cycles",
                "store_lookup_started",
                "store_lookup_wait_cycles",
                "store_order_wait_cycles",
                "wrong_path_fetches",
                "fetch_request_full_cycles",
                "fetch_buffer_full_cycles",
                "fetch_stale_cycles",
                "fetch_empty_cycles",
                "fetch_interval_wait_cycles",
                "fetch_target_wait_cycles",
                "execution_serialized_cycles",
                "store_pending_forwarded",
                "load_ready_blocked",
                "load_dependency_wait",
                "conditional_branches",
                "conditional_redirects",
                "jal",
                "jalr",
                "recovery_started",
                "recovery_completed",
            )
        },
    )


def _ooo_histogram(stats: Mapping[str, int], name: str) -> CycleHistogram:
    buckets = {bucket: stats[f"ooo.{name}.{bucket}"] for bucket in OUT_OF_ORDER_BUCKETS}
    cycles = stats[f"ooo.{name}_cycles"]
    if cycles != stats["ooo.cycles"] or sum(buckets.values()) != cycles:
        raise ValueError(f"inconsistent sample count for ooo.{name}")
    return CycleHistogram(buckets=buckets, total_cycles=cycles)


def _out_of_order(stats: Mapping[str, int]) -> OutOfOrderStatistics | None:
    if "ooo.cycles" not in stats:
        return None
    return OutOfOrderStatistics(
        cycles=stats["ooo.cycles"],
        dispatched=stats["ooo.dispatched"],
        committed=stats["ooo.committed"],
        branch_redirects=stats["ooo.branch_redirects"],
        trap_wait_cycles=stats["ooo.trap_wait_cycles"],
        fetch_trap_wait_cycles=stats["ooo.fetch_trap_wait_cycles"],
        squash_cycles=stats["ooo.squash_cycles"],
        squashed=stats["ooo.squashed"],
        rob_full_cycles=stats["ooo.rob_full_cycles"],
        issue_queue_full_cycles=stats["ooo.issue_queue_full_cycles"],
        load_queue_full_cycles=stats["ooo.load_queue_full_cycles"],
        store_queue_full_cycles=stats["ooo.store_queue_full_cycles"],
        physical_register_full_cycles=stats["ooo.physical_register_full_cycles"],
        fetch_wait_cycles=stats["ooo.fetch_wait_cycles"],
        fetch_walk_wait_cycles=stats["ooo.fetch_walk_wait_cycles"],
        fetch_lookup_wait_cycles=stats["ooo.fetch_lookup_wait_cycles"],
        fetch_paused_cycles=stats["ooo.fetch_paused_cycles"],
        fetch_queue_full_cycles=stats["ooo.fetch_queue_full_cycles"],
        serializing_cycles=stats["ooo.serializing_cycles"],
        fetch_queue_empty_cycles=stats["ooo.fetch_queue_empty_cycles"],
        issue_idle_cycles=stats["ooo.issue_idle_cycles"],
        issue_stalled_cycles=stats["ooo.issue_stalled_cycles"],
        memory_order_wait_events=stats["ooo.memory_order_wait_events"],
        memory_order_violations=stats["ooo.memory_order_violations"],
        fu_wait_events=stats["ooo.fu_wait_events"],
        writeback_stalled_cycles=stats["ooo.writeback_stalled_cycles"],
        store_set_predictions=stats["ooo.store_set_predictions"],
        store_set_wait_events=stats["ooo.store_set_wait_events"],
        store_buffer_wait_events=stats["ooo.store_buffer_wait_events"],
        load_forwarded=stats["ooo.load_forwarded"],
        loads_sent=stats["ooo.loads_sent"],
        loads_completed=stats["ooo.loads_completed"],
        fetched=stats["ooo.fetched"],
        invalidated=stats["ooo.invalidated"],
        restart_wait_cycles=stats["ooo.restart_wait_cycles"],
        loads_cancelled=stats["ooo.loads_cancelled"],
        alu_unit_cycles=stats["ooo.alu_unit_cycles"],
        multiply_divide_unit_cycles=stats["ooo.multiply_divide_unit_cycles"],
        memory_unit_cycles=stats["ooo.memory_unit_cycles"],
        decoded=stats["ooo.decoded"],
        iew_dispatched=stats["ooo.iew_dispatched"],
        issued=stats["ooo.issued"],
        writebacks=stats["ooo.writebacks"],
        decode_blocked_cycles=stats["ooo.decode_blocked_cycles"],
        dispatch_full_cycles=stats["ooo.dispatch_full_cycles"],
        commit_wait_cycles=stats["ooo.commit_wait_cycles"],
        stores_committed=stats["ooo.stores_committed"],
        store_writes_sent=stats["ooo.store_writes_sent"],
        store_writes_completed=stats["ooo.store_writes_completed"],
        rob_occupancy=_ooo_histogram(stats, "rob_occupancy"),
        issue_queue_occupancy=_ooo_histogram(stats, "issue_queue_occupancy"),
        load_queue_occupancy=_ooo_histogram(stats, "load_queue_occupancy"),
        store_queue_occupancy=_ooo_histogram(stats, "store_queue_occupancy"),
        store_buffer_occupancy=_ooo_histogram(stats, "store_buffer_occupancy"),
        fetch_queue_occupancy=_ooo_histogram(stats, "fetch_queue_occupancy"),
    )


def _layers(value: object) -> LayerStatistics:
    layers = LayerStatistics()
    for raw_name, raw_stats in _record(value).items():
        kind, _, name = _text(raw_name).partition("/")
        stats = {_text(k): _uint(v) for k, v in _record(raw_stats).items()}
        if kind == "port":
            layers.ports[name] = PortStatistics(
                first_attempts=stats["first_attempts"],
                retries=stats["retries"],
                rejected=stats["rejected"],
                accepted=stats["accepted"],
                responses=stats["responses"],
                submitted=stats["submitted"],
                withdrawn=stats["withdrawn"],
                completed=stats["completed"],
                delivered=stats["delivered"],
                invalidated=stats["invalidated"],
                late_responses=stats["late_responses"],
                pending_begin=stats["pending_begin"],
                pending_end=stats["pending_end"],
                inflight_begin=stats["inflight_begin"],
                inflight_end=stats["inflight_end"],
                returning_begin=stats["returning_begin"],
                returning_end=stats["returning_end"],
                response_rejected=stats["response_rejected"],
                response_retries=stats["response_retries"],
                admission_ticks=Tick(stats["admission_ticks"]),
                service_ticks=Tick(stats["service_ticks"]),
                delivery_ticks=Tick(stats["delivery_ticks"]),
            )
        elif kind == "hop":
            layers.hops[name] = HopStatistics(**stats)
        elif kind == "cpu":
            layers.cpus[name] = CpuStatistics(
                fetch_stall_ticks=Tick(stats["fetch_stall_ticks"]),
                data_stall_ticks=Tick(stats["data_stall_ticks"]),
                load_use_stall_ticks=Tick(stats["load_use_stall_ticks"]),
                control_stall_ticks=Tick(stats["control_stall_ticks"]),
                arithmetic_stall_ticks=Tick(stats["arithmetic_stall_ticks"]),
                csr_serialization_ticks=Tick(stats["csr_serialization_ticks"]),
                branches=stats["branches"],
                redirects=stats["redirects"],
                discarded_fetches=stats["discarded_fetches"],
                instruction_syncs=stats["instruction_syncs"],
                instruction_sync_completed=stats["instruction_sync_completed"],
                instruction_sync_ticks=Tick(stats["instruction_sync_ticks"]),
                wfi_wait_ticks=Tick(stats.get("wfi_wait_ticks", 0)),
                wfi_wakeups=stats.get("wfi_wakeups", 0),
                pipeline=_pipeline(stats),
                translation=TranslationStatistics(
                    itlb_hits=stats["itlb_hits"],
                    itlb_misses=stats["itlb_misses"],
                    itlb_invalidations=stats["itlb_invalidations"],
                    dtlb_hits=stats["dtlb_hits"],
                    dtlb_misses=stats["dtlb_misses"],
                    dtlb_invalidations=stats["dtlb_invalidations"],
                    ptw_started=stats["ptw_started"],
                    ptw_pte_reads=stats["ptw_pte_reads"],
                    ptw_4k_leaves=stats["ptw_4k_leaves"],
                    ptw_2m_leaves=stats["ptw_2m_leaves"],
                    ptw_1g_leaves=stats["ptw_1g_leaves"],
                    ptw_ad_updates=stats["ptw_ad_updates"],
                    ptw_cas_retries=stats["ptw_cas_retries"],
                    ptw_stale=stats["ptw_stale"],
                    ptw_ticks=Tick(stats["ptw_ticks"]),
                )
                if "ptw_started" in stats
                else None,
                out_of_order=_out_of_order(stats),
            )
        elif kind == "cache":
            layers.caches[name] = _cache(raw_stats)
        elif kind == "interconnect":
            layers.interconnects[name] = InterconnectCounters(**stats)
        elif kind == "target":
            layers.targets[name] = TargetStatistics(
                accepted=stats["accepted"],
                rejected=stats["rejected"],
                retries=stats["retries"],
                completed=stats["completed"],
                service_ticks=Tick(stats["service_ticks"]),
                completion_latency_ticks=Tick(stats["completion_latency_ticks"]),
            )
        elif kind == "native_dram":
            layers.native_drams[name] = NativeDramStatistics(
                reads=stats["reads"],
                writes=stats["writes"],
                read_rejections=stats["read_rejections"],
                write_rejections=stats["write_rejections"],
                completed=stats["completed"],
                forwarded=stats["forwarded"],
                merged=stats["merged"],
                read_bursts=stats["read_bursts"],
                write_bursts=stats["write_bursts"],
                peak_read_buffer=stats["peak_read_buffer"],
                peak_write_buffer=stats["peak_write_buffer"],
                row_hits=stats["row_hits"],
                row_misses=stats["row_misses"],
                row_conflicts=stats["row_conflicts"],
                switches=stats["switches"],
                refreshes=stats["refreshes"],
                refresh_ticks=Tick(stats["refresh_ticks"]),
                active_powerdown_ticks=Tick(stats["active_powerdown_ticks"]),
                precharge_powerdown_ticks=Tick(stats["precharge_powerdown_ticks"]),
                self_refresh_ticks=Tick(stats["self_refresh_ticks"]),
                wait_ticks=Tick(stats["wait_ticks"]),
                service_ticks=Tick(stats["service_ticks"]),
                activations=stats["activations"],
                precharges=stats["precharges"],
                active_ticks=Tick(stats["active_ticks"]),
                precharge_ticks=Tick(stats["precharge_ticks"]),
                activation_energy_pj=stats["activation_energy_pj"],
                precharge_energy_pj=stats["precharge_energy_pj"],
                read_energy_pj=stats["read_energy_pj"],
                write_energy_pj=stats["write_energy_pj"],
                refresh_energy_pj=stats["refresh_energy_pj"],
                background_energy_pj=stats["background_energy_pj"],
                energy_pj=stats["energy_pj"],
                average_power_uw=stats["average_power_uw"],
            )
        elif kind == "dram":
            layers.drams[name] = DramStatistics(**stats)
        elif kind == "transactions":
            layers.transactions.update(stats)
        else:
            raise ValueError(f"unknown statistics layer {kind}")
    return layers


def decode_result(payload: str) -> RunResult:
    decoded: object = json.loads(payload)
    result = _record(decoded)
    drain_complete = result["drain_complete"]
    if not isinstance(drain_complete, bool):
        raise ValueError("drain_complete must be a boolean")
    exit_code = result["exit_code"]
    totals = _layers(result["transport_totals"])
    return RunResult(
        transport_totals=TransportStatistics(ports=totals.ports, hops=totals.hops),
        stop_reason=StopReason(_text(result["stop_reason"])),
        drain_complete=drain_complete,
        failure=_failure(result["failure"]),
        layers=_layers(result["layers"]),
        region_layers=tuple(_layers(v) for v in _items(result["region_layers"])),
        measurement_end=Tick(_uint(result["measurement_end"])),
        outstanding=_uint(result["outstanding"]),
        final_tick=Tick(_uint(result["final_tick"])),
        exit_code=None if exit_code is None else _uint(exit_code),
        fault=_fault(result["fault"]),
        cache_transfers=tuple(
            _transaction(tx) for tx in _items(result["cache_transfers"])
        ),
        transactions=tuple(_transaction(tx) for tx in _items(result["transactions"])),
        commits=tuple(_commit(step) for step in _items(result["commits"])),
        stats=_statistics(result["stats"]),
        console=tuple(_console(byte) for byte in _items(result.get("console", []))),
        regions=tuple(_region(region) for region in _items(result.get("regions", []))),
        difftest=_difftest(result.get("difftest")),
        caches={
            _text(k): _cache(v) for k, v in _record(result.get("caches", {})).items()
        },
        observations={
            _text(k): tuple(_observed(x) for x in _items(v))
            for k, v in _record(result.get("observations", {})).items()
        },
        interconnects={
            _text(name): _interconnect(stats)
            for name, stats in _record(result.get("interconnects", {})).items()
        },
    )


def _console(value: object) -> ConsoleByte:
    byte = _record(value)
    return ConsoleByte(at=Tick(_uint(byte["at"])), value=_uint(byte["value"], 255))


def _difftest(value: object) -> DifftestStatistics | None:
    if value is None:
        return None
    stats = _record(value)
    passed = stats["passed"]
    if not isinstance(passed, bool):
        raise ValueError("difftest passed must be a boolean")
    bounded = stats.get("bounded", False)
    if not isinstance(bounded, bool):
        raise ValueError("difftest bounded must be a boolean")
    return DifftestStatistics(
        protocol_version=_uint(stats["protocol_version"]),
        reference_commit=_text(stats["reference_commit"]),
        compared=_uint(stats["compared"]),
        synced_m5=_uint(stats["synced_m5"]),
        synced_console=_uint(stats["synced_console"]),
        synced_exit=_uint(stats["synced_exit"]),
        passed=passed,
        synced_mmio=_uint(stats.get("synced_mmio", 0)),
        traps=_uint(stats.get("traps", 0)),
        interrupts=_uint(stats.get("interrupts", 0)),
        csr_compared=_uint(stats.get("csr_compared", 0)),
        bounded=bounded,
    )


def _region(value: object) -> Region:
    region = _record(value)
    return Region(
        id=_uint(region["id"]),
        begin_tick=Tick(_uint(region["begin_tick"])),
        end_tick=Tick(_uint(region["end_tick"])),
        committed=_uint(region["committed"]),
    )
