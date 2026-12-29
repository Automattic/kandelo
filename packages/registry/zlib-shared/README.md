# zlib-shared

zlib's own test programs, `example` and `minigzip`, linked against zlib as a
shared library. zlib's unmodified `configure` and Makefile build all three
with `-fkandelo-shared-libraries` and make the library shared by default
([programs that share libraries](../../../docs/sdk-guide.md#programs-that-share-libraries)).

The package is a test: `host/node/test/zlib-shared.test.ts` runs the programs. No
image installs it. Other packages keep linking the static `zlib` package.
zlib has 128 functions, and sharing pays off from about 10,000.

The recipe passes two things zlib cannot find out in a cross build:
`--uname=Kandelo`, because `configure` otherwise asks the build machine, and
the `LDSHARED` command it uses on the BSDs, because it has no entry for
Kandelo.
