import sys

import m5
from m5.objects import (
    LRURP,
    AddrRange,
    Cache,
    PyTrafficGen,
    Root,
    SimpleMemory,
    SrcClockDomain,
    System,
    SystemXBar,
    VoltageDomain,
)

line = int(sys.argv[1])
system = System(mem_mode="timing", cache_line_size=line, mem_ranges=[AddrRange(4096)])
system.clk_domain = SrcClockDomain(clock="1GHz", voltage_domain=VoltageDomain())
system.source = PyTrafficGen()
system.cache = Cache(
    size=f"{4 * line}B",
    assoc=2,
    tag_latency=1,
    data_latency=1,
    response_latency=1,
    mshrs=2,
    tgts_per_mshr=2,
    replacement_policy=LRURP(),
    writeback_clean=False,
)
system.bus = SystemXBar()
system.mem = SimpleMemory(range=system.mem_ranges[0], latency="10ns")
system.source.port = system.cache.cpu_side
system.cache.mem_side = system.bus.cpu_side_ports
system.system_port = system.bus.cpu_side_ports
system.mem.port = system.bus.mem_side_ports
root = Root(full_system=False, system=system)
m5.instantiate()
states = []
for operation in sys.argv[2:]:
    address = int(operation[1:])
    states.append(
        system.source.createLinear(
            100000,
            address,
            address + 1,
            1,
            1000,
            1000,
            100 if operation[0] == "R" else 0,
            1,
        )
    )
states.append(system.source.createExit(0))
system.source.start(iter(states))
event = m5.simulate(100000 * len(states))
assert "exit state" in event.getCause(), event.getCause()
