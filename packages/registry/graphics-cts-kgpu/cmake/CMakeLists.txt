# Package-owned composition of the complete pinned upstream GLES2 module on
# the Rust GL driver. As in graphics-cts, no test source lists,
# registration, assertions, result policies or filters are replaced; only
# the platform port and the EGL/GLES libraries differ. The EGL module is
# not built: this package's consumer runs GLES2 only.
cmake_minimum_required(VERSION 3.20)
project(dEQP-Kandelo-kgpu LANGUAGES C CXX)
set(DE_OS DE_OS_UNIX)
set(DE_CPU DE_CPU_WASM32)
set(DE_PTR_SIZE 4)
set(DE_DEBUG 1)
set(DEQP_TARGET_NAME "Kandelo kgpu surfaceless")
set(DEQP_ANDROID_APP OFF)
set(DEQP_ANDROID_EXE OFF)
set(DEQP_SUPPORT_GLES1 OFF)
set(DEQP_SUPPORT_VG OFF)
# No DRM: the surfaceless platform opens no device node itself; the driver
# reaches the GPU through the kernel's kgpu device.
set(DEQP_SUPPORT_DRM OFF)
if(NOT KANDELO_GL_ARCHIVE)
  message(FATAL_ERROR "KANDELO_GL_ARCHIVE must name libkandelo_gl.a")
endif()
# libkandelo_gl.a defines every GLES 2.0 and EGL 1.0-1.4 entry point and
# eglGetPlatformDisplay, so it stands in for both libraries.
set(DEQP_PLATFORM_LIBRARIES "${KANDELO_GL_ARCHIVE}" c++ c++abi)
set(DEQP_EGL_LIBRARIES "${KANDELO_GL_ARCHIVE}")
set(DEQP_GLES2_LIBRARIES "${KANDELO_GL_ARCHIVE}")
set(DETHREAD_STANDALONE_TEST OFF CACHE BOOL "Separate library self-test, not a CTS module")
list(APPEND CMAKE_MODULE_PATH "${CMAKE_SOURCE_DIR}/framework/delibs/cmake")
include(framework/delibs/cmake/Defs.cmake NO_POLICY_SCOPE)
include(framework/delibs/cmake/CFlags.cmake)
add_compile_definitions(DEQP_TARGET_NAME="${DEQP_TARGET_NAME}" DE_ASSERT_FAILURE_CALLBACK DEQP_GLES2_DIRECT_LINK=1)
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
