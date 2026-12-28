import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join, resolve } from "node:path";
import { expect, it } from "vitest";

const repo = resolve(import.meta.dirname, "../..");

it.each([
  ["wasm32", "sysroot", "kandelo-toolchain.cmake", 4],
  ["wasm64", "sysroot64", "kandelo-wasm64-toolchain.cmake", 8],
] as const)("%s CMake toolchain identifies Kandelo and links probes", (_arch, sysroot, toolchain, pointerSize) => {
  const dir = mkdtempSync(join(tmpdir(), "kandelo-cmake-toolchain-"));
  const build = join(dir, "build");
  const env = {
    ...process.env,
    PATH: [join(repo, "sdk", "bin"), process.env.PATH].join(delimiter),
    WASM_POSIX_SYSROOT: join(repo, sysroot),
  };

  try {
    writeFileSync(join(dir, "CMakeLists.txt"), `
cmake_minimum_required(VERSION 3.18)
project(sdk_probe C)

if(NOT CMAKE_SYSTEM_NAME STREQUAL "Kandelo" OR NOT UNIX STREQUAL "1")
  message(FATAL_ERROR "Expected Kandelo Unix, got \${CMAKE_SYSTEM_NAME} UNIX=\${UNIX}")
endif()
if(NOT CMAKE_SIZEOF_VOID_P EQUAL ${pointerSize})
  message(FATAL_ERROR "Unexpected pointer size \${CMAKE_SIZEOF_VOID_P}")
endif()
if(NOT CMAKE_TRY_COMPILE_TARGET_TYPE STREQUAL "EXECUTABLE")
  message(FATAL_ERROR "Feature probes must link executables")
endif()

include(CheckFunctionExists)
check_function_exists(puts HAVE_PUTS)
check_function_exists(kandelo_test_missing_function HAVE_MISSING_FUNCTION)
if(NOT HAVE_PUTS OR HAVE_MISSING_FUNCTION)
  message(FATAL_ERROR "Incorrect link probes: puts=\${HAVE_PUTS} missing=\${HAVE_MISSING_FUNCTION}")
endif()

# Stops with an error if link-time optimization doesn't work.
include(CheckIPOSupported)
check_ipo_supported(LANGUAGES C)
set(CMAKE_INTERPROCEDURAL_OPTIMIZATION ON)
add_library(message STATIC message.c)
add_executable(sdk_probe main.c)
target_link_libraries(sdk_probe message)
`);
    writeFileSync(join(dir, "message.c"), 'const char *message(void) { return "SDK"; }\n');
    writeFileSync(join(dir, "main.c"), '#include <stdio.h>\nconst char *message(void);\nint main(void) { return puts(message()); }\n');
    execFileSync("cmake", [
      "-S", dir, "-B", build,
      `-DCMAKE_TOOLCHAIN_FILE=${join(repo, "sdk", "cmake", toolchain)}`,
    ], { env });
    execFileSync("cmake", ["--build", build], { env });

    expect(readFileSync(join(build, "sdk_probe.wasm")).subarray(0, 4)).toEqual(
      Buffer.from([0, 0x61, 0x73, 0x6d]),
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}, 120_000);

it.each(["Ninja", "Unix Makefiles"])("%s builds install a run path, as LLVM's do", (generator) => {
  const dir = mkdtempSync(join(tmpdir(), "kandelo-cmake-rpath-"));
  const [build, prefix] = [join(dir, "build"), join(dir, "prefix")];
  const env = {
    ...process.env,
    PATH: [join(repo, "sdk", "bin"), process.env.PATH].join(delimiter),
    WASM_POSIX_SYSROOT: join(repo, "sysroot"),
  };

  try {
    writeFileSync(join(dir, "CMakeLists.txt"), `
cmake_minimum_required(VERSION 3.18)
project(run_path C)
add_library(message SHARED message.c)
add_library(greeting SHARED greeting.c)
target_link_libraries(greeting message)
set_target_properties(greeting PROPERTIES INSTALL_RPATH "/opt/greeting/lib")
install(TARGETS message greeting LIBRARY DESTINATION lib)
`);
    writeFileSync(join(dir, "message.c"), 'const char *message(void) { return "SDK"; }\n');
    writeFileSync(join(dir, "greeting.c"), 'const char *message(void);\nconst char *greeting(void) { return message(); }\n');
    execFileSync("cmake", [
      "-G", generator, "-S", dir, "-B", build, `-DCMAKE_INSTALL_PREFIX=${prefix}`,
      `-DCMAKE_TOOLCHAIN_FILE=${join(repo, "sdk", "cmake", "kandelo-toolchain.cmake")}`,
    ], { env });
    execFileSync("cmake", ["--build", build, "--target", "install"], { env });

    const library = readFileSync(join(prefix, "lib", "libgreeting.so"));
    expect(library.includes("/opt/greeting/lib")).toBe(true);
    // The build machine's own directory means nothing in Kandelo.
    expect(library.includes(build)).toBe(false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}, 120_000);
