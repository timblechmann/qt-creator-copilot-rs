cmake_minimum_required(VERSION 3.16)

project(CopilotRs)

set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)
set(CMAKE_AUTOUIC ON)
set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

# Also usable via add_subdirectory() from a Qt Creator source build.
if(NOT TARGET QtCreator::Core)
  find_package(QtCreator REQUIRED COMPONENTS Core ProjectExplorer TextEditor)
  find_package(Qt6 COMPONENTS Widgets REQUIRED)

  option(WITH_TESTS "Builds with tests" NO)
  if(WITH_TESTS)
    find_package(Qt6 REQUIRED COMPONENTS Test)
    set(IMPLICIT_DEPENDS Qt::Test)
    enable_testing()
  endif()
endif()

file(READ "${CMAKE_CURRENT_SOURCE_DIR}/agent/Cargo.toml" COPILOTRS_CARGO_TOML)
string(REGEX MATCH "version = \"([^\"]+)\"" _ "${COPILOTRS_CARGO_TOML}")
set(COPILOTRS_VERSION "${CMAKE_MATCH_1}")
if(NOT COPILOTRS_VERSION)
  message(FATAL_ERROR "Could not determine plugin version from agent/Cargo.toml")
endif()

find_program(CARGO_EXECUTABLE cargo REQUIRED)

set(COPILOT_AGENT_DIR "${CMAKE_CURRENT_SOURCE_DIR}/agent")
if(DEFINED ENV{CARGO_TARGET_DIR})
  file(TO_CMAKE_PATH "$ENV{CARGO_TARGET_DIR}" COPILOT_RUST_TARGET_DIR)
else()
  set(COPILOT_RUST_TARGET_DIR "${CMAKE_CURRENT_BINARY_DIR}/rust-target")
endif()
set(COPILOT_AGENT_NAME "qtc-copilotrs-agent${CMAKE_EXECUTABLE_SUFFIX}")
# Always build the agent in release mode: a generator expression cannot
# expand to an empty cargo argument in Debug configurations.
set(COPILOT_AGENT_BUILD_TYPE "release")
set(COPILOT_AGENT_CARGO_FLAG "--release")
set(COPILOT_AGENT_SRC_BIN "${COPILOT_RUST_TARGET_DIR}/${COPILOT_AGENT_BUILD_TYPE}/${COPILOT_AGENT_NAME}")
set(COPILOT_PLUGIN_DIR "${CMAKE_BINARY_DIR}/${IDE_PLUGIN_PATH}")
set(COPILOT_AGENT_DST_BIN "${COPILOT_PLUGIN_DIR}/${COPILOT_AGENT_NAME}")

file(GLOB_RECURSE COPILOT_AGENT_SOURCES "${COPILOT_AGENT_DIR}/src/*.rs")

set(COPILOT_AGENT_TARGET_TRIPLE "")
if(DEFINED ENV{COPILOTRS_AGENT_TARGET})
  set(COPILOT_AGENT_TARGET_TRIPLE "$ENV{COPILOTRS_AGENT_TARGET}")
endif()

if(APPLE AND COPILOT_AGENT_TARGET_TRIPLE STREQUAL "" AND CMAKE_OSX_ARCHITECTURES)
  list(LENGTH CMAKE_OSX_ARCHITECTURES _num_archs)
  if(_num_archs GREATER 1)
    set(_lipo_bin "${COPILOT_PLUGIN_DIR}/${COPILOT_AGENT_NAME}")
    set(_universal_bin "${COPILOT_RUST_TARGET_DIR}/universal/${COPILOT_AGENT_NAME}")
    set(_lipo_cmds "")
    foreach(_arch IN LISTS CMAKE_OSX_ARCHITECTURES)
      set(_rust_arch "${_arch}")
      if(_arch STREQUAL "arm64")
        set(_rust_arch "aarch64")
      endif()
      set(_arch_bin "${COPILOT_RUST_TARGET_DIR}/${_rust_arch}-apple-darwin/${COPILOT_AGENT_BUILD_TYPE}/${COPILOT_AGENT_NAME}")
      list(APPEND _lipo_cmds
        COMMAND "${CARGO_EXECUTABLE}" build
                --manifest-path "${COPILOT_AGENT_DIR}/Cargo.toml"
                --target-dir "${COPILOT_RUST_TARGET_DIR}"
                --target "${_rust_arch}-apple-darwin"
                ${COPILOT_AGENT_CARGO_FLAG})
      list(APPEND _lipo_arch_bins "${_arch_bin}")
    endforeach()
    string(REPLACE ";" " " _lipo_arch_bins_str "${_lipo_arch_bins}")
    add_custom_command(
      OUTPUT "${_lipo_bin}"
      ${_lipo_cmds}
      COMMAND "${CMAKE_COMMAND}" -E make_directory "${COPILOT_PLUGIN_DIR}"
      COMMAND "${CMAKE_COMMAND}" -E make_directory "${COPILOT_RUST_TARGET_DIR}/universal"
      COMMAND lipo -create ${_lipo_arch_bins} -output "${_universal_bin}"
      COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${_universal_bin}" "${_lipo_bin}"
      DEPENDS
        "${COPILOT_AGENT_DIR}/Cargo.toml"
        "${COPILOT_AGENT_DIR}/Cargo.lock"
        ${COPILOT_AGENT_SOURCES}
      COMMENT "Building CopilotRs Rust agent (qtc-copilotrs-agent, universal)"
      VERBATIM
    )
    add_custom_target(qtc_copilotrs_agent ALL DEPENDS "${_lipo_bin}")
    install(PROGRAMS "${_lipo_bin}" DESTINATION "${IDE_PLUGIN_PATH}")
  endif()
endif()

if(NOT TARGET qtc_copilotrs_agent)
  if(COPILOT_AGENT_TARGET_TRIPLE)
    set(_agent_src_bin "${COPILOT_RUST_TARGET_DIR}/${COPILOT_AGENT_TARGET_TRIPLE}/${COPILOT_AGENT_BUILD_TYPE}/${COPILOT_AGENT_NAME}")
    set(_cargo_target_arg --target "${COPILOT_AGENT_TARGET_TRIPLE}")
  else()
    set(_agent_src_bin "${COPILOT_AGENT_SRC_BIN}")
    set(_cargo_target_arg "")
  endif()
  add_custom_command(
    OUTPUT "${COPILOT_AGENT_DST_BIN}"
    COMMAND "${CARGO_EXECUTABLE}" build
            --manifest-path "${COPILOT_AGENT_DIR}/Cargo.toml"
            --target-dir "${COPILOT_RUST_TARGET_DIR}"
            ${_cargo_target_arg}
            ${COPILOT_AGENT_CARGO_FLAG}
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${COPILOT_PLUGIN_DIR}"
    COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${_agent_src_bin}" "${COPILOT_AGENT_DST_BIN}"
    DEPENDS
      "${COPILOT_AGENT_DIR}/Cargo.toml"
      "${COPILOT_AGENT_DIR}/Cargo.lock"
      ${COPILOT_AGENT_SOURCES}
    COMMENT "Building CopilotRs Rust agent (qtc-copilotrs-agent)"
    VERBATIM
  )
  add_custom_target(qtc_copilotrs_agent ALL DEPENDS "${COPILOT_AGENT_DST_BIN}")
  install(PROGRAMS "${COPILOT_AGENT_DST_BIN}" DESTINATION "${IDE_PLUGIN_PATH}")
endif()

find_program(COPILOTRS_CCACHE_PROGRAM ccache)
set(COPILOTRS_USE_CCACHE OFF)
if(COPILOTRS_CCACHE_PROGRAM AND DEFINED ENV{GITHUB_ACTIONS}
   AND NOT CMAKE_CXX_COMPILER MATCHES "ccache"
   AND NOT CMAKE_CXX_COMPILER MATCHES "icecc")
  set(COPILOTRS_USE_CCACHE ON)
  set(CMAKE_C_COMPILER_LAUNCHER "${COPILOTRS_CCACHE_PROGRAM}")
  set(CMAKE_CXX_COMPILER_LAUNCHER "${COPILOTRS_CCACHE_PROGRAM}")
endif()

add_qtc_plugin(CopilotRs
  PLUGIN_DEPENDS
    QtCreator::Core
    QtCreator::ProjectExplorer
    QtCreator::TextEditor
  DEPENDS
    Qt::Widgets
    QtCreator::ExtensionSystem
    QtCreator::Utils
  LONG_DESCRIPTION_MD Description.md
  SOURCES
    authwidget.cpp authwidget.h
    copilotclient.cpp copilotclient.h
    copilotconstants.h
    copilotcontext.cpp copilotcontext.h
    copiloticons.h
    copilotrequests.h
    copilotrsplugin.cpp
    copilotsettings.cpp copilotsettings.h
    copilottr.h
    nextedits.cpp nextedits.h
    nexteditsuggestion.cpp nexteditsuggestion.h
)

add_dependencies(CopilotRs qtc_copilotrs_agent)

# Conversions which Qt Creator's defaults still allow. QT_NO_CAST_FROM_ASCII
# cannot be added, as headers of Qt Creator do not compile with it: write
# u"..."_s for every QString literal.
target_compile_definitions(CopilotRs PRIVATE
  QT_NO_CAST_FROM_BYTEARRAY
  QT_NO_NARROWING_CONVERSIONS_IN_CONNECT
  QT_NO_URL_CAST_FROM_STRING
)

if(COPILOTRS_USE_CCACHE)
  set_target_properties(CopilotRs PROPERTIES
    C_COMPILER_LAUNCHER "${COPILOTRS_CCACHE_PROGRAM}"
    CXX_COMPILER_LAUNCHER "${COPILOTRS_CCACHE_PROGRAM}"
  )
endif()

include(CheckIPOSupported)
check_ipo_supported(RESULT _copilotrs_ipo_supported OUTPUT _copilotrs_ipo_error LANGUAGES CXX)
if(_copilotrs_ipo_supported)
  set_target_properties(CopilotRs PROPERTIES
    INTERPROCEDURAL_OPTIMIZATION_RELEASE ON
    INTERPROCEDURAL_OPTIMIZATION_RELWITHDEBINFO ON
    INTERPROCEDURAL_OPTIMIZATION_MINSIZEREL ON
  )
endif()

if(CMAKE_CXX_COMPILER_ID MATCHES "GNU|Clang")
  target_compile_options(CopilotRs PRIVATE $<$<CONFIG:RelWithDebInfo>:-O3>)
endif()

qtc_add_resources(CopilotRs "images"
  PREFIX "/copilotrs"
  FILES
    images/copilot.png
    images/copilot@2x.png
)

get_target_property(QtCreatorCoreImported QtCreator::Core IMPORTED)
if(QtCreatorCoreImported)
  get_target_property(QtCreatorCorePath QtCreator::Core LOCATION)
  find_program(QtCreatorExecutable
    NAMES qtcreator "Qt Creator"
    PATHS
      "${QtCreatorCorePath}/../../../bin"
      "${QtCreatorCorePath}/../../../MacOS"
    NO_DEFAULT_PATH
  )
  if(QtCreatorExecutable)
    add_custom_target(RunQtCreator
      COMMAND "${QtCreatorExecutable}" -pluginpath "$<TARGET_FILE_DIR:CopilotRs>" -tcs
      DEPENDS CopilotRs qtc_copilotrs_agent
    )
    set_target_properties(RunQtCreator PROPERTIES FOLDER "qtc_runnable")
  endif()
endif()
