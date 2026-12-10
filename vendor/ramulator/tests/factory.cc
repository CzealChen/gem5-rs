#include "ramulator/base/factory.h"

#include <iostream>

int main() {
  const bool frontend = Ramulator::Factory::query_interface("frontend");
  const bool memory = Ramulator::Factory::query_interface("memory_system");
  DEBUG_LOG(Ramulator::Logger("consumer"), "frontend={} memory_system={}", frontend, memory);
  std::cout << "frontend=" << frontend << " memory_system=" << memory << std::endl;
  return frontend && memory ? 0 : 1;
}
