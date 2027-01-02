//! `kandelo-cc`: every Kandelo SDK tool, selected by the name it runs as.
//!
//! `wasm32-kandelo-<tool>` and `wasm64-kandelo-<tool>`, for the tools `cc`, `c++`,
//! `ar`, `ranlib`, `nm`, `strip`, `configure` and `pkg-config`; inside
//! Kandelo also `cc`, `c89`, `c99`, `c++`, `clang`, `clang++`, `cpp`, `gcc`
//! and `g++`. The SDK's wrapper scripts pass the name in `KANDELO_INVOKED_AS`;
//! otherwise the program's own name decides. Run as `kandelo-cc`, it offers:
//!
//!   kandelo-cc calltypes-plugin <clang>   print the compiler plugin for <clang>,
//!                                         building it if needed (used by
//!                                         builds that call clang directly)

use kandelo_cc::arch::{Language, WasmArch, detect, split_tool_name};
use kandelo_cc::driver::compiler_main;
use kandelo_cc::flags::CallTypesPlugin;
use kandelo_cc::plugin::ensure_calltypes_plugin;
use kandelo_cc::{Result, tools};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};

fn exit(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// The tool a program name selects, without its arch prefix.
fn tool_name(name: &str) -> &str {
    match split_tool_name(name) {
        // configure asks for a compiler called gcc before it asks for cc, and
        // would take the build machine's if the SDK had none.
        Some((_, "gcc")) => "cc",
        Some((_, "g++")) => "c++",
        Some((_, tool)) => tool,
        None => match name {
            "c89" | "c99" | "clang" | "gcc" => "cc",
            "clang++" | "g++" => "c++",
            other => other,
        },
    }
}

fn run_tool(tool: &str, arch: WasmArch, args: &[String]) -> Option<Result<i32>> {
    Some(match tool {
        "cc" => compiler_main(arch, Language::C, args),
        "c++" => compiler_main(arch, Language::Cxx, args),
        // The C preprocessor, which is clang under another name on FreeBSD
        // too. Clang picks this mode from its own program name, but the
        // driver runs it as clang, so ask for the mode.
        "cpp" => {
            let mut cpp_args = vec!["--driver-mode=cpp".to_string()];
            cpp_args.extend_from_slice(args);
            compiler_main(arch, Language::C, &cpp_args)
        }
        "ar" => tools::llvm_passthrough("llvm-ar", args),
        "ranlib" => tools::llvm_passthrough("llvm-ranlib", args),
        "nm" => tools::llvm_passthrough("llvm-nm", args),
        "strip" => tools::strip(args),
        "configure" => tools::configure(arch, args),
        "pkg-config" => tools::pkg_config(arch, args),
        _ => return None,
    })
}

/// `kandelo-cc --help`. The page `man kandelo-cc` shows is laid out from it.
const HELP: &str = "\
Usage: kandelo-cc calltypes-plugin CLANG
  or:  cc|c89|c99|c++|clang|clang++|gcc|g++ [CLANG-OPTION]... FILE...
  or:  cpp [CLANG-OPTION]... [FILE]
  or:  wasm32-kandelo-TOOL [ARG]...

Compile and build programs for Kandelo: the Kandelo SDK driver.

kandelo-cc is every Kandelo SDK tool; the name it runs as selects the tool.
The SDK's wrapper scripts name it in KANDELO_INVOKED_AS, which overrides
the program's own name. Each wasm32-kandelo-TOOL also exists as
wasm64-kandelo-TOOL, which targets wasm64.

  cc, c89, c99, clang, gcc, wasm32-kandelo-cc, wasm32-kandelo-gcc
         compile and link C with clang for Kandelo: the Kandelo sysroot,
         its libc and link flags, and the post-link steps a Kandelo
         program needs. Options are clang's; `cc --help` lists them.
         The gcc-aliases package links gcc and g++ to clang and
         clang++, as on macOS, for builds that run GCC by name.
  c++, clang++, g++, wasm32-kandelo-c++, wasm32-kandelo-g++
         the same for C++.
  cpp    preprocess C: FILE or standard input, to standard output or -o.
  wasm32-kandelo-ar, wasm32-kandelo-ranlib, wasm32-kandelo-nm
         run LLVM's llvm-ar, llvm-ranlib or llvm-nm with the arguments.
  wasm32-kandelo-strip
         remove nothing: for Wasm, the linker and wasm-opt decide what a
         module keeps. With -o FILE, copy the module to FILE.
  wasm32-kandelo-configure
         run ./configure with --host=wasm32-kandelo
         --prefix=/usr and the arguments, with CC, CXX, AR, RANLIB and NM
         set to the SDK's tools and CONFIG_SITE to its cross-compilation
         cache (unless already set). --print-host prints the GNU host
         for the selected architecture without running configure.
  kandelo-go-tool TOOL [ARG]...
         run Go's compiler, assembler or linker, natively if the host
         offers it, or any other TOOL as it is. For `go build -toolexec`.
  wasm32-kandelo-pkg-config
         run pkg-config on the Kandelo sysroot's .pc files and the
         Kandelo package directories in PKG_CONFIG_PATH.

Run as kandelo-cc:

  calltypes-plugin CLANG
         print the path of the compiler plugin for CLANG, building it if
         needed, for builds that run clang directly.

      --help     display this help and exit
      --version  output version information and exit
";

fn calltypes_plugin_command(args: &[String]) -> ExitCode {
    if args.len() != 2 || args[0] != "calltypes-plugin" {
        eprintln!("usage: kandelo-cc calltypes-plugin <clang>");
        return exit(2);
    }
    match ensure_calltypes_plugin(&args[1]) {
        Ok(CallTypesPlugin::Library(path)) => {
            println!("{path}");
            ExitCode::SUCCESS
        }
        Ok(CallTypesPlugin::BuiltIn) => {
            eprintln!("kandelo-cc: this compiler has the plugin built in");
            ExitCode::FAILURE
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// `kandelo-go-tool TOOL [ARG]...`: run one of Go's tools, natively if the host
/// offers it (`kandelo_cc::delegate::go`).
fn go_tool(name: &str) -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some((tool, rest)) = args.split_first() else {
        eprintln!("usage: {name} TOOL [ARG]...");
        return exit(2);
    };
    #[cfg(target_os = "kandelo")]
    if let Some(args) = args.iter().map(|arg| arg.to_str().map(str::to_string)).collect::<Option<Vec<_>>>()
        && let Some(code) = kandelo_cc::delegate::client::run(name, &args)
    {
        return exit(code);
    }
    let error = Command::new(tool).args(rest).exec();
    eprintln!("{name}: {}: {error}", tool.display());
    exit(if error.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 })
}

fn main() -> ExitCode {
    let mut argv = std::env::args_os().map(|a| a.to_string_lossy().into_owned());
    let argv0 = argv.next().unwrap_or_default();
    let args: Vec<String> = argv.collect();
    let invoked_as = std::env::var("KANDELO_INVOKED_AS")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or(argv0);
    // The name is for this process only. A child that is the SDK driver
    // again (configure running cc, which inside Kandelo is this program
    // under another name) must decide from its own name.
    // SAFETY: no other thread exists yet.
    unsafe { std::env::remove_var("KANDELO_INVOKED_AS") };
    let name = invoked_as
        .rsplit('/')
        .next()
        .unwrap_or(&invoked_as)
        .to_string();

    if name == "kandelo-cc" {
        match args.first().map(String::as_str) {
            // The build machine's half of SDK tool delegation: the computer's
            // service, which the Node host starts, and the supervisor it
            // starts for each guest connection.
            #[cfg(not(target_os = "kandelo"))]
            Some("delegate") if args.len() == 1 => {
                return exit(kandelo_cc::delegate::supervisor::supervisor_main());
            }
            #[cfg(not(target_os = "kandelo"))]
            Some("delegate") if args[1..] == ["--service"] => {
                return exit(kandelo_cc::delegate::service::service_main());
            }
            Some("--help") => {
                print!("{HELP}");
                return ExitCode::SUCCESS;
            }
            Some("--version") => {
                println!("kandelo-cc (Kandelo kandelo-cc) {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => return calltypes_plugin_command(&args),
        }
    }

    if name == kandelo_cc::delegate::go::WRAPPER {
        return go_tool(&name);
    }

    // Inside Kandelo, a host that enabled SDK tool delegation runs this tool
    // natively; otherwise (and whenever the host refuses) it runs here.
    #[cfg(target_os = "kandelo")]
    if kandelo_cc::delegate::Tool::from_driver_name(&name).is_some() {
        if let Some(code) = kandelo_cc::delegate::client::run(&name, &args) {
            return exit(code);
        }
    }

    let (arch, _) = detect(&name);
    match run_tool(tool_name(&name), arch, &args) {
        Some(Ok(code)) => exit(code),
        Some(Err(message)) => {
            eprintln!("{name}: error: {message}");
            ExitCode::FAILURE
        }
        None => {
            eprintln!("kandelo-cc: unknown SDK tool name {name:?}");
            exit(2)
        }
    }
}
