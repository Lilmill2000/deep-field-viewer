# For CMake, when a crate builds a C library for Windows on Arm (libjpeg-turbo,
# by turbojpeg-sys): the compiler is llvm-mingw's. The crate `cmake` names none on
# a PC with Windows, and CMake then takes the first gcc on PATH, WinLibs', which
# can't. native/build_app.ps1 -Arm and action.yml beside this file name it in
# CMAKE_TOOLCHAIN_FILE_aarch64_pc_windows_gnullvm, so nothing else ever reads it;
# third_party/build_deps.py names its compilers itself.
if(NOT DEFINED ENV{DFV_LLVM_MINGW})
  message(FATAL_ERROR "DFV_LLVM_MINGW names no llvm-mingw (native/build_app.ps1 -Arm -Env)")
endif()
file(TO_CMAKE_PATH "$ENV{DFV_LLVM_MINGW}/bin" dfv_llvm)
set(CMAKE_SYSTEM_NAME Windows)
set(CMAKE_SYSTEM_PROCESSOR ARM64)
set(CMAKE_C_COMPILER "${dfv_llvm}/aarch64-w64-mingw32-clang.exe")
set(CMAKE_CXX_COMPILER "${dfv_llvm}/aarch64-w64-mingw32-clang++.exe")
set(CMAKE_RC_COMPILER "${dfv_llvm}/aarch64-w64-mingw32-windres.exe")
set(CMAKE_AR "${dfv_llvm}/llvm-ar.exe" CACHE FILEPATH "")
set(CMAKE_RANLIB "${dfv_llvm}/llvm-ranlib.exe" CACHE FILEPATH "")
