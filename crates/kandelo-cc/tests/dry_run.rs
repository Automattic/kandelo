//! `-###` and the questions a build asks the compiler about itself
//! (`--version`, `-v`, `-dumpversion`, `-dumpmachine`, `-print-*`) only
//! print: the SDK driver compiles nothing for them, neither its link-time
//! glue nor the compiler plugin.
//!
//! The SDK here cannot compile either: its glue's first source is an
//! `#error`, and its plugin build script fails. A dry run still prints the
//! commands a real run would make, and the same commands without `-###`
//! show that a real run does reach those compiles.
//!
//! They run the toolchain's clang and wasm-ld (`clang -###` traces): run
//! them in `scripts/dev-shell.sh`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    dir: PathBuf,
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("kandelo-cc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for sub in ["sysroot/lib", "work", "tmp"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        // The driver requires a sysroot with a C library, and clang's
        // trace of a link the startup object; nothing here links them.
        for name in ["libc.a", "crt1.o"] {
            std::fs::write(dir.join("sysroot/lib").join(name), "").unwrap();
        }
        copy_tree(&repo.join("libc/glue"), &dir.join("glue"));
        std::fs::write(
            dir.join("glue/channel_syscall.c"),
            "#error the SDK glue was compiled\n",
        )
        .unwrap();
        copy_tree(&repo.join("sdk/src/plugin"), &dir.join("sdk/src/plugin"));
        std::fs::write(
            dir.join("sdk/src/plugin/build.sh"),
            "echo the compiler plugin was built >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("work/conftest.c"),
            "int main(void) { return 0; }\n",
        )
        .unwrap();
        Fixture {
            dir: std::fs::canonicalize(&dir).unwrap(),
        }
    }

    fn path(&self, sub: &str) -> String {
        self.dir.join(sub).to_string_lossy().into_owned()
    }

    /// Run `wasm32posix-cc ARGS` in `work` with this SDK.
    fn cc(&self, args: &[&str]) -> Output {
        self.tool("wasm32posix-cc", args)
    }

    fn tool(&self, name: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kandelo-cc"))
            .args(args)
            .current_dir(self.dir.join("work"))
            .stdin(std::process::Stdio::null())
            .env("WASM_POSIX_INVOKED_AS", name)
            .env("WASM_POSIX_SDK_ROOT", self.path("sdk"))
            .env("WASM_POSIX_SYSROOT", self.path("sysroot"))
            .env("WASM_POSIX_GLUE_DIR", self.path("glue"))
            .env("TMPDIR", self.path("tmp"))
            .env_remove("WASM_POSIX_CALLTYPES_PLUGIN")
            .output()
            .unwrap()
    }

    /// Nothing was built or left behind: no plugin cache, no temporary
    /// files.
    fn assert_untouched(&self, what: &str) {
        assert!(
            !self.dir.join("sdk/.build").exists(),
            "{what} built the compiler plugin"
        );
        let left: Vec<_> = std::fs::read_dir(self.dir.join("tmp")).unwrap().collect();
        assert!(left.is_empty(), "{what} left temporary files: {left:?}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_dry_run_link_prints_the_link_with_the_glue_and_compiles_nothing() {
    let fixture = Fixture::new("dry-run-link");
    let run = fixture.cc(&["-###", "-o", "conftest", "conftest.c"]);
    let printed = text(&run.stderr);
    assert!(run.status.success(), "{printed}");
    fixture.assert_untouched("-###");

    // The link names the glue objects where a real link compiles them, in
    // a temporary directory of the link's own, as clang's own `-###` names
    // the temporary objects of its compile jobs. Neither is left behind.
    let link = printed
        .lines()
        .find(|line| line.contains("wasm-ld"))
        .unwrap_or_else(|| panic!("no link printed:\n{printed}"));
    let glue = link
        .split('"')
        .find(|arg| arg.ends_with("/channel_syscall.o"))
        .unwrap_or_else(|| panic!("the link names no glue:\n{link}"));
    let glue_dir = Path::new(glue).parent().unwrap();
    assert_eq!(
        glue_dir.parent().unwrap(),
        fixture.dir.join("tmp"),
        "{glue}"
    );
    assert!(
        glue_dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("kandelo-glue-"),
        "{glue}"
    );
    // The compile job names the plugin a real compile would build and load.
    let plugin = fixture.path("sdk/.build/calltypes-plugin/");
    assert!(
        printed
            .lines()
            .any(|line| line.contains("-cc1") && line.contains(&plugin)),
        "no compile job names the plugin under {plugin}:\n{printed}"
    );

    // Without `-###` the same link builds the plugin first, and with a
    // plugin it compiles the glue.
    let real = fixture.cc(&["-o", "conftest", "conftest.c"]);
    assert!(!real.status.success());
    assert!(
        text(&real.stderr).contains("the compiler plugin was built"),
        "{}",
        text(&real.stderr)
    );
    let plugin_file = fixture.dir.join("plugin");
    std::fs::write(&plugin_file, "").unwrap();
    let real = Command::new(env!("CARGO_BIN_EXE_kandelo-cc"))
        .args(["-o", "conftest", "conftest.c"])
        .current_dir(fixture.dir.join("work"))
        .env("WASM_POSIX_INVOKED_AS", "wasm32posix-cc")
        .env("WASM_POSIX_SDK_ROOT", fixture.path("sdk"))
        .env("WASM_POSIX_SYSROOT", fixture.path("sysroot"))
        .env("WASM_POSIX_GLUE_DIR", fixture.path("glue"))
        .env("TMPDIR", fixture.path("tmp"))
        .env("WASM_POSIX_CALLTYPES_PLUGIN", &plugin_file)
        .output()
        .unwrap();
    assert!(!real.status.success());
    assert!(
        text(&real.stderr).contains("compiling SDK glue failed"),
        "{}",
        text(&real.stderr)
    );
}

#[test]
fn a_dry_run_compile_does_not_build_the_compiler_plugin() {
    let fixture = Fixture::new("dry-run-compile");
    let run = fixture.cc(&["-###", "-c", "conftest.c", "-o", "conftest.o"]);
    assert!(run.status.success(), "{}", text(&run.stderr));
    assert!(text(&run.stderr).contains("-cc1"), "{}", text(&run.stderr));
    fixture.assert_untouched("-### -c");
}

#[test]
fn questions_about_the_compiler_compile_nothing() {
    let fixture = Fixture::new("dry-run-queries");
    for args in [
        &["--version"][..],
        &["-v"],
        &["-dumpversion"],
        &["-dumpmachine"],
        &["-print-resource-dir"],
        &["-print-search-dirs"],
        &["-print-prog-name=ld"],
        &["-print-file-name=libc.a"],
        &["-print-libgcc-file-name"],
        &["-print-target-triple"],
    ] {
        let run = fixture.cc(args);
        assert!(run.status.success(), "{args:?}: {}", text(&run.stderr));
        fixture.assert_untouched(&format!("{args:?}"));
    }
}

/// `cpp` is clang's preprocessor mode: it reads a file or standard input,
/// links nothing, and needs neither the glue nor the compiler plugin.
#[test]
fn cpp_only_preprocesses() {
    let fixture = Fixture::new("cpp");
    std::fs::write(
        fixture.dir.join("work/template.in"),
        "#define NAME value\nNAME a/**/b\n",
    )
    .unwrap();
    // The options X.Org's configure scripts give the preprocessor for files
    // that aren't C.
    let run = fixture.tool("cpp", &["-undef", "-traditional", "template.in"]);
    assert!(run.status.success(), "{}", text(&run.stderr));
    assert!(text(&run.stdout).contains("value ab"), "{}", text(&run.stdout));
    assert_eq!(text(&run.stderr), "");

    let run = fixture.tool("cpp", &[]);
    assert!(run.status.success(), "{}", text(&run.stderr));
    assert!(text(&run.stdout).contains("<stdin>"), "{}", text(&run.stdout));
    fixture.assert_untouched("cpp");
}
