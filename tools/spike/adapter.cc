#include <riscv/processor.h>
#include <riscv/mmu.h>
#include <riscv/simif.h>
#include <array>
#include <charconv>
#include <cstring>
#include <iostream>
#include <memory>
#include <optional>
#include <sstream>
#include <stdexcept>
#include <vector>

#ifndef SPIKE_SOURCE_COMMIT
#error Build with the pinned Spike source identity
#endif

static void require(bool ok, const char* message) {
  if (!ok) throw std::runtime_error(message);
}
static uint64_t number(std::istream& input) {
  std::string text;
  require(bool(input >> text), "missing integer");
  uint64_t value = 0;
  auto [end, error] = std::from_chars(text.data(), text.data() + text.size(), value);
  require(error == std::errc{} && end == text.data() + text.size(), "invalid unsigned integer");
  return value;
}
static void end(std::istream& input) {
  std::string extra;
  require(!(input >> extra), "extra fields");
}

class Memory final : public simif_t, public memtracer_t {
  struct Span {
    reg_t begin;
    reg_t end;
  };
  std::optional<Span> reservation;
  std::optional<Span> last_load;
  std::optional<Span> last_store;
  struct DeviceAccess {
    reg_t address;
    size_t size;
    bool write;
    reg_t input;
    bool used = false;
  };
  std::optional<DeviceAccess> io;
  size_t conditional_width = 0;
  bool in_ram(reg_t address) const {
    return address >= base && address - base < ram.size();
  }
  void invalidate(reg_t address, size_t size) {
    if (reservation && address < reservation->end && reservation->begin < address + size)
      reservation.reset();
  }
public:
  reg_t base = 0;
  std::vector<char> ram;
  cfg_t cfg;
  std::map<size_t, processor_t*> harts;
  bool interested_in_range(uint64_t, uint64_t, access_type type) override { return type != FETCH; }
  void trace(uint64_t address, size_t size, access_type type) override {
    if (type == LOAD) last_load = Span{address, address + size};
    if (type == STORE) {
      last_store = Span{address, address + size};
      invalidate(address, size);
    }
  }
  void clean_invalidate(uint64_t, size_t, bool, bool) override {}
  reg_t physical(bool write, size_t width) const {
    const auto& span = write ? last_store : last_load;
    require(span && span->end - span->begin == width, "missing physical reference access");
    return span->begin;
  }
  uint64_t loaded(size_t width) {
    const reg_t address = physical(false, width);
    if (io && io->used && !io->write && io->address == address) return io->input;
    return read(address, width);
  }
  char* addr_to_mem(reg_t address) override {
    constexpr reg_t pte_size = sizeof(uint64_t);
    if (reservation && address == (reservation->begin & ~(pte_size - 1))) return nullptr;
    return in_ram(address) ? ram.data() + (address - base) : nullptr;
  }
  bool reservable(reg_t address) override {
    if (!in_ram(address)) return false;
    if (conditional_width && (!reservation || address < reservation->begin ||
                              address + conditional_width > reservation->end))
      harts.at(0)->get_mmu()->yield_load_reservation();
    return true;
  }
  void begin_instruction(uint64_t instruction) {
    last_load.reset();
    last_store.reset();
    io.reset();
    if ((instruction & MASK_SC_W) == MATCH_SC_W) conditional_width = 4;
    else if ((instruction & MASK_SC_D) == MATCH_SC_D) conditional_width = 8;
    else conditional_width = 0;
  }
  void end_instruction(uint64_t instruction, bool trapped) {
    const bool conditional = conditional_width != 0;
    conditional_width = 0;
    if (trapped) return;
    if (conditional) reservation.reset();
    if ((instruction & MASK_LR_W) == MATCH_LR_W || (instruction & MASK_LR_D) == MATCH_LR_D) {
      reservation = last_load;
    }
  }
  void device_input(std::istream& stream) {
    const auto address = number(stream);
    std::string direction;
    stream >> direction;
    const auto width = number(stream);
    require(direction == "read" || direction == "write", "invalid device direction");
    require(width == 1 || width == 2 || width == 4 || width == 8, "invalid device width");
    const auto value = direction == "read" ? number(stream) : 0;
    require(width == 8 || (value >> (width * 8)) == 0, "device value exceeds width");
    io = DeviceAccess{address, width, direction == "write", value};
  }
  bool mmio_load(reg_t address, size_t size, uint8_t* bytes) override {
    if (in_ram(address)) {
      std::memcpy(bytes, ram.data() + offset(address, size), size);
      return true;
    }
    if (!io || io->used || io->write || io->address != address || io->size != size) return false;
    io->used = true;
    for (size_t i = 0; i < size; ++i) bytes[i] = io->input >> (i * 8);
    return true;
  }
  bool mmio_store(reg_t address, size_t size, const uint8_t* bytes) override {
    if (in_ram(address)) {
      std::memcpy(ram.data() + offset(address, size), bytes, size);
      invalidate(address, size);
      return true;
    }
    if (!io || io->used || !io->write || io->address != address || io->size != size) return false;
    io->used = true;
    return true;
  }
  void proc_reset(unsigned) override {}
  const cfg_t& get_cfg() const override { return cfg; }
  const std::map<size_t, processor_t*>& get_harts() const override { return harts; }
  const char* get_symbol(uint64_t) override { return nullptr; }
  size_t offset(uint64_t address, size_t size) {
    require(address >= base && address - base <= ram.size() && size <= ram.size() - (address - base), "memory outside RAM");
    return address - base;
  }
  uint64_t read(uint64_t address, size_t size) {
    require(size <= 8, "memory width exceeds RV64I");
    size_t off = offset(address, size);
    uint64_t value = 0;
    for (size_t i = 0; i < size; ++i) value |= uint64_t(uint8_t(ram[off + i])) << (8 * i);
    return value;
  }
};

static bool interrupt_eligible(state_t* state) {
  const auto pending = state->mie->read() & state->mip->read();
  const auto delegated = state->mideleg->read();
  const auto status = state->mstatus->read();
  const bool machine_enabled = state->prv < PRV_M || (status & MSTATUS_MIE);
  const bool supervisor_enabled = state->prv < PRV_S ||
                                  (state->prv == PRV_S && (status & MSTATUS_SIE));
  return (machine_enabled && (pending & ~delegated)) ||
         (supervisor_enabled && (pending & delegated));
}

static void machine_state(state_t* state) {
  std::cout << ' ' << state->prv << ' ' << state->mstatus->read()
            << ' ' << state->mie->read() << ' ' << state->mip->read()
            << ' ' << state->mtvec->read() << ' ' << state->csrmap.at(0x340)->read()
            << ' ' << state->mepc->read() << ' ' << state->mcause->read()
            << ' ' << state->mtval->read()
            << ' ' << state->medeleg->read() << ' ' << state->mideleg->read()
            << ' ' << state->stvec->read() << ' ' << state->csrmap.at(CSR_SSCRATCH)->read()
            << ' ' << state->sepc->read() << ' ' << state->scause->read()
            << ' ' << state->stval->read() << ' ' << state->mcounteren->read()
            << ' ' << state->scounteren->read() << ' ' << state->satp->read()
            << ' ' << state->mcountinhibit->read() << ' ' << state->menvcfg->read()
            << ' ' << state->senvcfg->read();
}

static void sync(std::istream& input, state_t* state) {
  uint64_t pc = number(input);
  std::array<uint64_t, 32> registers;
  for (auto& reg : registers) reg = number(input);
  end(input);
  require((pc & 3) == 0 && registers[0] == 0, "invalid PC/x0 synchronization state");
  state->pc = pc;
  for (size_t i = 0; i < registers.size(); ++i) state->XPR.write(i, registers[i]);
}

int main(int argc, char** argv) {
  try {
    require(argc == 2, "expected the platform ISA");
    std::string spike_isa = std::string(argv[1]) + "_za64rs";
    Memory memory;
    std::unique_ptr<processor_t> cpu;
    std::unique_ptr<FILE, decltype(&fclose)> log(fopen("/dev/null", "w"), fclose);
    require(bool(log), "cannot open commit log sink");
    bool started = false;
    bool machine = false;
    bool sv39 = false;
    uint64_t last_counter_cycle = 0;
    uint64_t cycle_counter = 0;
    std::array<char, 16385> line;
    while (std::cin.getline(line.data(), line.size())) {
      std::istringstream input(line.data());
      std::string command;
      input >> command;
      if (command == "hello") {
        end(input);
        std::cout << "hello " << SPIKE_PROTOCOL_VERSION << ' ' << SPIKE_SOURCE_COMMIT << " pc_gpr_mem_msu\n";
      } else if (command == "init") {
        require(!cpu, "already initialized");
        std::string isa;
        std::string profile;
        input >> isa >> profile;
        require(isa == argv[1], "unsupported ISA");
        require(profile == "msu" || profile == "bare" || profile == "sv39", "unsupported privilege profile");
        sv39 = profile == "sv39";
        machine = profile != "bare";
        if (sv39) spike_isa += "_svadu";
        memory.base = number(input);
        uint64_t size = number(input);
        require(size && size <= 256 * 1024 * 1024 && !(size % 4096) && !(memory.base % 4096) && memory.base <= UINT64_MAX - size, "invalid RAM layout");
        memory.ram.resize(size, 0);
        memory.cfg.isa = spike_isa.c_str();
        memory.cfg.priv = machine ? "MSU" : "M";
        memory.cfg.pmpregions = 16;
        memory.cfg.pmpgranularity = 4;
        memory.cfg.wfi_as_nop = true;
        memory.cfg.mem_layout = {mem_cfg_t(memory.base, size)};
        cpu = std::make_unique<processor_t>(memory.cfg.isa, memory.cfg.priv, &memory.cfg, &memory, 0, false, log.get(), std::cerr);
        memory.harts.emplace(0, cpu.get());
        if (sv39) {
          cpu->set_max_vaddr_bits(39);
          cpu->reset();
          cpu->get_state()->menvcfg->write(MENVCFG_ADUE);
        }
        cpu->enable_log_commits();
        cpu->get_mmu()->register_memtracer(&memory);
        if (machine) {
          auto* state = cpu->get_state();
          state->csrmap.at(CSR_MARCHID) = std::make_shared<const_csr_t>(cpu.get(), CSR_MARCHID, 0);
          state->mstatus->write(3ULL << 11);
          state->csrmap.at(CSR_PMPCFG0)->write(0);
          state->csrmap.at(CSR_PMPADDR0)->write(0);
        }
        sync(input, cpu->get_state());
        memory.offset(cpu->get_state()->pc, 4);
        std::cout << "ok\n";
      } else if (command == "load") {
        require(cpu && !started, "load requires initialization before execution");
        uint64_t address = number(input);
        std::string bytes;
        input >> bytes;
        end(input);
        require(!bytes.empty() && bytes.size() <= 8192 && bytes.size() % 2 == 0, "invalid load size");
        size_t offset = memory.offset(address, bytes.size() / 2);
        std::vector<char> decoded;
        for (size_t i = 0; i < bytes.size(); i += 2) {
          unsigned byte = 0;
          auto [p, error] = std::from_chars(bytes.data() + i, bytes.data() + i + 2, byte, 16);
          require(error == std::errc{} && p == bytes.data() + i + 2, "invalid hex byte");
          decoded.push_back(char(byte));
        }
        std::copy(decoded.begin(), decoded.end(), memory.ram.begin() + offset);
        std::cout << "ok\n";
      } else if (command == "service") {
        require(bool(cpu), "not initialized");
        auto* state = cpu->get_state();
        const auto result = number(input);
        end(input);
        state->XPR.write(10, result);
        state->pc += 4;
        if (!(state->mcountinhibit->read() & MCOUNTINHIBIT_IR)) state->minstret->bump(1);
        started = true;
        std::cout << "service " << state->pc;
        for (size_t i = 0; i < 32; ++i) std::cout << ' ' << state->XPR[i];
        std::cout << '\n';
      } else if (command == "interrupts") {
        require(cpu && machine, "interrupts require machine mode");
        uint64_t pending = number(input);
        end(input);
        constexpr uint64_t lines = MIP_MSIP | MIP_MTIP | MIP_MEIP;
        if (const auto unsupported = pending & ~lines)
          throw std::runtime_error("unsupported interrupt input mask " + std::to_string(unsupported));
        cpu->get_state()->mip->backdoor_write_with_mask(lines, pending);
        std::cout << "ok\n";
      } else if (command == "machine") {
        require(cpu && machine, "machine state requires machine mode");
        end(input);
        auto* state = cpu->get_state();
        std::cout << "machine " << state->pc;
        for (size_t i = 0; i < 32; ++i) std::cout << ' ' << state->XPR[i];
        machine_state(state);
        std::cout << '\n';
      } else if (command == "inspect") {
        require(bool(cpu), "not initialized");
        end(input);
        auto* state = cpu->get_state();
        require(!machine || !interrupt_eligible(state), "eligible interrupt before platform instruction");
        auto pc = state->pc;
        const auto instruction = cpu->get_mmu()->load_insn(pc).insn.bits();
        std::cout << "instruction " << pc << ' ' << instruction << '\n';
      } else if (command == "step" || command == "step-clock" || command == "step-io") {
        require(bool(cpu), "not initialized");
        started = true;
        auto* state = cpu->get_state();
        uint64_t pc = state->pc;
        uint64_t instruction = 0;
        if (sv39) {
          if (!interrupt_eligible(state)) {
            try { instruction = cpu->get_mmu()->load_insn(pc).insn.bits(); }
            catch (const trap_t&) {}
          }
        } else if (pc >= memory.base && pc - memory.base <= memory.ram.size() - 4) {
          instruction = memory.read(pc, 4);
        }
        const bool timed = command == "step-clock";
        memory.begin_instruction(instruction);
        if (command == "step-io") memory.device_input(input);
        uint64_t execute_cycle = 0, commit_cycle = 0;
        const bool counting = !(state->mcountinhibit->read() & MCOUNTINHIBIT_CY);
        if (timed) {
          const auto csr = instruction >> 20;
          require(machine && (instruction & 0x7f) == 0x73 &&
                  (csr == CSR_MCYCLE || csr == CSR_CYCLE || csr == CSR_TIME || csr == CSR_MCOUNTINHIBIT),
                  "clock sample requires a clock CSR");
          execute_cycle = number(input);
          const auto time = number(input);
          commit_cycle = number(input);
          require(last_counter_cycle <= execute_cycle && execute_cycle <= commit_cycle, "out-of-order clock sample");
          if (counting) cycle_counter += execute_cycle - last_counter_cycle;
          state->mcycle->write(cycle_counter);
          state->mcycle->bump(0);
          state->time->sync(time);
        }
        end(input);
        state->log_reg_write.clear();
        state->log_mem_read.clear(); state->log_mem_write.clear();
        cpu->step(1);
        const bool supervisor = state->prv == PRV_S;
        const auto epc = supervisor ? state->sepc : state->mepc;
        const auto cause = supervisor ? state->scause : state->mcause;
        const auto tval = supervisor ? state->stval : state->mtval;
        const auto& written = state->log_reg_write;
        if (timed) {
          if (written.contains((CSR_MCYCLE << 4) | 4)) cycle_counter = state->mcycle->read();
          else if (counting) cycle_counter += commit_cycle - execute_cycle;
          last_counter_cycle = commit_cycle;
        }
        const bool trapped = written.contains((epc->address << 4) | 4) && written.contains((cause->address << 4) | 4);
        memory.end_instruction(instruction, trapped);
        if (trapped) {
          std::cout << "fault " << pc << ' ' << instruction << ' ' << cause->read() << ' ' << epc->read() << ' ' << tval->read() << '\n';
        } else {
          std::cout << "state " << pc << ' ' << instruction << ' ' << state->pc;
          for (size_t i = 0; i < 32; ++i) std::cout << ' ' << state->XPR[i];
          auto& reads = state->log_mem_read;
          auto& writes = state->log_mem_write;
          if (!reads.empty() && !writes.empty()) {
            require((instruction & 0x7f) == 0x2f && reads.size() == 1 && writes.size() == 1 &&
                    std::get<0>(reads.front()) == std::get<0>(writes.front()) &&
                    std::get<2>(reads.front()) == std::get<2>(writes.front()),
                    "unexpected compound memory effect");
            reads.clear();
          }
          require(reads.size() + writes.size() <= 1, "unexpected memory effects");
          std::cout << ' ' << reads.size() + writes.size();
          for (auto [address, ignored, size] : reads) {
            (void)ignored;
            std::cout << " read " << address << ' ' << memory.physical(false, size) << ' ' << unsigned(size) << ' ' << memory.loaded(size);
          }
          for (auto [address, value, size] : writes)
            std::cout << " write " << address << ' ' << memory.physical(true, size) << ' ' << unsigned(size) << ' ' << value;
          if (machine) {
            std::cout << " machine";
            machine_state(state);
          }
          std::cout << '\n';
        }
      } else if (command == "quit") {
        end(input);
        std::cout << "bye\n" << std::flush;
        return 0;
      } else throw std::runtime_error("unknown command");
      std::cout << std::flush;
    }
    throw std::runtime_error("unexpected EOF or oversized message");
  } catch (const std::exception& error) {
    std::cout << "error " << error.what() << '\n' << std::flush;
    return 1;
  }
}
