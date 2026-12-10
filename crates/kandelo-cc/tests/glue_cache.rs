use kandelo_cc::driver::TempDir;
use kandelo_cc::glue_cache::{GlueCache, compile_key};
use std::fs;
use std::path::Path;

fn objects() -> Vec<String> {
    vec!["channel_syscall.o".into(), "compiler_rt.o".into()]
}

fn write_objects(dir: &Path, contents: &str) {
    for name in objects() {
        fs::write(dir.join(&name), format!("{contents} {name}")).unwrap();
    }
}

fn entries(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_link_reuses_the_objects_an_earlier_link_compiled() {
    let root = TempDir::new("glue-cache-test-").unwrap();
    let cache = GlueCache::at(root.path().join("sdk-glue"));
    let first = TempDir::new("glue-first-").unwrap();
    let second = TempDir::new("glue-second-").unwrap();

    assert!(!cache.restore("key", &objects(), second.path()));
    write_objects(first.path(), "compiled");
    cache.store("key", &objects(), first.path());

    assert!(cache.restore("key", &objects(), second.path()));
    for name in objects() {
        assert_eq!(
            fs::read(second.path().join(&name)).unwrap(),
            fs::read(first.path().join(&name)).unwrap()
        );
    }
    assert!(!cache.restore("other", &objects(), second.path()));
}

#[test]
fn the_first_published_entry_stays_and_no_staging_is_left_behind() {
    let root = TempDir::new("glue-cache-test-").unwrap();
    let cache = GlueCache::at(root.path().to_path_buf());
    let first = TempDir::new("glue-first-").unwrap();
    let second = TempDir::new("glue-second-").unwrap();
    let restored = TempDir::new("glue-restored-").unwrap();

    write_objects(first.path(), "first");
    write_objects(second.path(), "second");
    cache.store("key", &objects(), first.path());
    cache.store("key", &objects(), second.path());

    assert!(cache.restore("key", &objects(), restored.path()));
    assert_eq!(
        fs::read_to_string(restored.path().join("compiler_rt.o")).unwrap(),
        "first compiler_rt.o"
    );
    assert_eq!(entries(root.path()), ["key"]);
}

#[test]
fn an_entry_without_every_object_is_a_miss() {
    let root = TempDir::new("glue-cache-test-").unwrap();
    let cache = GlueCache::at(root.path().to_path_buf());
    let compiled = TempDir::new("glue-compiled-").unwrap();
    let restored = TempDir::new("glue-restored-").unwrap();

    write_objects(compiled.path(), "compiled");
    cache.store("key", &objects(), compiled.path());
    let mut more = objects();
    more.push("cxxrt_entry.o".into());
    assert!(!cache.restore("key", &more, restored.path()));
}

#[test]
fn nothing_is_published_when_an_object_is_missing() {
    let root = TempDir::new("glue-cache-test-").unwrap();
    let cache = GlueCache::at(root.path().to_path_buf());
    let compiled = TempDir::new("glue-compiled-").unwrap();

    fs::write(compiled.path().join("channel_syscall.o"), "compiled").unwrap();
    cache.store("key", &objects(), compiled.path());
    assert!(entries(root.path()).is_empty());
}

#[test]
fn the_key_covers_the_sdk_the_compiler_the_plugin_and_the_command() {
    let dir = TempDir::new("glue-key-test-").unwrap();
    let compiler = dir.path().join("clang");
    let plugin = dir.path().join("plugin.so");
    fs::write(&compiler, "clang").unwrap();
    fs::write(&plugin, "plugin").unwrap();
    let compiler = compiler.to_str().unwrap();
    let plugin = plugin.to_str().unwrap();
    let args: Vec<String> = ["-O2", "-c", "channel_syscall.c"]
        .map(String::from)
        .to_vec();
    let key = |identity: u8, plugin: Option<&str>, args: &[String]| {
        compile_key(&[identity; 32], compiler, plugin, args).unwrap()
    };

    let base = key(1, Some(plugin), &args);
    assert_eq!(base, key(1, Some(plugin), &args));
    assert_ne!(base, key(2, Some(plugin), &args));
    assert_ne!(base, key(1, None, &args));
    let mut more = args.clone();
    more.insert(0, "-DWASM_POSIX_THREAD_SLOT_DECL=4".into());
    assert_ne!(base, key(1, Some(plugin), &more));
    // Argument boundaries are part of the key.
    let joined: Vec<String> = vec!["-O2 -c".into(), "channel_syscall.c".into()];
    assert_ne!(base, key(1, Some(plugin), &joined));

    fs::write(plugin, "rebuilt plugin").unwrap();
    let rebuilt_plugin = key(1, Some(plugin), &args);
    assert_ne!(base, rebuilt_plugin);
    fs::write(compiler, "rebuilt clang").unwrap();
    assert_ne!(rebuilt_plugin, key(1, Some(plugin), &args));

    let missing = dir.path().join("missing-clang");
    assert!(compile_key(&[1; 32], missing.to_str().unwrap(), None, &args).is_none());
}
