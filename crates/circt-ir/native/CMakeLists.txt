cmake_minimum_required(VERSION 3.28)
project(eisenjoch-sv-elab CXX)

if(NOT CMAKE_BUILD_TYPE)
    set(CMAKE_BUILD_TYPE Release)
endif()
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

set(SV_ELAB "${CMAKE_CURRENT_SOURCE_DIR}/../../../third_party/sv-elab")
if(NOT EXISTS "${SV_ELAB}/third_party/slang/CMakeLists.txt")
    message(FATAL_ERROR "third_party/sv-elab is not checked out. "
        "Run `git submodule update --init --checkout --recursive -- third_party/sv-elab`.")
endif()

include(FetchContent)
FetchContent_Declare(fmt EXCLUDE_FROM_ALL SOURCE_DIR "${SV_ELAB}/third_party/fmt")
FetchContent_MakeAvailable(fmt)
set(SLANG_USE_MIMALLOC OFF)
add_subdirectory("${SV_ELAB}/third_party/slang" slang EXCLUDE_FROM_ALL)

add_library(eisenjoch-sv-elab SHARED
    backend_builder.cc
    bridge.cc
    memory_initialization.cc
    memory_lvalue.cc
    synthesis_semantics.cc
    "${SV_ELAB}/src/addressing.cc"
    "${SV_ELAB}/src/async_pattern.cc"
    "${SV_ELAB}/src/builder.cc"
    "${SV_ELAB}/src/calculate.cc"
    "${SV_ELAB}/src/diag.cc"
    "${SV_ELAB}/src/naming.cc"
    "${SV_ELAB}/src/procedural.cc"
    "${SV_ELAB}/src/slang_frontend.cc"
    "${SV_ELAB}/src/variables.cc")
target_include_directories(eisenjoch-sv-elab PRIVATE
    "${CMAKE_CURRENT_SOURCE_DIR}"
    "${SV_ELAB}/src"
    "${SV_ELAB}/third_party/hashlib")
target_compile_definitions(eisenjoch-sv-elab PRIVATE SLANG_NO_YOSYS SLANG_MUX_LOWERING)
target_link_libraries(eisenjoch-sv-elab PRIVATE slang::slang)
target_link_options(eisenjoch-sv-elab PRIVATE -Wl,--exclude-libs,ALL -Wl,--no-undefined)
set_target_properties(eisenjoch-sv-elab PROPERTIES
    CXX_VISIBILITY_PRESET hidden VISIBILITY_INLINES_HIDDEN YES
    LIBRARY_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}")
