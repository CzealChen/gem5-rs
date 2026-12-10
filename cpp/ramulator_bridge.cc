#include "ramulator_bridge.h"

#include <cmath>
#include <cstring>
#include <deque>
#include <exception>
#include <limits>
#include <memory>
#include <stdexcept>
#include <string>

#include "ramulator/base/config.h"
#include "ramulator/base/factory.h"
#include "ramulator/base/request.h"
#include "ramulator/dram/dram_spec.h"
#include "ramulator/frontend/i_frontend.h"
#include "ramulator/memory_system/i_memory_system.h"

namespace {

void write_error(char* err_buf, size_t err_cap, const std::string& message) {
  if (err_buf == nullptr || err_cap == 0) {
    return;
  }
  const size_t copy_len =
      message.size() < err_cap - 1 ? message.size() : err_cap - 1;
  std::memcpy(err_buf, message.data(), copy_len);
  err_buf[copy_len] = '\0';
}

struct SendScope {
  bool& flag;
  explicit SendScope(bool& f) : flag(f) { flag = true; }
  ~SendScope() { flag = false; }
  SendScope(const SendScope&) = delete;
  SendScope& operator=(const SendScope&) = delete;
};

struct DramGeometry {
  uint64_t tck_ps = 0;
  uint64_t capacity_bytes = 0;
  uint64_t write_bus_cycles = 0;
};

DramGeometry resolve_geometry(const Ramulator::ConfigNode& config) {
  const Ramulator::ConfigNode mem = config["memory_system"];
  if (!mem) {
    throw std::runtime_error("missing memory_system configuration");
  }
  const Ramulator::ConfigNode controllers = mem["controllers"];
  if (!controllers || !controllers.is_sequence() || controllers.seq().empty()) {
    throw std::runtime_error("memory_system.controllers must be a non-empty sequence");
  }
  DramGeometry geometry;
  for (const auto& ctrl : controllers.seq()) {
    const Ramulator::ConfigNode dram = ctrl["dram"];
    if (!dram) {
      throw std::runtime_error("controller configuration is missing dram");
    }
    const std::string dram_impl = dram["impl"].as<std::string>("");
    if (dram_impl.empty()) {
      throw std::runtime_error("controller dram configuration is missing impl");
    }
    auto spec = Ramulator::DRAMSpec::create(dram_impl, ctrl);
    const int tck_ps = spec->get_timing_value("tCK_ps");
    if (tck_ps <= 0) {
      throw std::runtime_error("DRAM tCK_ps must be positive");
    }
    if (geometry.tck_ps != 0 && geometry.tck_ps != static_cast<uint64_t>(tck_ps)) {
      throw std::runtime_error("controllers disagree on DRAM tCK_ps");
    }
    geometry.tck_ps = static_cast<uint64_t>(tck_ps);
    if (spec->channel_width <= 0 || spec->channel_width % 8 != 0) {
      throw std::runtime_error("invalid DRAM channel width");
    }
    uint64_t capacity = static_cast<uint64_t>(spec->channel_width / 8);
    for (const int count : spec->organization.level_sizes) {
      if (count <= 0 || capacity > std::numeric_limits<uint64_t>::max() / count) {
        throw std::runtime_error("invalid DRAM organization capacity");
      }
      capacity *= static_cast<uint64_t>(count);
    }
    if (geometry.capacity_bytes > std::numeric_limits<uint64_t>::max() - capacity) {
      throw std::runtime_error("DRAM capacity overflow");
    }
    geometry.capacity_bytes += capacity;
    if (spec->has_timing("nCWL") && spec->has_timing("nBL")) {
      const int cwl = spec->get_timing_value("nCWL");
      const int burst = spec->get_timing_value("nBL");
      if (cwl > 0 && burst > 0) {
        const uint64_t cycles = static_cast<uint64_t>(cwl) + static_cast<uint64_t>(burst);
        if (cycles > geometry.write_bus_cycles) {
          geometry.write_bus_cycles = cycles;
        }
      }
    }
  }
  return geometry;
}

}

struct Gem5RsRamulator {
  std::unique_ptr<Ramulator::IFrontEnd> frontend;
  std::unique_ptr<Ramulator::IMemorySystem> memory_system;
  uint32_t tx_bytes = 0;
  DramGeometry geometry;
  uint64_t cycle = 0;
  bool in_send = false;
  std::deque<Gem5RsRamulatorCompletion> completions;
};

extern "C" {

int32_t gem5rs_ramulator_create(
    const char* config_json,
    size_t config_len,
    Gem5RsRamulator** out_handle,
    char* err_buf,
    size_t err_cap) {
  if (out_handle == nullptr || config_json == nullptr) {
    write_error(err_buf, err_cap, "null argument to gem5rs_ramulator_create");
    return 1;
  }
  *out_handle = nullptr;
  try {
    const std::string raw(config_json, config_len);
    const Ramulator::ConfigNode config = Ramulator::Config::parse_config_string(raw);
    const DramGeometry geometry = resolve_geometry(config);

    auto handle = std::make_unique<Gem5RsRamulator>();
    handle->frontend.reset(Ramulator::Factory::create_frontend(config));
    handle->memory_system.reset(Ramulator::Factory::create_memory_system(config));
    if (!handle->frontend || !handle->memory_system) {
      throw std::runtime_error("failed to instantiate Ramulator frontend or memory_system");
    }

    handle->frontend->connect_memory_system(handle->memory_system.get());
    handle->memory_system->connect_frontend(handle->frontend.get());

    const int tx_bytes = handle->memory_system->get_tx_bytes();
    if (tx_bytes <= 0) {
      throw std::runtime_error("Ramulator returned non-positive tx_bytes");
    }
    const double reported_ps =
        static_cast<double>(handle->memory_system->get_tCK()) * 1000.0;
    if (std::fabs(reported_ps - static_cast<double>(geometry.tck_ps)) > 1e-2) {
      throw std::runtime_error("Ramulator get_tCK() does not match resolved tCK_ps");
    }

    handle->tx_bytes = static_cast<uint32_t>(tx_bytes);
    handle->geometry = geometry;
    *out_handle = handle.release();
    return 0;
  } catch (const std::exception& exc) {
    write_error(err_buf, err_cap, exc.what());
    return 1;
  } catch (...) {
    write_error(err_buf, err_cap, "unknown C++ exception in gem5rs_ramulator_create");
    return 1;
  }
}

void gem5rs_ramulator_destroy(Gem5RsRamulator* handle) {
  delete handle;
}

uint32_t gem5rs_ramulator_tx_bytes(const Gem5RsRamulator* handle) {
  return handle != nullptr ? handle->tx_bytes : 0;
}

uint64_t gem5rs_ramulator_tck_ps(const Gem5RsRamulator* handle) {
  return handle != nullptr ? handle->geometry.tck_ps : 0;
}

uint64_t gem5rs_ramulator_capacity_bytes(const Gem5RsRamulator* handle) {
  return handle != nullptr ? handle->geometry.capacity_bytes : 0;
}

uint64_t gem5rs_ramulator_write_bus_cycles(const Gem5RsRamulator* handle) {
  return handle != nullptr ? handle->geometry.write_bus_cycles : 0;
}

uint64_t gem5rs_ramulator_cycle(const Gem5RsRamulator* handle) {
  return handle != nullptr ? handle->cycle : 0;
}

size_t gem5rs_ramulator_pending_completions(const Gem5RsRamulator* handle) {
  return handle != nullptr ? handle->completions.size() : 0;
}

int32_t gem5rs_ramulator_try_send(
    Gem5RsRamulator* handle,
    uint64_t token,
    uint8_t kind,
    uint64_t address,
    uint32_t size_bytes,
    int32_t ingress_id,
    uint8_t* out_accepted,
    size_t* out_sync_completions,
    char* err_buf,
    size_t err_cap) {
  if (handle == nullptr || out_accepted == nullptr || out_sync_completions == nullptr) {
    write_error(err_buf, err_cap, "null argument to gem5rs_ramulator_try_send");
    return 1;
  }
  *out_accepted = 0;
  *out_sync_completions = 0;

  int req_type = -1;
  if (kind == GEM5RS_RAMULATOR_READ) {
    req_type = Ramulator::Request::Type::Read;
  } else if (kind == GEM5RS_RAMULATOR_WRITE) {
    req_type = Ramulator::Request::Type::Write;
  } else {
    write_error(err_buf, err_cap, "invalid Ramulator request kind");
    return 1;
  }
  if (size_bytes == 0 || size_bytes > handle->tx_bytes) {
    write_error(err_buf, err_cap, "request size_bytes out of Ramulator tx_bytes range");
    return 1;
  }
  if (address > static_cast<uint64_t>(std::numeric_limits<Ramulator::Addr_t>::max())) {
    write_error(err_buf, err_cap, "physical address exceeds Ramulator Addr_t range");
    return 1;
  }

  try {
    const size_t before = handle->completions.size();
    bool accepted = false;
    {
      SendScope scope(handle->in_send);
      accepted = handle->frontend->receive_external_requests(
          req_type,
          static_cast<Ramulator::Addr_t>(address),
          0,
          ingress_id,
          [handle, token, kind](Ramulator::Request& req) {
            handle->completions.push_back(Gem5RsRamulatorCompletion{
                token,
                static_cast<uint64_t>(req.addr),
                req.arrive,
                req.depart,
                kind,
                static_cast<uint8_t>(handle->in_send ? 1 : 0),
            });
          },
          static_cast<int>(size_bytes));
    }
    const size_t sync_count = handle->completions.size() - before;
    if (!accepted && sync_count != 0) {
      write_error(
          err_buf,
          err_cap,
          "Ramulator fired a completion callback for a rejected request");
      return 1;
    }
    *out_accepted = static_cast<uint8_t>(accepted ? 1 : 0);
    *out_sync_completions = sync_count;
    return 0;
  } catch (const std::exception& exc) {
    write_error(err_buf, err_cap, exc.what());
    return 1;
  } catch (...) {
    write_error(err_buf, err_cap, "unknown C++ exception in gem5rs_ramulator_try_send");
    return 1;
  }
}

int32_t gem5rs_ramulator_tick(
    Gem5RsRamulator* handle,
    char* err_buf,
    size_t err_cap) {
  if (handle == nullptr) {
    write_error(err_buf, err_cap, "null handle in gem5rs_ramulator_tick");
    return 1;
  }
  try {
    handle->memory_system->tick();
    handle->cycle += 1;
    return 0;
  } catch (const std::exception& exc) {
    write_error(err_buf, err_cap, exc.what());
    return 1;
  } catch (...) {
    write_error(err_buf, err_cap, "unknown C++ exception in gem5rs_ramulator_tick");
    return 1;
  }
}

size_t gem5rs_ramulator_drain_completions(
    Gem5RsRamulator* handle,
    Gem5RsRamulatorCompletion* out_buf,
    size_t cap) {
  if (handle == nullptr || out_buf == nullptr || cap == 0) {
    return 0;
  }
  size_t count = 0;
  while (count < cap && !handle->completions.empty()) {
    out_buf[count++] = handle->completions.front();
    handle->completions.pop_front();
  }
  return count;
}

int32_t gem5rs_ramulator_finalize(
    Gem5RsRamulator* handle,
    char* err_buf,
    size_t err_cap) {
  if (handle == nullptr) {
    write_error(err_buf, err_cap, "null handle in gem5rs_ramulator_finalize");
    return 1;
  }
  try {
    handle->frontend->finalize();
    handle->memory_system->finalize();
    return 0;
  } catch (const std::exception& exc) {
    write_error(err_buf, err_cap, exc.what());
    return 1;
  } catch (...) {
    write_error(err_buf, err_cap, "unknown C++ exception in gem5rs_ramulator_finalize");
    return 1;
  }
}

}
