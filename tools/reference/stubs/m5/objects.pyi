class Port:
    def __init__(self) -> None: ...

class RequestPort(Port):
    def __get__(self, instance: SimObject, owner: type[SimObject]) -> RequestPort: ...
    def __set__(self, instance: SimObject, peer: ResponsePort) -> None: ...

class ResponsePort(Port):
    def __get__(self, instance: SimObject, owner: type[SimObject]) -> ResponsePort: ...
    def __set__(self, instance: SimObject, peer: RequestPort) -> None: ...

class SimObject:
    def __init__(self) -> None: ...

class AddrRange:
    def __init__(self, start_or_size: int, *, size: int = ...) -> None: ...
    start: int
    def size(self) -> int: ...

class VoltageDomain(SimObject):
    def __init__(self) -> None: ...

class SrcClockDomain(SimObject):
    def __init__(self, *, clock: str, voltage_domain: VoltageDomain) -> None: ...

class DRAMInterface(SimObject):
    def __init__(self) -> None: ...
    range: AddrRange
    addr_mapping: str
    ranks_per_channel: int
    page_policy: str
    max_accesses_per_row: int
    enable_dram_powerdown: bool

class DDR4_2400_8x8(DRAMInterface):
    def __init__(self) -> None: ...

class MemCtrl(SimObject):
    def __init__(self) -> None: ...
    port: ResponsePort
    dram: DRAMInterface
    static_frontend_latency: str
    static_backend_latency: str
    write_high_thresh_perc: int
    write_low_thresh_perc: int
    min_writes_per_switch: int
    min_reads_per_switch: int
    command_window: str

class System(SimObject):
    def __init__(self, *, mem_mode: str, mem_ranges: list[AddrRange]) -> None: ...
    clk_domain: SrcClockDomain
    mem_ctrl: MemCtrl
    replay: ReplayGen
    system_port: RequestPort
    terminator: PortTerminator

class ReplayGen(SimObject):
    def __init__(
        self,
        *,
        system: System,
        arrive: list[int],
        source: list[int],
        sequence: list[int],
        address: list[int],
        bytes: list[int],
        write: list[bool],
        payload: list[str],
        max_requests: int,
        exit_on_complete: bool,
    ) -> None: ...
    system: System
    port: RequestPort
    arrive: list[int]
    source: list[int]
    sequence: list[int]
    address: list[int]
    bytes: list[int]
    write: list[bool]
    payload: list[str]
    max_requests: int
    exit_on_complete: bool

class PortTerminator(SimObject):
    def __init__(self) -> None: ...
    req_ports: RequestPort
    resp_ports: ResponsePort

class Root(SimObject):
    def __init__(self, *, full_system: bool, system: System) -> None: ...

class RiscvBareMetal(SimObject):
    def __init__(self, *, bootloader: str) -> None: ...

class PMAChecker(SimObject):
    def __init__(self, *, uncacheable: list[AddrRange]) -> None: ...

class RiscvMMU(SimObject):
    pma_checker: PMAChecker

class BaseCPU(SimObject):
    mmu: RiscvMMU
    icache_port: RequestPort
    dcache_port: RequestPort
    def createThreads(self) -> None: ...
    def createInterruptController(self) -> None: ...

class RiscvTimingSimpleCPU(BaseCPU): ...

class RiscvO3CPU(BaseCPU):
    def __init__(self, *, fetchBufferSize: int) -> None: ...

class RiscvMinorCPU(BaseCPU):
    def __init__(
        self,
        *,
        fetch1ToFetch2BackwardDelay: int,
        executeIssueLimit: int,
        executeCommitLimit: int,
        decodeInputWidth: int,
        executeInputWidth: int,
    ) -> None: ...

class BasicPioDevice(SimObject):
    pio: ResponsePort

class Clint(BasicPioDevice):
    def __init__(self, *, pio_addr: int, num_threads: int) -> None: ...

class Plic(BasicPioDevice):
    def __init__(self, *, pio_addr: int, n_src: int, hart_config: str) -> None: ...

class HiFiveBase(SimObject):
    def __init__(self, *, clint: Clint, plic: Plic, uart_int_id: int) -> None: ...
    clint: Clint
    plic: Plic

class Terminal(SimObject): ...

class SimpleUart(BasicPioDevice):
    def __init__(
        self,
        *,
        pio_addr: int,
        pio_size: int,
        pio_latency: str,
        device: Terminal,
        platform: HiFiveBase,
    ) -> None: ...

class BadAddr(BasicPioDevice): ...

class SystemXBar(SimObject):
    def __init__(
        self,
        *,
        width: int,
        frontend_latency: int,
        forward_latency: int,
        response_latency: int,
        header_latency: int,
    ) -> None: ...
    cpu_side_ports: ResponsePort
    mem_side_ports: RequestPort
    default: RequestPort
    badaddr_responder: BadAddr

class SimpleMemory(SimObject):
    def __init__(self, *, range: AddrRange, latency: str, bandwidth: str) -> None: ...
    port: ResponsePort

class Cache(SimObject):
    def __init__(
        self,
        *,
        size: str,
        assoc: int,
        tag_latency: int,
        data_latency: int,
        response_latency: int,
        mshrs: int,
        tgts_per_mshr: int,
        write_buffers: int,
        is_read_only: bool,
    ) -> None: ...
    cpu_side: ResponsePort
    mem_side: RequestPort

class RiscvSystem(System):
    def __init__(
        self,
        *,
        mem_mode: str,
        mem_ranges: list[AddrRange],
        cache_line_size: int,
        exit_on_work_items: bool,
    ) -> None: ...
    workload: RiscvBareMetal
    cpu: BaseCPU
    platform: HiFiveBase
    uart: SimpleUart
    bus: SystemXBar
    mem: SimpleMemory
    i: Cache
    d: Cache
