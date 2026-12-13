# Spike architectural comparison

Run `devenv shell -- bash tools/check-spike.sh` for protocol, synchronization and failure-injection checks. The [core probes](../check-privileged-core.sh) compare both CPU implementations with and without private caches. The [AM checks](../check-am.sh) exercise the installed Python package.

## Reference configuration

The [pinned Spike source](../../workloads/am/sources.json), [devenv lock](../../devenv.lock) and [adapter build](../build-spike-adapter.sh) identify the library used for comparison. The [platform ISA](../../workloads/linux/isa) supplies the adapter's command-line argument. The driver launches a fresh process for each single-core board with one contiguous RAM and no other RAM writers.

The privileged profile uses the simulated hart's unregistered architecture ID. The [privilege probe](../../workloads/p6_privilege.S) compares machine identification, delegation, PMP address width and Bare-mode CSR capabilities.

In the Bare profile, SUM, MXR and TVM read as zero, and the M and S status views share a software-writable FS field whose Dirty state sets SD.

## Protocol and observations

The [adapter](adapter.cc) implements the newline-delimited wire protocol. The [Rust driver](../../src/difftest.rs) owns version negotiation, message validation, deadlines and comparison. Both sides begin at the validated ELF entry with identical GPRs and ELF segments. Architectural observations are defined in [observation.rs](../../src/observation.rs).

Clock CSR comparisons use the CPU's execution-cycle and device-time samples and its writeback cycle. Spike executes the CSR instruction, checks counter permissions, and retains its own counter writes and inhibit state. The [privilege probe](../../workloads/p6_privilege.S) exercises these inputs on both cores. It also checks the writable counter masks, retirement counter wraparound, writes while counting is inhibited and the exact retirement delta across an immediate interrupt after MRET.

Each independently executed step compares the instruction, retirement PC, next PC, GPRs and memory effect. For an AMO, Spike checks its read and write address and width, reports the stored bytes and supplies the returned old value in the destination register. A failed SC has no memory effect. Spike's internal Za64rs setting covers both halves of an aligned doubleword. Its physical data-access trace supplies load values and the addresses used to enforce the [platform reservation policy](../../src/memory/atomic.rs), including virtual aliases. Privileged traps compare the selected M or S handler, cause, EPC, trap value and CSR state. The [Sv39 probe](../../workloads/p6_sv39.S) runs with a 39-bit reference MMU and hardware A/D updates.

For RAM, both virtual and physical data addresses are compared. For configured console, timer and exit accesses, Spike executes the instruction and must reach the selected physical device with the expected direction and width. Device reads take the value returned by the simulated peripheral. For m5 operations the driver checks the reference instruction and supplies only the [ABI result](../../src/m5.rs). Spike advances its PC and the driver compares every GPR immediately, including on exit. The first mismatch ends comparison with a bounded recent instruction history. Guest exit expectations and optional instruction-limit acceptance are configured by [DifftestConfig](../../python/gem5rs/_types.py).

[Protocol v6](protocol-version) replaces the timer flag with the machine interrupt line levels sampled before execution. The adapter only accepts MSIP, MTIP and MEIP in their architectural bit positions. Guest writes to supervisor pending bits remain local to each processor. Spike determines priority and the trap target. Before inspecting an instruction, the adapter checks interrupt eligibility in Spike’s own CSR state. This prevents a speculative Sv39 lookup from setting the code page’s accessed bit before interrupt entry. The [device test](../../tests/spike_difftest.rs) drives CLINT and PLIC through the Rust platform. The [board entry point](../../src/board/run.rs) still excludes full-system peripherals and additional RAM writers.
