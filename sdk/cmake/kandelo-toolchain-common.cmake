set(CMAKE_SYSTEM_NAME Kandelo)
set(CMAKE_SYSTEM_PROCESSOR "${KANDELO_SDK_ARCH}")

set(CMAKE_C_COMPILER ${KANDELO_SDK_TOOL_PREFIX}-cc)
set(CMAKE_CXX_COMPILER ${KANDELO_SDK_TOOL_PREFIX}-c++)
set(CMAKE_AR ${KANDELO_SDK_TOOL_PREFIX}-ar)
set(CMAKE_RANLIB ${KANDELO_SDK_TOOL_PREFIX}-ranlib)
set(CMAKE_NM ${KANDELO_SDK_TOOL_PREFIX}-nm)
set(CMAKE_STRIP ${KANDELO_SDK_TOOL_PREFIX}-strip)
# Archives of a target with INTERPROCEDURAL_OPTIMIZATION are made with these.
# CMake looks for llvm-ar beside the compiler, and check_ipo_supported() said
# no when it wasn't there.
foreach(lang C CXX)
  find_program(CMAKE_${lang}_COMPILER_AR ${KANDELO_SDK_TOOL_PREFIX}-ar)
  find_program(CMAKE_${lang}_COMPILER_RANLIB ${KANDELO_SDK_TOOL_PREFIX}-ranlib)
endforeach()

# WHY: a static archive can contain unresolved references, so CMake's
# function and library checks must link an executable through the SDK.
set(CMAKE_TRY_COMPILE_TARGET_TYPE EXECUTABLE)
list(PREPEND CMAKE_MODULE_PATH "${CMAKE_CURRENT_LIST_DIR}")

if(DEFINED ENV{WASM_POSIX_SYSROOT})
  set(CMAKE_SYSROOT "$ENV{WASM_POSIX_SYSROOT}")
  set(CMAKE_FIND_ROOT_PATH "$ENV{WASM_POSIX_SYSROOT}")
endif()

set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
