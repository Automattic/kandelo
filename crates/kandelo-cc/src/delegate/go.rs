//! Running Go's tools natively for a Kandelo guest.
//!
//! `go build -toolexec=PROGRAM` starts each tool as `PROGRAM TOOL [ARG]...`.
//! Inside Kandelo that program is `kandelo-go-tool`, another name of the SDK
//! driver. It asks the delegation service to run the compiler, assembler or
//! linker with the build machine's own build of it, and runs the guest's when
//! the service refuses.
//!
//! As for rustc (`super::rustc`), paths are never translated, because the tools
//! write the paths they read into their output, and the native tools must be
//! built from the guest's own source. They need no patch: a Go tool takes what
//! it builds for from its environment, which the `go` command sets, and not
//! from the system it runs on.
//!
//! None of the three runs a program of the build. The linker would run a C
//! compiler for a program with C code (cgo), so those links stay in the guest.

use super::mapping::{Access, Mapper, Plan, StdoutMode};

/// The guest program, and the name that selects it.
pub const WRAPPER: &str = "kandelo-go-tool";

/// What a tool's option is followed by.
#[derive(Clone, Copy)]
enum Value {
    /// Nothing, or `=value`.
    None,
    /// A text that names no file the tool opens.
    Text,
    Read,
    Write,
    /// A file to read that names others.
    Imports,
    Embeds,
}

/// The options that the `go` command gives a tool, and the harmless ones that
/// `-gcflags`, `-asmflags` and `-ldflags` often add. A run with another stays
/// in the guest: an option may name a file or start a program.
fn option(tool: &str, name: &str) -> Option<Value> {
    Some(match (tool, name) {
        (_, "o") => Value::Write,
        ("compile", "asmhdr" | "linkobj") => Value::Write,
        ("compile", "importcfg") | ("link", "importcfg") => Value::Imports,
        ("compile", "embedcfg") => Value::Embeds,
        ("compile", "pgoprofile" | "symabis") | ("asm", "I") => Value::Read,
        ("compile", "D" | "buildid" | "c" | "goversion" | "lang" | "p" | "trimpath")
        | ("asm", "D" | "p" | "trimpath")
        // `extld` is for links that stay in the guest.
        | ("link", "X" | "buildid" | "buildmode" | "extld") => Value::Text,
        (
            "compile",
            "+" | "N" | "S" | "complete" | "dwarf" | "e" | "l" | "m" | "nolocalimports" | "pack" | "std",
        )
        | ("asm", "S" | "compiling-runtime" | "e" | "gensymabis" | "std")
        | ("link", "s" | "w") => Value::None,
        _ => return None,
    })
}

fn read(mapper: &Mapper<'_>, path: &str) -> Result<String, String> {
    mapper.same(path, Access::Read)?;
    let native = if path.starts_with('/') { path.into() } else { format!("{}/{path}", mapper.host_cwd()) };
    std::fs::read_to_string(native).map_err(|error| format!("{path}: {error}"))
}

/// The arguments in a file that the `go` command writes for a long command:
/// one a line, in double quotes if it has special characters.
fn file_arguments(text: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() {
        let mut arg = String::new();
        if chars.next_if_eq(&'"').is_some() {
            loop {
                match chars.next().ok_or("an argument file ends within quotes")? {
                    '"' => break,
                    '\\' => arg.push(chars.next_if(|c| r#""\$`"#.contains(*c)).unwrap_or('\\')),
                    c => arg.push(c),
                }
            }
        } else {
            while let Some(c) = chars.next_if(|c| *c != '\n') {
                if c.is_whitespace() || r#""'\"#.contains(c) {
                    return Err("an argument file is not as the go command writes it".into());
                }
                arg.push(c);
            }
        }
        if !matches!(chars.next(), None | Some('\n')) {
            return Err("an argument file is not as the go command writes it".into());
        }
        args.push(arg);
    }
    Ok(args)
}

/// Check the packages that an import configuration names.
fn check_imports(mapper: &Mapper<'_>, tool: &str, path: &str) -> Result<(), String> {
    for line in read(mapper, path)?.lines() {
        let Some((package, file)) = line.trim().strip_prefix("packagefile ").and_then(|entry| entry.split_once('='))
        else {
            continue;
        };
        if tool == "link" && package.trim() == "runtime/cgo" {
            return Err("the program has C code, which its linker compiles in the guest".into());
        }
        mapper.same(file, Access::Read)?;
    }
    Ok(())
}

/// Check the files to embed, in the JSON that the `go` command writes: a map
/// of patterns to names, and one of names to files. No pattern or name starts
/// with a slash.
fn check_embeds(mapper: &Mapper<'_>, path: &str) -> Result<(), String> {
    let text = read(mapper, path)?;
    if text.contains('\\') {
        return Err(format!("{path} names a file with special characters"));
    }
    for string in text.split('"').skip(1).step_by(2).filter(|string| string.starts_with('/')) {
        mapper.same(string, Access::Read)?;
    }
    Ok(())
}

/// Check a tool's arguments. Returns how many inputs they name.
fn check_arguments(mapper: &Mapper<'_>, tool: &str, args: &[String]) -> Result<usize, String> {
    let mut rest = args.iter();
    while let Some(arg) = rest.as_slice().first() {
        // As Go has it: the first that is no option starts the inputs.
        let Some(text) = arg.strip_prefix('-').filter(|text| !text.is_empty()) else { break };
        rest.next();
        let text = text.strip_prefix('-').unwrap_or(text);
        let (name, joined) = text.split_once('=').map_or((text, None), |(name, value)| (name, Some(value)));
        let kind = option(tool, name).ok_or_else(|| format!("{arg} is not delegated"))?;
        if matches!(kind, Value::None) {
            continue;
        }
        let value = match joined {
            Some(value) => value,
            None => rest.next().ok_or_else(|| format!("{arg} has no value"))?,
        };
        match kind {
            Value::Read => mapper.same(value, Access::Read)?,
            Value::Write => mapper.same(value, Access::Write)?,
            Value::Imports => check_imports(mapper, tool, value)?,
            Value::Embeds => check_embeds(mapper, value)?,
            // The linker has a C compiler make every other kind.
            Value::Text if name == "buildmode" && value != "exe" => {
                return Err(format!("the build mode {value} is not delegated"));
            }
            Value::Text | Value::None => {}
        }
    }
    for input in rest.as_slice() {
        mapper.same(input, Access::Read)?;
    }
    Ok(rest.len())
}

/// The Go installation and the name of one of its tools.
pub fn tool(path: &str) -> Result<(&str, &str), String> {
    path.rsplit_once("/pkg/tool/kandelo_wasm32/")
        .filter(|(root, tool)| root.starts_with('/') && matches!(*tool, "asm" | "compile" | "link"))
        .ok_or_else(|| format!("{path} is not a Go compiler, assembler or linker for Kandelo"))
}

/// Check a guest's command, or say why it must run in the guest. `args` are the
/// ones after the tool's path.
pub fn plan(
    mapper: &Mapper<'_>, path: &str, args: &[String], env: &[(String, String)], guest_cwd: &str,
) -> Result<Plan, String> {
    mapper.same_cwd(guest_cwd)?;
    let (root, tool) = tool(path)?;
    mapper.same(root, Access::Read)?;
    for (name, wanted) in [("GOOS", "kandelo"), ("GOARCH", "wasm32")] {
        // A native tool without these builds for its own system.
        let value = env.iter().rev().find(|(key, _)| key == name).map_or("", |(_, value)| value);
        if value != wanted {
            return Err(format!("{name} is {value:?}, not {wanted}"));
        }
    }
    let mut expanded = Vec::new();
    for arg in args {
        match arg.strip_prefix('@') {
            Some(file) => expanded.extend(file_arguments(&read(mapper, file)?)?),
            None => expanded.push(arg.clone()),
        }
    }
    if let Some(nested) = expanded.iter().find(|arg| arg.starts_with('@')) {
        return Err(format!("the argument file {nested} is named in another"));
    }
    if check_arguments(mapper, tool, &expanded)? == 0 {
        // `-V=full` and the like are about the guest's own tool.
        return Err("the command names no file to build".into());
    }
    Ok(Plan {
        args: args.to_vec(),
        host_cwd: guest_cwd.into(),
        reads_stdin: false,
        stdout: StdoutMode::Raw,
        rewrite_dependencies: Vec::new(),
        rewrite_line_markers: Vec::new(),
        local_dirs: Vec::new(),
        library_path: None,
    })
}

/// Whether the installation at `root` is the release that a native tool names.
/// Every object names the release that made it, and the linker refuses another.
#[cfg(not(target_os = "kandelo"))]
pub fn check_release(root: &str, release: &str) -> Result<(), String> {
    let path = format!("{root}/VERSION");
    let text = std::fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))?;
    match text.lines().next() {
        Some(line) if line == release => Ok(()),
        line => Err(format!("the guest's Go is {}, not the build machine's {release}", line.unwrap_or_default())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delegate::mapping::{PathMap, Root};

    /// Directories shared at their own paths: a project and an installed Go.
    struct Shared(std::path::PathBuf);

    impl Shared {
        fn new(name: &str) -> Shared {
            let dir = std::env::temp_dir().join(format!("kandelo-cc-go-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for sub in ["work/b001", "go/pkg/include", "other"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            let shared = Shared(std::fs::canonicalize(dir).unwrap());
            for file in ["work/a.go", "work/a.s", "work/fmt.a", "work/b001/_pkg_.a"] {
                shared.write(file, "");
            }
            shared
        }

        fn path(&self, sub: &str) -> String {
            self.0.join(sub).to_string_lossy().into_owned()
        }

        fn write(&self, sub: &str, text: &str) {
            std::fs::write(self.0.join(sub), text).unwrap();
        }

        fn plan_for(&self, tool: &str, args: &[&str], goos: &str) -> Result<Plan, String> {
            let root = |guest: String, host: String, writable| Root { guest, host, writable };
            let map = PathMap::new(vec![
                root(self.path("work"), self.path("work"), true),
                root(self.path("go"), self.path("go"), false),
                root("/moved".into(), self.path("other"), true),
            ])
            .unwrap();
            let cwd = self.path("work");
            let env = [("GOOS", goos), ("GOARCH", "wasm32")].map(|(key, value)| (key.to_string(), value.to_string()));
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            let tool = self.path(&format!("go/pkg/tool/kandelo_wasm32/{tool}"));
            plan(&Mapper::new(&map, &cwd)?, &tool, &args, &env, &cwd)
        }

        fn plan(&self, tool: &str, args: &[&str]) -> Result<Plan, String> {
            self.plan_for(tool, args, "kandelo")
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_go_commands_runs_are_delegated_as_they_are() {
        let shared = Shared::new("runs");
        shared.write("work/importcfg", &format!("# import config\npackagefile fmt={}\n", shared.path("work/fmt.a")));
        shared.write(
            "work/embedcfg",
            &format!("{{\"Patterns\": {{\"*.s\": [\"a.s\"]}}, \"Files\": {{\"a.s\": \"{}\"}}}}", shared.path("work/a.s")),
        );
        let (trim, include) = (format!("{}=>", shared.path("work/b001")), shared.path("go/pkg/include"));
        let (file, out) = (shared.path("work/a.go"), shared.path("work/b001/_go_.o"));
        for (tool, args) in [
            (
                "compile",
                &[
                    "-o", "b001/_go_.x", "-linkobj", &out, "-trimpath", &trim, "-p", "main", "-lang=go1.28",
                    "-complete", "-buildid", "a/a", "-dwarf=false", "-goversion", "go1.28", "-c=4", "-symabis",
                    "a.s", "-nolocalimports", "-importcfg", "importcfg", "-embedcfg", "embedcfg", "-asmhdr",
                    "b001/go_asm.h", &file, "./a.go",
                ][..],
            ),
            (
                "asm",
                &[
                    "-p", "main", "-trimpath", &trim, "-I", "b001", "-I", &include, "-D", "GOOS_kandelo", "-gensymabis",
                    "-o", "b001/symabis", "./a.s",
                ],
            ),
            (
                "link",
                &[
                    "-o", "b001/a.out", "-importcfg", "importcfg", "-s", "-w", "-X=main.version=1", "-X", "main.b=c",
                    "-buildmode=exe", "-buildid=a/b", "-extld=cc", "b001/_pkg_.a",
                ],
            ),
        ] {
            assert_eq!(shared.plan(tool, args).unwrap().args, args, "{tool}");
        }
    }

    #[test]
    fn a_path_the_build_machine_names_otherwise_stays_in_the_guest() {
        let shared = Shared::new("paths");
        shared.write("work/importcfg", "packagefile fmt=/moved/fmt.a\n");
        shared.write("work/embedcfg", "{\"Files\": {\"a\": \"/moved/a\"}}");
        for args in [
            &["-o", "/moved/a.o", "a.go"][..],
            &["-importcfg", "importcfg", "a.go"],
            &["-embedcfg=embedcfg", "a.go"],
            &["a.go", "/moved/b.go"],
        ] {
            assert!(shared.plan("compile", args).unwrap_err().contains("records the paths it uses"), "{args:?}");
        }
        let read_only = shared.path("go/a.o");
        assert!(shared.plan("compile", &["-o", &read_only, "a.go"]).unwrap_err().contains("read-only"));
    }

    #[test]
    fn what_the_driver_does_not_know_stays_in_the_guest() {
        let shared = Shared::new("refused");
        shared.write("work/importcfg", &format!("packagefile runtime/cgo={}\n", shared.path("work/fmt.a")));
        for (tool, args) in [
            ("compile", &["-V=full"][..]),
            ("compile", &["-o", "a.o"]),
            ("compile", &["-cpuprofile", "x", "a.go"]),
            ("compile", &["-o"]),
            ("link", &["-importcfg", "importcfg", "fmt.a"]),
            ("link", &["-linkmode=external", "fmt.a"]),
            ("link", &["-buildmode=c-shared", "fmt.a"]),
            ("vet", &["a.go"]),
        ] {
            assert!(shared.plan(tool, args).is_err(), "{tool} {args:?}");
        }
        assert!(shared.plan_for("compile", &["a.go"], "linux").unwrap_err().contains("GOOS"));
        shared.plan("compile", &["a.go"]).unwrap();
    }

    #[test]
    fn an_argument_file_is_checked_like_the_command() {
        let shared = Shared::new("argument-file");
        shared.write("work/args", "-p\n\"a \\\"b\\\" \\\\ \\$c\"\n\"\"\n-o\nb001/a.o\na.go\n");
        assert_eq!(
            file_arguments(&std::fs::read_to_string(shared.path("work/args")).unwrap()).unwrap(),
            ["-p", "a \"b\" \\ $c", "", "-o", "b001/a.o", "a.go"]
        );
        shared.write("work/good", "-p\n\"a b\"\na.go\n");
        shared.write("work/bad", "-V=full\n");
        shared.write("work/nested", "@good\n");
        assert_eq!(shared.plan("compile", &["@good"]).unwrap().args, ["@good"]);
        assert!(shared.plan("compile", &["@bad"]).is_err());
        assert!(shared.plan("compile", &["@nested"]).unwrap_err().contains("named in another"));
        for text in ["\"a", "'a'", "a b", "\"a\"b"] {
            assert!(file_arguments(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_installation_names_its_release() {
        let shared = Shared::new("release");
        shared.write("go/VERSION", "go1.28.1\ntime 2027-01-01T00:00:00Z\n");
        check_release(&shared.path("go"), "go1.28.1").unwrap();
        assert!(check_release(&shared.path("go"), "go1.28").unwrap_err().contains("go1.28.1"));
        assert!(check_release(&shared.path("work"), "go1.28.1").is_err());
    }
}
