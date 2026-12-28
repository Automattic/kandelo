# CMake platform identity for Kandelo, shared by every CMake build in the
# repository (the SDK toolchain file, and builds such as libcxx that drive
# clang directly). Kandelo is a POSIX Unix; saying so here lets upstream CMake
# projects take their generic Unix paths without a Kandelo-named branch.
# `Generic` hid that: libc++abi, for example, then skipped
# cxa_thread_atexit.cpp, leaving thread_local destructors undefined.
# Kandelo is a POSIX-compatible Unix platform targeting WebAssembly.
set(UNIX 1)
set(CMAKE_EXECUTABLE_SUFFIX ".wasm")
set(CMAKE_STATIC_LIBRARY_PREFIX "lib")
set(CMAKE_STATIC_LIBRARY_SUFFIX ".a")
foreach(_lang C CXX)
  set(CMAKE_SHARED_LIBRARY_SONAME_${_lang}_FLAG "-Wl,-soname,")
  set(CMAKE_SHARED_LIBRARY_RUNTIME_${_lang}_FLAG "-Wl,-rpath,")
  set(CMAKE_SHARED_LIBRARY_RUNTIME_${_lang}_FLAG_SEP ":")
  # ENABLE_EXPORTS: an executable exports its symbols, and the libc functions
  # it links, to the dlopen(3) modules it loads.
  set(CMAKE_EXE_EXPORTS_${_lang}_FLAG "-Wl,--export-dynamic")
endforeach()
# Link each program and library with the run path it is installed with. CMake
# otherwise links for the build tree and replaces the path on install, which
# it can do only for ELF and XCOFF files: with Ninja, configuring a project
# that sets INSTALL_RPATH, such as LLVM, stops. A cross build never runs what
# it built from the build tree, so nothing needs the other path.
if(NOT DEFINED CMAKE_BUILD_WITH_INSTALL_RPATH)
  set(CMAKE_BUILD_WITH_INSTALL_RPATH ON)
endif()
