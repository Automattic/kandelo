#!/usr/bin/env python3
"""Generate Node's kandelo-wasm32 OpenSSL configuration in a private source tree.

Runs OpenSSL's original Configure and Node's original generate_gypi.pl and
generate_headers.pl with Node's own option list. It prepares inputs for
Node's openssl GYP target; it neither builds the library nor qualifies it.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import time


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def make_value(makefile, name):
    # These upstream variables contain literal words and continuation lines.
    # Fail if future releases introduce Make expressions needing evaluation.
    text = re.sub(r'\\\n\s*', ' ', makefile.read_text())
    match = re.search(r'^' + re.escape(name) + r'\s*=\s*(.+)$', text, re.M)
    if not match or '$' in match[1]:
        raise ValueError('Cannot read original provider generation variable: ' + name)
    return shlex.split(match[1])


def main(args):
    source, work, repository = args.source.resolve(), args.work.resolve(), args.repository.resolve()
    if source == repository or source.is_relative_to(repository / 'packages') or source.is_relative_to(repository / 'third_party'):
        raise ValueError('OpenSSL generation requires a private staged source tree')
    if source == work or source.is_relative_to(work) or work.is_relative_to(source):
        raise ValueError('OpenSSL source and configuration work roots must be disjoint')
    work.mkdir(parents=True, exist_ok=False)

    def run(command, cwd, log, env):
        start = time.monotonic()
        with log.open('w') as stream:
            result = subprocess.run(command, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT)
        row = {'command': command, 'cwd': str(cwd), 'exit': result.returncode,
               'seconds': time.monotonic() - start, 'log': str(log), 'logSha256': digest(log)}
        if result.returncode:
            raise RuntimeError(json.dumps(row))
        return row

    package = source / 'deps/openssl'
    upstream = package / 'openssl'
    config = package / 'config'
    generated = config / 'archs/kandelo-wasm32/no-asm'
    if generated.exists():
        raise ValueError('Refusing to reuse an earlier OpenSSL target configuration')
    makefile = config / 'Makefile'
    groups = [make_value(makefile, key) for key in
              ('GEN_HEADERS', 'CRYPTO_GEN_HEADERS', 'INTERNAL_GEN_HEADERS')]
    env = os.environ.copy()
    env.update(CC='wasm32-kandelo-cc', CXX='wasm32-kandelo-c++',
               AR='wasm32-kandelo-ar', RANLIB='wasm32-kandelo-ranlib')
    commands = []
    # Like standalone OpenSSL, disable the secure heap because Wasm
    # linear memory cannot enforce its PROT_NONE guard pages.
    commands.append(run(['perl', 'Configure', *make_value(makefile, 'COPTS'),
                         'no-asm', 'no-docs', 'no-secure-memory', 'kandelo-wasm32'], upstream,
                        work / 'openssl-configure.log', env))
    commands.append(run(['perl', '-w', '-I' + str(upstream), './generate_gypi.pl',
                         'no-asm', 'kandelo-wasm32', *[' '.join(group) for group in groups]],
                        config, work / 'openssl-generate.log', env))
    templates = list((upstream / 'external/perl').glob('Text-Template-*/lib'))
    if len(templates) != 1:
        raise ValueError('Expected the pinned original Text::Template dependency')
    commands.append(run(['perl', '-I' + str(templates[0]), './generate_headers.pl',
                         *[' '.join(group) for group in groups]], config,
                        work / 'openssl-headers.log', env))
    configuration = (generated / 'include/openssl/configuration.h').read_text()
    if not re.search(r'^#\s*define OPENSSL_NO_SECURE_MEMORY\b', configuration, re.M):
        raise ValueError('Generated Kandelo OpenSSL configuration must disable the secure heap')
    for name in ('openssl.gypi', 'openssl-cl.gypi', 'openssl-fips.gypi'):
        text = (generated / name).read_text()
        for forbidden in ('-m64', '-m32', '-D__linux__'):
            if forbidden in text:
                raise ValueError('Unexpected target configuration: ' + forbidden)
    text = (generated / 'openssl.gypi').read_text()
    for forbidden in ('OPENSSL_NO_THREADS', 'OPENSSL_NO_DSO', 'OPENSSL_NO_ENGINE',
                      'OPENSSL_NO_POSIX_IO', 'OPENSSL_NO_ASYNC'):
        if forbidden in text:
            raise ValueError('Unexpected main-library feature exclusion: ' + forbidden)
    receipt = {'provider': 'OpenSSL', 'target': 'kandelo-wasm32',
               'commands': commands, 'originalMakefileSha256': digest(makefile),
               'headers': [{'path': str(path.relative_to(source)), 'sha256': digest(path)}
                           for path in sorted(generated.rglob('*')) if path.is_file()],
               'nodeSourceVersion': '26.13.0', 'runtimeQualified': False}
    (work / 'openssl-configuration.json').write_text(json.dumps(receipt, indent=2) + '\n')
    return 0


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('source', 'work', 'repository'):
        parser.add_argument('--' + name, type=Path, required=True)
    raise SystemExit(main(parser.parse_args()))
