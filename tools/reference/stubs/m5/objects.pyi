class Port:
    def __init__(self) -> None: ...

class RequestPort(Port):
    def __init__(self) -> None: ...

class ResponsePort(Port):
    def __init__(self) -> None: ...

class SimObject:
    def __init__(self) -> None: ...

class AddrRange:
    def __init__(self, size: int) -> None: ...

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
    port: Port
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
    req_ports: Port
    resp_ports: Port

class Root(SimObject):
    def __init__(self, *, full_system: bool, system: System) -> None: ...
