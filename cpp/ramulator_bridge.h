#ifndef GEM5RS_RAMULATOR_BRIDGE_H
#define GEM5RS_RAMULATOR_BRIDGE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct Gem5RsRamulator Gem5RsRamulator;

typedef struct Gem5RsRamulatorCompletion {
  uint64_t token;
  uint64_t address;
  int64_t arrive_cycle;
  int64_t depart_cycle;
  uint8_t kind;
  uint8_t synchronous;
} Gem5RsRamulatorCompletion;

enum {
  GEM5RS_RAMULATOR_READ = 0,
  GEM5RS_RAMULATOR_WRITE = 1,
};

int32_t gem5rs_ramulator_create(
    const char* config_json,
    size_t config_len,
    Gem5RsRamulator** out_handle,
    char* err_buf,
    size_t err_cap);

void gem5rs_ramulator_destroy(Gem5RsRamulator* handle);

uint32_t gem5rs_ramulator_tx_bytes(const Gem5RsRamulator* handle);
uint64_t gem5rs_ramulator_tck_ps(const Gem5RsRamulator* handle);
uint64_t gem5rs_ramulator_capacity_bytes(const Gem5RsRamulator* handle);
uint64_t gem5rs_ramulator_write_bus_cycles(const Gem5RsRamulator* handle);
uint64_t gem5rs_ramulator_cycle(const Gem5RsRamulator* handle);
size_t gem5rs_ramulator_pending_completions(const Gem5RsRamulator* handle);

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
    size_t err_cap);

int32_t gem5rs_ramulator_tick(
    Gem5RsRamulator* handle,
    char* err_buf,
    size_t err_cap);

size_t gem5rs_ramulator_drain_completions(
    Gem5RsRamulator* handle,
    Gem5RsRamulatorCompletion* out_buf,
    size_t cap);

int32_t gem5rs_ramulator_finalize(
    Gem5RsRamulator* handle,
    char* err_buf,
    size_t err_cap);

#ifdef __cplusplus
}
#endif

#endif
