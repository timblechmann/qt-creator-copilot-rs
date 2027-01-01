# Downloads the parts of Qt which are needed to build the plugin.
#
#   cmake -DQT_VERSION=6.12.1 -DPLATFORM=linux_x64 -DQT_ROOT=qt6 -P download_qt.cmake
#
# PLATFORM uses the names of Qt Creator's packages: windows_x64, windows_arm64,
# linux_x64, linux_arm64 or mac_x64. An earlier complete download is reused.
# On GitHub Actions the output "qt_dir" is set to the Qt installation.
cmake_minimum_required(VERSION 3.16)

foreach(var QT_VERSION PLATFORM QT_ROOT)
  if(NOT ${var})
    message(FATAL_ERROR "${var} is not set")
  endif()
endforeach()

# repository: directory below online/qtsdkrepository
# arch: architecture in package names
# prefix: installation directory inside the archives
# build: build host in archive names
set(compiler_suffix "")
if(PLATFORM STREQUAL "windows_x64")
  set(repository "windows_x86")
  set(arch "win64_msvc2022_64")
  set(prefix "msvc_64")
  set(build "Windows-Windows_11_24H2-MSVC2022-Windows-Windows_11_24H2-X86_64")
  set(compiler_suffix "_msvc2022_64")
elseif(PLATFORM STREQUAL "windows_arm64")
  set(repository "windows_arm64")
  set(arch "win64_msvc2022_arm64")
  set(prefix "msvc2022_arm64")
  set(build "Windows-Windows_11_23H2-MSVC2022-Windows-Windows_11_23H2-AARCH64")
elseif(PLATFORM STREQUAL "linux_x64")
  set(repository "linux_x64")
  set(arch "linux_gcc_64")
  set(prefix "gcc_64")
  set(build "Linux-RHEL_9_6-GCC-Linux-RHEL_9_6-X86_64")
  set(icu "Rhel8.6-x86_64")
elseif(PLATFORM STREQUAL "linux_arm64")
  set(repository "linux_arm64")
  set(arch "linux_gcc_arm64")
  set(prefix "gcc_arm64")
  set(build "Linux-Ubuntu_24_04-GCC-Linux-Ubuntu_24_04-AARCH64")
  set(icu "Debian11.6-arm64")
elseif(PLATFORM STREQUAL "mac_x64")
  set(repository "mac_x64")
  set(arch "clang_64")
  set(prefix "macos")
  set(build "MacOS-MacOS_26-Clang-MacOS-MacOS_26-X86_64-ARM64")
else()
  message(FATAL_ERROR "Unknown platform: ${PLATFORM}")
endif()

get_filename_component(root "${QT_ROOT}" ABSOLUTE)
set(qt_dir "${root}/${QT_VERSION}/${prefix}")
set(stamp "${qt_dir}/.download-complete")

function(download url file)
  message(STATUS "Downloading ${url}")
  file(DOWNLOAD "${url}" "${file}" STATUS status)
  list(GET status 0 code)
  if(NOT code EQUAL 0)
    file(REMOVE "${file}")
    message(FATAL_ERROR "Failed to download ${url}: ${status}")
  endif()
endfunction()

function(download_and_extract url destination)
  get_filename_component(name "${url}" NAME)
  set(archive "${root}/${name}")
  download("${url}" "${archive}")
  file(MAKE_DIRECTORY "${destination}")
  execute_process(
    COMMAND "${CMAKE_COMMAND}" -E tar xf "${archive}"
    WORKING_DIRECTORY "${destination}"
    RESULT_VARIABLE result
  )
  if(NOT result EQUAL 0)
    message(FATAL_ERROR "Failed to extract ${archive}")
  endif()
  file(REMOVE "${archive}")
endfunction()

if(NOT EXISTS "${stamp}")
  string(REPLACE "." "" version "${QT_VERSION}")
  set(base_url "https://download.qt.io/online/qtsdkrepository/${repository}/desktop/qt6_${version}/qt6_${version}${compiler_suffix}")

  # The archive names start with the version of the package, which includes a
  # build timestamp.
  download("${base_url}/Updates.xml" "${root}/Updates.xml")
  file(READ "${root}/Updates.xml" updates)
  file(REMOVE "${root}/Updates.xml")
  set(package "qt.qt6.${version}.${arch}")
  string(FIND "${updates}" "<Name>${package}</Name>" position)
  if(position EQUAL -1)
    message(FATAL_ERROR "No package ${package} in ${base_url}/Updates.xml")
  endif()
  string(SUBSTRING "${updates}" ${position} -1 updates)
  string(REGEX MATCH "<Version>([^<]+)</Version>" _ "${updates}")
  set(package_version "${CMAKE_MATCH_1}")

  foreach(module qtbase qtdeclarative qttools)
    download_and_extract(
      "${base_url}/${package}/${package_version}${module}-${build}.7z" "${qt_dir}")
  endforeach()
  foreach(module qt5compat qtshadertools qttasktree)
    download_and_extract(
      "${base_url}/qt.qt6.${version}.addons.${module}.${arch}/${package_version}${module}-${build}.7z"
      "${qt_dir}")
  endforeach()
  # uic depends on ICU
  if(icu)
    download_and_extract(
      "${base_url}/${package}/${package_version}icu-linux-${icu}.7z" "${qt_dir}/lib")
  endif()

  file(TOUCH "${stamp}")
endif()

message(STATUS "Qt ${QT_VERSION} is in ${qt_dir}")
if(DEFINED ENV{GITHUB_OUTPUT})
  file(APPEND "$ENV{GITHUB_OUTPUT}" "qt_dir=${qt_dir}\n")
endif()
