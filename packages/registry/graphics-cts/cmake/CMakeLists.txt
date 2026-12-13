# Package-owned composition of the complete pinned upstream GLES2, GLES3
# and EGL modules on the Rust GL driver. No test source lists, registration,
# assertions, result policies or filters are replaced; only the root
# composition, the platform port and the EGL/GLES libraries are Kandelo's.
cmake_minimum_required(VERSION 3.20)
project(dEQP-Kandelo-kgpu LANGUAGES C CXX)
set(DE_OS DE_OS_UNIX)
set(DE_CPU DE_CPU_WASM32)
set(DE_PTR_SIZE 4)
set(DE_DEBUG 1)
set(DEQP_TARGET_NAME "Kandelo kgpu")
set(DEQP_ANDROID_APP OFF)
set(DEQP_ANDROID_EXE OFF)
set(DEQP_SUPPORT_GLES1 OFF)
set(DEQP_SUPPORT_VG OFF)
# DEQP_SUPPORT_DRM selects upstream's Linux DRM helpers for Vulkan, which
# neither module uses. The GBM platform below reaches /dev/dri through the
# SDK's libgbm and libdrm, as any GBM program does.
set(DEQP_SUPPORT_DRM OFF)
foreach(archive KANDELO_GBM_ARCHIVE KANDELO_DRM_ARCHIVE)
  if(NOT ${archive})
    message(FATAL_ERROR "${archive} must name an archive (build-graphics-cts.sh)")
  endif()
endforeach()
# EGL and GLESv2 are linked by name, as any program links them. Both names
# are the SDK sysroot's Rust driver archive (crates/kandelo-gl), which
# defines every GLES 2.0 and 3.0 entry point and every EGL entry point the
# driver serves; the first one named keeps
# every member, so the two names link one copy. libgbm and libdrm follow
# them: the platform's GBM display and windows call libgbm, and the
# driver's weak GBM window hooks resolve against the same libgbm object.
set(DEQP_PLATFORM_LIBRARIES EGL GLESv2 "${KANDELO_GBM_ARCHIVE}" "${KANDELO_DRM_ARCHIVE}" c++ c++abi)
set(DEQP_EGL_LIBRARIES EGL)
set(DEQP_GLES2_LIBRARIES GLESv2)
set(DEQP_GLES3_LIBRARIES GLESv2)
set(DETHREAD_STANDALONE_TEST OFF CACHE BOOL "Separate library self-test, not a CTS module")
list(APPEND CMAKE_MODULE_PATH "${CMAKE_SOURCE_DIR}/framework/delibs/cmake")
include(framework/delibs/cmake/Defs.cmake NO_POLICY_SCOPE)
include(framework/delibs/cmake/CFlags.cmake)
# Direct link: the GL wrappers take each entry point's address from the
# linked driver. Without it, upstream loads GLES 3.0 from a shared library
# path, which a statically linked program has no use for.
add_compile_definitions(DEQP_TARGET_NAME="${DEQP_TARGET_NAME}" DE_ASSERT_FAILURE_CALLBACK
  DEQP_GLES2_DIRECT_LINK=1 DEQP_GLES3_DIRECT_LINK=1)
include(upstream-module-macros.cmake)
set(MODULE_LIB_TARGET_POSTFIX "-package")
set(MODULE_DATA_TARGET_POSTFIX "-data")

find_package(ZLIB REQUIRED)
find_package(PNG REQUIRED)
set(PNG_LIBRARY "${PNG_LIBRARIES}")
set(PNG_INCLUDE_PATH "${PNG_INCLUDE_DIRS}")
find_library(JSONCPP_LIBRARY NAMES jsoncpp REQUIRED)
find_path(JSONCPP_INCLUDE_DIR json/json.h REQUIRED)
add_library(jsoncpp_static STATIC IMPORTED)
set_target_properties(jsoncpp_static PROPERTIES IMPORTED_LOCATION "${JSONCPP_LIBRARY}" INTERFACE_INCLUDE_DIRECTORIES "${JSONCPP_INCLUDE_DIR}")
include_directories(${PNG_INCLUDE_DIRS} ${ZLIB_INCLUDE_DIRS}
  framework/delibs/debase framework/delibs/depool framework/delibs/dethread
  framework/delibs/deutil framework/delibs/destream framework/delibs/decpp
  framework/common framework/qphelper framework/opengl framework/opengl/wrapper
  framework/referencerenderer framework/opengl/simplereference
  framework/randomshaders framework/egl framework/egl/wrapper framework/xexml)
foreach(lib debase depool dethread destream deutil decpp)
  add_subdirectory(framework/delibs/${lib})
endforeach()
add_subdirectory(framework/qphelper)
add_subdirectory(framework/common)
add_subdirectory(framework/opengl)
add_subdirectory(framework/egl)
add_subdirectory(framework/xexml)
add_subdirectory(framework/randomshaders)
add_subdirectory(framework/referencerenderer)
add_library(tcutil-platform STATIC framework/platform/tcuKandeloSurfacelessPlatform.cpp)
target_link_libraries(tcutil-platform tcutil glutil eglutil ${DEQP_PLATFORM_LIBRARIES})
add_subdirectory(modules/glshared)
add_subdirectory(modules/gles2)
add_subdirectory(modules/gles3)
add_subdirectory(modules/egl)
