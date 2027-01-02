# CMake toolchain for the Kandelo wasm32 POSIX SDK.
set(KANDELO_SDK_ARCH wasm32)
set(KANDELO_SDK_TOOL_PREFIX wasm32-kandelo)
include("${CMAKE_CURRENT_LIST_DIR}/kandelo-toolchain-common.cmake")
