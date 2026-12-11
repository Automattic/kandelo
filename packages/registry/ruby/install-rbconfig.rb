# WHY: RbConfig is generated Ruby. Set the guest toolchain before CRuby
# copies and expands the configuration for Make and runtime consumers.
path = ARGV.fetch(0)
config = File.read(path)
marker = /^  MAKEFILE_CONFIG = \{\}$/
abort "Cannot locate configuration expansion in #{path}" unless config.scan(marker).length == 1

extension_config = {
  "CC" => "cc",
  "CXX" => "c++",
  "CPP" => "$(CC) -E",
  "LD" => "cc",
  "LDSHARED" => "$(CC) -shared -fkandelo-conservative-roots",
  "LDSHAREDXX" => "$(CXX) -shared -fkandelo-conservative-roots",
  "AR" => "ar",
  "RANLIB" => "ranlib",
  "NM" => "nm",
  "STRIP" => "strip",
  "PKG_CONFIG" => "pkg-config",
  "CARGO" => "cargo",
  "SHELL" => "/bin/sh",
  "GREP" => "grep",
  "EGREP" => "grep -E",
  "MKDIR_P" => "mkdir -p",
  "MAKEDIRS" => "mkdir -p",
  "INSTALL" => "install -c",
  "CFLAGS" => "-O2",
  "CXXFLAGS" => "-O2",
  "CCDLFLAGS" => "-fPIC",
  "CPPFLAGS" => "",
  "LDFLAGS" => "",
  "DLDFLAGS" => "",
  "EXTDLDFLAGS" => "",
  "LIBRUBYARG" => "",
  "LIBS" => "",
  "DLDLIBS" => "",
}
assignments = extension_config.map { |key, value| "  CONFIG[#{key.dump}] = #{value.dump}" }
File.write(path, config.sub(marker) { (assignments << "  MAKEFILE_CONFIG = {}").join("\n") })
