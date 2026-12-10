cmake_minimum_required(VERSION 3.14)
project(RamulatorConsumer LANGUAGES CXX)

find_package(ramulator 2.1 CONFIG REQUIRED)
find_package(PkgConfig REQUIRED)
pkg_check_modules(RAMULATOR REQUIRED IMPORTED_TARGET ramulator>=2.1)

enable_testing()

add_executable(factory-cmake factory.cc)
target_link_libraries(factory-cmake PRIVATE ramulator::ramulator)
add_test(NAME factory-cmake COMMAND factory-cmake)

add_executable(factory-pkgconfig factory.cc)
target_compile_features(factory-pkgconfig PRIVATE cxx_std_20)
target_link_libraries(factory-pkgconfig PRIVATE PkgConfig::RAMULATOR)
add_test(NAME factory-pkgconfig COMMAND factory-pkgconfig)

add_executable(factory-cmake-debug factory.cc)
target_compile_definitions(factory-cmake-debug PRIVATE RAMULATOR_DEBUG)
target_link_libraries(factory-cmake-debug PRIVATE ramulator::ramulator)
add_test(NAME factory-cmake-debug COMMAND factory-cmake-debug)

add_executable(factory-pkgconfig-debug factory.cc)
target_compile_features(factory-pkgconfig-debug PRIVATE cxx_std_20)
target_compile_definitions(factory-pkgconfig-debug PRIVATE RAMULATOR_DEBUG)
target_link_libraries(factory-pkgconfig-debug PRIVATE PkgConfig::RAMULATOR)
add_test(NAME factory-pkgconfig-debug COMMAND factory-pkgconfig-debug)
