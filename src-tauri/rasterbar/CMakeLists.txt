cmake_minimum_required(VERSION 3.20)
project(napstr_rasterbar LANGUAGES CXX)
include(FetchContent)
set(BUILD_SHARED_LIBS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
set(webtorrent OFF)
set(i2p OFF)
set(mmap-disk-io OFF)
# All HTTPS and DNS go through the worker's tunnel-bound rustls client.
foreach(package OpenSSL GnuTLS LibGcrypt)
  set(CMAKE_DISABLE_FIND_PACKAGE_${package} TRUE)
endforeach()
# Match the same Boost headers on the release runners and local machines.
find_package(Boost 1.89.0 EXACT CONFIG QUIET)
if(NOT Boost_FOUND)
  FetchContent_Declare(boost_headers
    URL https://archives.boost.io/release/1.89.0/source/boost_1_89_0.tar.bz2
    URL_HASH SHA256=85a33fa22621b4f314f8e85e1a5e2a9363d22e4f4992925d4bb3bc631b5a0c7a
    SOURCE_SUBDIR napstr-headers-only)
  FetchContent_MakeAvailable(boost_headers)
  # FindBoost supports the upstream release's flattened header tree.
  if(POLICY CMP0167)
    set(CMAKE_POLICY_DEFAULT_CMP0167 OLD)
  endif()
  set(Boost_NO_BOOST_CMAKE ON)
  set(Boost_NO_SYSTEM_PATHS ON)
  set(BOOST_ROOT "${boost_headers_SOURCE_DIR}")
endif()
FetchContent_Declare(rasterbar
  GIT_REPOSITORY https://github.com/arvidn/libtorrent.git
  GIT_TAG 87b77c039e98200e0e7625ddc5bdc55b44c7f2c1
  GIT_CONFIG core.autocrlf=false
  GIT_SUBMODULES deps/try_signal
  PATCH_COMMAND "${CMAKE_COMMAND}" -P "${CMAKE_CURRENT_SOURCE_DIR}/patch.cmake")
FetchContent_MakeAvailable(rasterbar)
add_library(napstr_rasterbar STATIC bridge.cpp)
target_link_libraries(napstr_rasterbar PRIVATE torrent-rasterbar)
install(TARGETS napstr_rasterbar ARCHIVE DESTINATION lib)
if(WIN32)
  target_sources(napstr_rasterbar PRIVATE windows.cpp)
  target_compile_definitions(napstr_rasterbar PRIVATE _WIN32_WINNT=0x0A00 UNICODE _UNICODE)
endif()
target_compile_features(napstr_rasterbar PRIVATE cxx_std_17)

# rustc needs the archive on its native library search path when building the
# static Linux worker. Use the C++ runtime belonging to the target compiler.
if(NAPSTR_STATIC_CXX)
  execute_process(COMMAND "${CMAKE_CXX_COMPILER}" -print-file-name=libstdc++.a
    OUTPUT_VARIABLE stdcpp OUTPUT_STRIP_TRAILING_WHITESPACE COMMAND_ERROR_IS_FATAL ANY)
  install(FILES "${stdcpp}" DESTINATION lib)
endif()
