#!/usr/bin/env python3
"""Generate Node's Kandelo c-ares configuration in a private source tree.

Runs c-ares's original CMake configure against the Kandelo SDK and copies
the resulting ares_config.h to where patch 0001 makes Node's cares GYP
target look for it. It neither builds the library nor qualifies it.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import time


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def main(args):
    source, work, repository = args.source.resolve(), args.work.resolve(), args.repository.resolve()
    if source == repository or source.is_relative_to(repository / 'packages') or source.is_relative_to(repository / 'third_party'):
        raise ValueError('c-ares generation requires a private staged source tree')
    if source == work or source.is_relative_to(work) or work.is_relative_to(source):
        raise ValueError('c-ares source and configuration work roots must be disjoint')
    work.mkdir(parents=True, exist_ok=False)
    package = source / 'deps/cares'
    build = work / 'cares'
    destination = package / 'config/kandelo/ares_config.h'
    if destination.exists():
        raise ValueError('Refusing to reuse an earlier c-ares target configuration')
    toolchain = work / 'cares-toolchain.cmake'
    toolchain.write_text('include("' + str(repository / 'sdk/cmake/kandelo-toolchain.cmake') + '")\n'
                         '# Function/library probes must link, not merely archive unresolved calls.\n'
                         'set(CMAKE_TRY_COMPILE_TARGET_TYPE EXECUTABLE)\n')
    command = ['cmake', '-S', str(package), '-B', str(build),
               '-DCMAKE_TOOLCHAIN_FILE=' + str(toolchain),
               '-DCMAKE_BUILD_TYPE=Release', '-DCMAKE_C_FLAGS=-D__kandelo__=1',
               '-DCARES_SHARED=OFF', '-DCARES_STATIC=ON',
               '-DCARES_BUILD_TOOLS=OFF', '-DCARES_BUILD_TESTS=OFF',
               '-DCARES_THREADS=ON']
    log = work / 'cares-configure.log'
    start = time.monotonic()
    with log.open('w') as stream:
        result = subprocess.run(command, cwd=work, stdout=stream, stderr=subprocess.STDOUT)
    row = {'command': command, 'cwd': str(work), 'exit': result.returncode,
           'seconds': time.monotonic() - start, 'log': str(log), 'logSha256': digest(log)}
    if result.returncode:
        raise RuntimeError(json.dumps(row))
    header = build / 'ares_config.h'
    if not header.is_file():
        raise ValueError('Original c-ares configure did not produce ares_config.h')
    if not re.search(r'^#define CARES_THREADS 1$', header.read_text(), re.M):
        raise ValueError('Original c-ares configure unexpectedly removed thread safety')
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(header, destination)
    receipt = {'provider': 'c-ares', 'target': 'wasm32-unknown-kandelo', 'commands': [row],
               'header': str(destination.relative_to(source)), 'headerSha256': digest(destination),
               'linkedCapabilityChecks': True, 'nodeSourceVersion': '26.13.0', 'runtimeQualified': False}
    (work / 'cares-configuration.json').write_text(json.dumps(receipt, indent=2) + '\n')
    return 0


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('source', 'work', 'repository'):
        parser.add_argument('--' + name, type=Path, required=True)
    raise SystemExit(main(parser.parse_args()))
