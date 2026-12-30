import { describe, expect, it } from "vitest";

import { tryResolveBinary } from "../../../../host/src/shared/binary-resolver";
import { runCentralizedProgram } from "../../../../host/test/centralized-test-helper";

const rubyBinary = tryResolveBinary("programs/ruby/ruby.wasm");

// Homebrew loads bootsnap at startup, and bootsnap's compile cache stores
// its keys with msgpack. build-ruby.sh links both gems' C extensions into
// ruby.wasm, as Homebrew's Portable Ruby does, and installs their Ruby
// libraries in the runtime archive. This program uses only the extensions,
// so it runs without the archive.
//
// The compile cache is bootsnap's own file I/O: the first fetch misses,
// stores the handler's result through mkstemp and rename, and the second
// reads it back without calling input_to_storage again.
const PROGRAM = `
# bootsnap.rb and compile_cache.rb define these before the extension loads.
module Bootsnap
  RUBY_CACHE_KEY = RUBY_DESCRIPTION
  module CompileCache
    UNCOMPILABLE = Object.new
  end
end
require "bootsnap/bootsnap"
require "msgpack/msgpack"

source = "/tmp/bootsnap-source.rb"
File.write(source, "puts 1\\n")
handler = Module.new do
  @stored = 0
  class << self
    attr_reader :stored
    def input_to_storage(input, _path) = (@stored += 1; "stored:#{input}")
    def storage_to_output(storage, _args) = storage
    def input_to_output(input, _path, _args) = input
  end
end
2.times do
  puts "FETCH #{Bootsnap::CompileCache::Native.fetch("/tmp/bootsnap-cache", "test", source, handler, nil).inspect}"
end
puts "STORED #{handler.stored}"

Dir.mkdir("/tmp/bootsnap-scan")
Dir.mkdir("/tmp/bootsnap-scan/sub")
File.write("/tmp/bootsnap-scan/feature.rb", "")
puts "SCAN #{Bootsnap::LoadPathCache::Native.scan_dir("/tmp/bootsnap-scan").inspect}"

packer = MessagePack::Packer.new
packer.write({ "a" => [1, 2.5, nil] })
unpacker = MessagePack::Unpacker.new
unpacker.feed(packer.to_s)
puts "MSGPACK #{unpacker.read.inspect}"
`;

describe.skipIf(!rubyBinary)("Homebrew's bootsnap and msgpack in Ruby on Kandelo", () => {
  it("caches a compiled file, scans a directory and round-trips msgpack", async () => {
    const result = await runCentralizedProgram({
      programPath: rubyBinary!,
      argv: ["ruby", "--disable-gems", "-e", PROGRAM],
      env: ["HOME=/tmp", "TMPDIR=/tmp"],
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toBe([
      'FETCH "stored:puts 1\\n"',
      'FETCH "stored:puts 1\\n"',
      "STORED 1",
      'SCAN [["feature.rb"], ["sub"]]',
      'MSGPACK {"a" => [1, 2.5, nil]}',
      "",
    ].join("\n"));
  });
});
