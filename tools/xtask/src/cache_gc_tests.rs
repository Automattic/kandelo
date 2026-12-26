//! Destructive-behavior tests for `cache_gc`, all against tempdir caches.

use super::*;

const HOUR: Duration = Duration::from_secs(60 * 60);

fn key(n: u32) -> String {
    format!("{n:064x}")
}

fn set_mtime(path: &Path, when: SystemTime) {
    let since = when.duration_since(UNIX_EPOCH).unwrap();
    let stamp = rustix::fs::Timespec {
        tv_sec: since.as_secs() as _,
        tv_nsec: since.subsec_nanos() as _,
    };
    rustix::fs::utimensat(
        rustix::fs::CWD,
        path,
        &rustix::fs::Timestamps {
            last_access: stamp,
            last_modification: stamp,
        },
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    )
    .unwrap();
}

struct Cache {
    _temp: tempfile::TempDir,
    base: PathBuf,
    compiled: PathBuf,
}

fn cache() -> Cache {
    let temp = tempfile::TempDir::new().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    let compiled = base.join("source-only-v1/compiled");
    for kind in ["libs", "programs"] {
        fs::create_dir_all(compiled.join(kind)).unwrap();
    }
    Cache {
        _temp: temp,
        base,
        compiled,
    }
}

/// A generation shaped like the engine's: the content-addressed directory
/// plus the receipt sidecar at the engine's own receipt path, every mtime set
/// `unused_for` in the past. Named the way generations were before names
/// carried an ABI.
fn generation(cache: &Cache, kind: &str, name: &str, key: &str, unused_for: Duration) -> PathBuf {
    named_generation(cache, kind, &format!("{name}-1.0-rev1-wasm32"), key, unused_for)
}

/// A generation named the way `canonical_path` names libraries and programs
/// now, with the ABI segment.
fn abi_generation(
    cache: &Cache,
    kind: &str,
    name: &str,
    abi: u32,
    key: &str,
    unused_for: Duration,
) -> PathBuf {
    named_generation(
        cache,
        kind,
        &format!("{name}-1.0-rev1-wasm32-abi{abi}"),
        key,
        unused_for,
    )
}

/// `generation` with the whole name before `-<key>` given.
fn named_generation(
    cache: &Cache,
    kind: &str,
    head: &str,
    key: &str,
    unused_for: Duration,
) -> PathBuf {
    let canonical = cache.compiled.join(kind).join(format!("{head}-{key}"));
    fs::create_dir_all(canonical.join("lib")).unwrap();
    fs::write(canonical.join("lib/lib.a"), vec![7u8; 10_000]).unwrap();
    let receipt = source_only_cache_receipt_path(&canonical, key).unwrap();
    fs::write(&receipt, b"{}").unwrap();
    let then = SystemTime::now() - unused_for;
    for path in [
        canonical.join("lib/lib.a"),
        canonical.join("lib"),
        receipt,
        canonical.clone(),
    ] {
        set_mtime(&path, then);
    }
    canonical
}

fn receipt(canonical: &Path, key: &str) -> PathBuf {
    source_only_cache_receipt_path(canonical, key).unwrap()
}

/// A checkout whose published projection names nothing itself, so only the
/// root record's generation list protects anything.
fn live_checkout(cache: &Cache, keys: &[&str]) -> tempfile::TempDir {
    let checkout = tempfile::TempDir::new().unwrap();
    let checkout_path = fs::canonicalize(checkout.path()).unwrap();
    let output = checkout_path.join("local-binaries/source-only-v1");
    fs::create_dir_all(output.join(".kandelo")).unwrap();
    fs::write(output.join(PROJECTION_RELATIVE), br#"{"nodes":[]}"#).unwrap();
    record_live_root(
        &cache.base,
        &checkout_path,
        &output,
        keys.iter()
            .map(|key| LiveRootGenerationV1 {
                name: "fixture".to_string(),
                target_arch: "wasm32".to_string(),
                cache_key_sha256: key.to_string(),
            })
            .collect(),
    )
    .unwrap();
    checkout
}

fn policy() -> GcPolicy {
    GcPolicy::manual(DEFAULT_MAX_AGE, None)
}

fn below_abi(floor: u32) -> GcPolicy {
    let mut policy = policy();
    policy.below_abi = Some(floor);
    policy
}

fn above_abi(ceiling: u32) -> GcPolicy {
    let mut policy = policy();
    policy.above_abi = Some(ceiling);
    policy
}

fn apply(cache: &Cache, policy: &GcPolicy) -> GcReport {
    match collect(&cache.base, policy, true, SystemTime::now()).unwrap() {
        GcOutcome::Completed(report) => report,
        GcOutcome::Skipped => panic!("collection unexpectedly skipped"),
    }
}

fn dead_pid() -> i32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id() as i32;
    child.wait().unwrap();
    assert!(!pid_is_alive(pid));
    pid
}

#[test]
fn live_root_protects_an_old_generation() {
    let cache = cache();
    let protected_key = key(1);
    let protected = generation(&cache, "libs", "sqlite", &protected_key, 90 * DAY);
    let _checkout = live_checkout(&cache, &[&protected_key]);

    let report = apply(&cache, &policy());

    assert!(
        protected.is_dir(),
        "a generation a live checkout uses must survive at any age"
    );
    assert!(receipt(&protected, &protected_key).is_file());
    assert_eq!(report.plan.live_roots, 1);
    assert_eq!(report.plan.generations_protected_past_age, 1);
    assert!(
        report.plan.candidates.is_empty(),
        "{:?}",
        report.plan.candidates
    );
}

#[test]
fn a_dead_root_stops_protecting_and_is_removed() {
    let cache = cache();
    let old_key = key(2);
    let old = generation(&cache, "libs", "sqlite", &old_key, 90 * DAY);
    let checkout = live_checkout(&cache, &[&old_key]);
    drop(checkout); // the checkout directory is deleted

    let report = apply(&cache, &policy());

    assert!(!old.exists(), "a dead root must not protect anything");
    assert!(
        fs::read_dir(cache.base.join(ROOTS_DIR_NAME))
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(report.plan.live_roots, 0);
}

#[test]
fn projection_keys_of_a_live_root_are_protected_too() {
    let cache = cache();
    let recorded = key(3);
    let published = key(4);
    let recorded_gen = generation(&cache, "programs", "less", &recorded, 90 * DAY);
    let published_gen = generation(&cache, "programs", "less", &published, 90 * DAY);
    let checkout = live_checkout(&cache, &[&recorded]);
    let projection = fs::canonicalize(checkout.path())
        .unwrap()
        .join("local-binaries/source-only-v1")
        .join(PROJECTION_RELATIVE);
    fs::write(
        &projection,
        format!(r#"{{"nodes":[{{"cacheKeySha256":"{published}"}}]}}"#),
    )
    .unwrap();

    apply(&cache, &policy());

    assert!(recorded_gen.is_dir());
    assert!(published_gen.is_dir());
}

#[test]
fn unprotected_recent_generation_survives() {
    let cache = cache();
    let recent_key = key(5);
    let recent = generation(&cache, "libs", "readline", &recent_key, 3 * DAY);

    let report = apply(&cache, &policy());

    assert!(recent.is_dir());
    assert_eq!(report.plan.generations_recent, 1);
    assert!(report.plan.candidates.is_empty());
}

#[test]
fn a_fresh_last_used_stamp_keeps_an_old_generation() {
    let cache = cache();
    let used_key = key(6);
    let used = generation(&cache, "libs", "openssl", &used_key, 90 * DAY);
    touch_generation_last_used(&used, &used_key);

    apply(&cache, &policy());

    assert!(
        used.is_dir(),
        "a cache hit just now must count as recent use"
    );
}

#[test]
fn unprotected_old_generation_and_its_sidecars_are_removed() {
    let cache = cache();
    let old_key = key(7);
    let keep_key = key(8);
    let old = generation(&cache, "libs", "libcxx", &old_key, 30 * DAY);
    let kept = generation(&cache, "libs", "libcxx", &keep_key, DAY);
    let stamp = source_only_cache_last_used_path(&old, &old_key).unwrap();
    fs::write(&stamp, b"").unwrap();
    set_mtime(&stamp, SystemTime::now() - 30 * DAY);
    let provenance = cache_provenance_path(&old, &old_key).unwrap();
    fs::write(&provenance, b"").unwrap();
    set_mtime(&provenance, SystemTime::now() - 30 * DAY);
    // Read-only directories, as extracted upstream sources leave them.
    fs::set_permissions(old.join("lib"), fs::Permissions::from_mode(0o555)).unwrap();
    set_mtime(&old, SystemTime::now() - 30 * DAY);

    let report = apply(&cache, &policy());

    assert!(!old.exists());
    assert!(!receipt(&old, &old_key).exists());
    assert!(!stamp.exists());
    assert!(!provenance.exists());
    assert!(kept.is_dir() && receipt(&kept, &keep_key).is_file());
    assert!(
        report.reclaimed_bytes >= 10_000,
        "{}",
        report.reclaimed_bytes
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let trash = cache.base.join(TRASH_DIR_NAME);
    assert!(
        fs::read_dir(&trash)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true)
    );
}

#[test]
fn dead_pid_old_debris_is_removed_and_live_or_young_debris_kept() {
    let cache = cache();
    let libs = cache.compiled.join("libs");
    let base_name = format!("icu-74.2-rev8-wasm32-{}", key(9));
    let dead = dead_pid();
    let live = std::process::id() as i32;
    let dead_old = libs.join(format!(".{base_name}.work-{dead}-1"));
    let dead_stage = libs.join(format!(".{base_name}.build-stage-{dead}-0"));
    let live_old = libs.join(format!(".{base_name}.work-{live}-1"));
    let dead_young = libs.join(format!(".{base_name}.work-{dead}-2"));
    let dispose = libs.join(format!(".source-only-dispose-{dead}-3"));
    for dir in [&dead_old, &dead_stage, &live_old, &dead_young, &dispose] {
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/file.c"), b"int x;").unwrap();
        fs::set_permissions(dir.join("src"), fs::Permissions::from_mode(0o555)).unwrap();
    }
    for dir in [&dead_old, &dead_stage, &live_old, &dispose] {
        set_mtime(dir, SystemTime::now() - 2 * DAY);
    }

    let report = apply(&cache, &policy());

    assert!(!dead_old.exists() && !dead_stage.exists() && !dispose.exists());
    assert!(
        live_old.is_dir(),
        "debris of a running process must be kept"
    );
    assert!(
        dead_young.is_dir(),
        "debris younger than a day must be kept"
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    // The kept fixtures are read-only; make them removable for TempDir.
    for dir in [&live_old, &dead_young] {
        fs::set_permissions(dir.join("src"), fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn orphan_receipt_is_removed_after_the_grace_period() {
    let cache = cache();
    let orphan_key = key(10);
    let young_key = key(11);
    let programs = cache.compiled.join("programs");
    let orphan_canonical = programs.join(format!("m4-1.4.19-rev3-wasm32-{orphan_key}"));
    let young_canonical = programs.join(format!("m4-1.4.19-rev3-wasm32-{young_key}"));
    let orphan = receipt(&orphan_canonical, &orphan_key);
    let young = receipt(&young_canonical, &young_key);
    fs::write(&orphan, b"{}").unwrap();
    fs::write(&young, b"{}").unwrap();
    set_mtime(&orphan, SystemTime::now() - 2 * DAY);

    apply(&cache, &policy());

    assert!(!orphan.exists());
    assert!(
        young.is_file(),
        "a young orphan receipt may be a store in progress"
    );
}

#[test]
fn a_held_build_lock_makes_collection_skip() {
    let cache = cache();
    let old = generation(&cache, "libs", "zlib", &key(12), 90 * DAY);
    let build = CacheUseLock::acquire_shared(&cache.base, "test build").unwrap();

    let outcome = collect(&cache.base, &policy(), true, SystemTime::now()).unwrap();

    assert!(matches!(outcome, GcOutcome::Skipped));
    assert!(
        old.is_dir(),
        "nothing may be removed while a build holds the cache"
    );
    drop(build);
    apply(&cache, &policy());
    assert!(!old.exists());
}

#[test]
fn build_locks_stay_with_their_generation_and_go_only_when_idle() {
    use crate::cache_key_lock::{KeyBuildLock, build_lock_path};
    let cache = cache();
    let libs = cache.compiled.join("libs");
    let two_days_ago = SystemTime::now() - 2 * DAY;
    // The generation is cached and recently used: its lock stays at any age.
    let cached = generation(&cache, "libs", "zlib", &key(40), HOUR);
    // The generation is collected in this pass: its idle lock goes with it.
    let collected = generation(&cache, "libs", "zlib", &key(41), 90 * DAY);
    // No generation: an old idle lock goes, a held or young one stays.
    let idle = libs.join(format!("zlib-1.0-rev1-wasm32-{}", key(42)));
    let held = libs.join(format!("zlib-1.0-rev1-wasm32-{}", key(43)));
    let young = libs.join(format!("zlib-1.0-rev1-wasm32-{}", key(44)));
    let lock = |canonical: &Path| build_lock_path(canonical).unwrap();
    for canonical in [&cached, &collected, &idle, &held, &young] {
        fs::write(lock(canonical), b"").unwrap();
    }
    for canonical in [&cached, &collected, &idle, &held] {
        set_mtime(&lock(canonical), two_days_ago);
    }
    let (holder, waited) = KeyBuildLock::acquire(&held, |_| {}).unwrap();
    assert!(!waited);

    let report = apply(&cache, &policy());

    assert!(lock(&cached).is_file(), "a cached generation keeps its lock");
    assert!(!collected.exists() && !lock(&collected).exists());
    assert!(!lock(&idle).exists(), "an idle orphan lock is reclaimed");
    assert!(lock(&held).is_file(), "a held lock must never be removed");
    assert!(lock(&young).is_file(), "an orphan lock younger than a day stays");
    assert_eq!(report.plan.unrecognized_entries, 0, "lock files are recognized");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let reclaimed_locks = report
        .plan
        .candidates
        .iter()
        .filter(|candidate| candidate.category == Category::BuildLock)
        .count();
    assert_eq!(reclaimed_locks, 2);
    drop(holder);
}

#[test]
fn dry_run_removes_nothing() {
    let cache = cache();
    let old_key = key(13);
    let old = generation(&cache, "libs", "zlib", &old_key, 90 * DAY);
    let debris = cache.compiled.join("libs").join(format!(
        ".zlib-1.0-rev1-wasm32-{old_key}.work-{}-1",
        dead_pid()
    ));
    fs::create_dir_all(&debris).unwrap();
    set_mtime(&debris, SystemTime::now() - 2 * DAY);

    let outcome = collect(&cache.base, &policy(), false, SystemTime::now()).unwrap();

    let GcOutcome::Completed(report) = outcome else {
        panic!("dry run skipped");
    };
    assert!(!report.applied);
    assert!(report.plan.candidates.iter().any(|c| c.path == old));
    assert!(report.plan.candidates.iter().any(|c| c.path == debris));
    assert!(report.reclaimed_bytes >= 10_000);
    assert!(old.is_dir() && receipt(&old, &old_key).is_file() && debris.is_dir());
    assert!(!cache.base.join(TRASH_DIR_NAME).exists());
    assert!(
        !cache.base.join(LOCK_FILE_NAME).exists(),
        "a dry run takes no lock"
    );
}

#[test]
fn max_size_evicts_least_recently_used_unprotected_generations() {
    let cache = cache();
    let oldest = generation(&cache, "libs", "a", &key(14), 5 * DAY);
    let middle = generation(&cache, "libs", "b", &key(15), 4 * DAY);
    let newest = generation(&cache, "libs", "c", &key(16), 3 * DAY);
    let today = generation(&cache, "libs", "d", &key(17), HOUR);
    let protected_key = key(18);
    let protected = generation(&cache, "libs", "e", &protected_key, 9 * DAY);
    let _checkout = live_checkout(&cache, &[&protected_key]);
    let one = disk_usage(&oldest);
    // Room for three generations: the protected one, today's, and one more.
    let budget = 3 * one + one / 2;

    let report = apply(&cache, &GcPolicy::manual(DEFAULT_MAX_AGE, Some(budget)));

    assert!(!oldest.exists() && !middle.exists());
    assert!(newest.is_dir() && today.is_dir() && protected.is_dir());
    assert!(report.plan.budget_shortfall.is_none());

    // Below what today's and the protected generation need, neither may go.
    let report = apply(&cache, &GcPolicy::manual(DEFAULT_MAX_AGE, Some(one)));
    assert!(!newest.exists());
    assert!(today.is_dir() && protected.is_dir());
    assert!(report.plan.budget_shortfall.is_some());
}

#[test]
fn automatic_collection_runs_at_most_once_per_interval() {
    let cache = cache();
    let first = generation(&cache, "libs", "a", &key(19), 60 * DAY);
    let now = SystemTime::now();

    let outcome = auto_collect(&cache.base, now).unwrap();
    assert!(matches!(outcome, Some(GcOutcome::Completed(_))));
    assert!(!first.exists());

    let second = generation(&cache, "libs", "b", &key(20), 60 * DAY);
    assert!(
        auto_collect(&cache.base, now + 23 * HOUR)
            .unwrap()
            .is_none()
    );
    assert!(
        second.is_dir(),
        "a second run inside the interval must not collect"
    );

    let outcome = auto_collect(&cache.base, now + 25 * HOUR).unwrap();
    assert!(matches!(outcome, Some(GcOutcome::Completed(_))));
    assert!(!second.exists());
}

#[test]
fn automatic_collection_uses_the_conservative_age() {
    let cache = cache();
    let twenty_days = generation(&cache, "libs", "a", &key(21), 20 * DAY);
    auto_collect(&cache.base, SystemTime::now()).unwrap();
    assert!(twenty_days.is_dir());
}

#[test]
fn automatic_collection_skips_while_a_build_holds_the_lock_and_retries() {
    let cache = cache();
    let old = generation(&cache, "libs", "a", &key(22), 60 * DAY);
    let build = CacheUseLock::acquire_shared(&cache.base, "test build").unwrap();
    let now = SystemTime::now();
    assert!(matches!(
        auto_collect(&cache.base, now).unwrap(),
        Some(GcOutcome::Skipped)
    ));
    assert!(old.is_dir());
    drop(build);
    // A skipped run leaves no stamp, so the next build retries.
    assert!(matches!(
        auto_collect(&cache.base, now + HOUR).unwrap(),
        Some(GcOutcome::Completed(_))
    ));
    assert!(!old.exists());
}

#[test]
fn auto_gc_env_values() {
    for off in ["0", "false", "NO", "off"] {
        assert!(auto_gc_disabled(Some(std::ffi::OsStr::new(off))), "{off}");
    }
    for on in ["1", "yes", ""] {
        assert!(!auto_gc_disabled(Some(std::ffi::OsStr::new(on))), "{on}");
    }
    assert!(!auto_gc_disabled(None));
}

#[test]
fn last_used_stamp_is_rate_limited() {
    let temp = tempfile::TempDir::new().unwrap();
    let stamp = temp.path().join(".x.kandelo-last-used");
    let now = SystemTime::now();
    assert!(refresh_last_used_stamp(&stamp, now).unwrap());
    assert!(!refresh_last_used_stamp(&stamp, now + HOUR / 2).unwrap());
    assert!(refresh_last_used_stamp(&stamp, now + 2 * HOUR).unwrap());
    let modified = fs::metadata(&stamp).unwrap().modified().unwrap();
    assert_eq!(modified, now + 2 * HOUR);
}

#[test]
fn stale_trash_from_a_dead_collector_is_removed() {
    let cache = cache();
    let run = cache
        .base
        .join(TRASH_DIR_NAME)
        .join(format!("{}-1", dead_pid()));
    fs::create_dir_all(run.join("0-leftover")).unwrap();
    apply(&cache, &policy());
    assert!(!run.exists());
}

#[test]
fn name_parsing() {
    let k = key(23);
    assert_eq!(
        generation_key(&format!("zlib-1.3.1-rev3-wasm32-{k}")),
        Some(k.as_str())
    );
    assert_eq!(generation_key(&format!(".zlib-{k}")), None);
    assert_eq!(generation_key("zlib-1.3.1"), None);
    let dotfile = format!(".zlib-1.3.1-rev3-wasm32-{k}.work-12-3");
    let basename = format!("zlib-1.3.1-rev3-wasm32-{k}");
    assert_eq!(
        split_generation_dotfile(&dotfile),
        Some((basename.as_str(), k.as_str(), "work-12-3"))
    );
    assert_eq!(debris_pid("work-12-3", "work-"), Some(12));
    assert_eq!(debris_pid("build-stage-x-3", "build-stage-"), None);
    assert_eq!(parse_size("200G").unwrap(), 200 << 30);
    assert_eq!(parse_size("1536MiB").unwrap(), 1536 << 20);
    assert_eq!(parse_size("4096").unwrap(), 4096);
    assert!(parse_size("12Q").is_err());

    let named = format!("zlib-1.3.1-rev3-wasm32-abi46-{k}");
    assert_eq!(generation_key(&named), Some(k.as_str()));
    assert_eq!(generation_named_abi(&named), Some(46));
    assert_eq!(generation_named_abi(&basename), None);
    assert_eq!(generation_named_abi(&format!("pcre2-source-10.42-rev1-{k}")), None);
    assert_eq!(generation_named_abi(&format!("zlib-1.3.1-rev3-wasm32-abi-{k}")), None);
    assert_eq!(generation_named_abi(&format!("zlib-1.3.1-rev3-wasm32-abi4x-{k}")), None);
    assert_eq!(generation_named_abi("abi46"), None);
}

#[test]
fn below_abi_collects_old_abi_generations_at_any_age_past_a_day() {
    let cache = cache();
    let old_lib_key = key(30);
    let old_lib = abi_generation(&cache, "libs", "zlib", 45, &old_lib_key, 2 * DAY);
    let old_program = abi_generation(&cache, "programs", "bash", 45, &key(31), 2 * DAY);
    let current = abi_generation(&cache, "libs", "zlib", 46, &key(32), 2 * DAY);
    let old_receipt = receipt(&old_lib, &old_lib_key);

    apply(&cache, &policy());
    assert!(
        old_lib.is_dir() && old_program.is_dir(),
        "without --below-abi, a two-day-old generation is recent"
    );

    let report = apply(&cache, &below_abi(46));

    assert!(!old_lib.exists() && !old_program.exists());
    assert!(!old_receipt.exists(), "a collected generation's sidecars go with it");
    assert!(current.is_dir(), "a generation at the floor is not below it");
    assert_eq!(report.plan.generations_recent, 1);
    assert!(report
        .plan
        .candidates
        .iter()
        .filter(|candidate| candidate.category == Category::Generation)
        .all(|candidate| candidate.reason.starts_with("built for ABI 45, below --below-abi 46")));
}

#[test]
fn below_abi_keeps_root_protected_and_recently_used_generations() {
    let cache = cache();
    let protected_key = key(33);
    let protected = abi_generation(&cache, "libs", "zlib", 45, &protected_key, 90 * DAY);
    let _checkout = live_checkout(&cache, &[&protected_key]);
    let today = abi_generation(&cache, "programs", "bash", 45, &key(34), HOUR);

    let report = apply(&cache, &below_abi(46));

    assert!(protected.is_dir(), "a live root protects a generation of any ABI");
    assert!(today.is_dir(), "a generation used within the last day may be in use");
    assert_eq!(report.plan.generations_below_abi_kept, 2);
    assert!(report.plan.candidates.is_empty());
}

#[test]
fn unnamed_generations_count_as_the_last_unnamed_abi_or_older() {
    let cache = cache();
    let unnamed = generation(&cache, "libs", "zlib", &key(35), 2 * DAY);

    let report = apply(&cache, &below_abi(UNNAMED_GENERATION_MAX_ABI));
    assert!(
        unnamed.is_dir(),
        "an unnamed generation may be exactly the last unnamed ABI"
    );
    assert_eq!(report.plan.generations_abi_unknown, 1);

    let report = apply(&cache, &below_abi(UNNAMED_GENERATION_MAX_ABI + 1));
    assert!(!unnamed.exists());
    assert_eq!(report.plan.generations_abi_unknown, 0);
    let reason = &report
        .plan
        .candidates
        .iter()
        .find(|candidate| candidate.category == Category::Generation)
        .unwrap()
        .reason;
    assert!(
        reason.contains(&format!("built for ABI {UNNAMED_GENERATION_MAX_ABI} or older")),
        "{reason}"
    );
}

#[test]
fn below_abi_never_collects_source_generations() {
    let cache = cache();
    fs::create_dir_all(cache.compiled.join("sources")).unwrap();
    let source = named_generation(
        &cache,
        "sources",
        "pcre2-source-10.42-rev1",
        &key(36),
        2 * DAY,
    );

    let report = apply(&cache, &below_abi(u32::MAX));

    assert!(source.is_dir(), "a source generation serves every ABI");
    assert_eq!(report.plan.generations_abi_unknown, 0);
}

#[test]
fn below_abi_rejects_a_floor_that_is_not_an_abi() {
    for value in ["0", "-1", "forty", ""] {
        let error = run(vec!["--below-abi".to_string(), value.to_string()]).unwrap_err();
        assert!(error.contains("--below-abi"), "{value:?}: {error}");
    }
}

fn binary_cache() -> Cache {
    let mut cache = cache();
    cache.compiled = cache.base.clone();
    for kind in KIND_DIRS {
        fs::create_dir_all(cache.compiled.join(kind)).unwrap();
    }
    cache
}

fn collect_binary(cache: &Cache, policy: &GcPolicy, apply: bool) -> GcOutcome {
    collect_with_layout(
        &cache.base,
        policy,
        apply,
        SystemTime::now(),
        CacheLayout::Binary,
    )
    .unwrap()
}

#[test]
fn ordinary_cache_abi_collection_keeps_current_and_source_entries_at_any_age() {
    let cache = binary_cache();
    let old = abi_generation(&cache, "libs", "zlib", 48, &key(50), 2 * DAY);
    let unnamed = generation(&cache, "programs", "bash", &key(51), 2 * DAY);
    let current = abi_generation(&cache, "programs", "bash", 49, &key(52), 90 * DAY);
    let source = named_generation(&cache, "sources", "upstream-1.0-rev1", &key(53), 90 * DAY);
    let old_receipt = receipt(&old, &key(50));
    let provenance = cache_provenance_path(&old, &key(50)).unwrap();
    fs::write(&provenance, "provenance").unwrap();
    let mut policy = below_abi(49);
    policy.max_size = Some(0);

    let GcOutcome::Completed(dry_run) = collect_binary(&cache, &policy, false) else {
        panic!()
    };
    assert!(old.is_dir() && unnamed.is_dir());
    assert!(dry_run.reclaimed_bytes >= disk_usage(&old) + disk_usage(&unnamed));
    assert_eq!(
        dry_run
            .plan
            .candidates
            .iter()
            .filter(|c| c.category == Category::Generation)
            .count(),
        2
    );

    let GcOutcome::Completed(report) = collect_binary(&cache, &policy, true) else {
        panic!()
    };
    assert!(!old.exists() && !unnamed.exists() && !old_receipt.exists() && !provenance.exists());
    assert!(
        current.is_dir() && source.is_dir(),
        "ordinary generations have no age or budget eviction"
    );
    assert!(report.plan.budget_shortfall.is_none());
}

#[test]
fn ordinary_cache_keeps_roots_recent_use_and_running_builds() {
    let cache = binary_cache();
    let protected = abi_generation(&cache, "libs", "zlib", 48, &key(54), 90 * DAY);
    let _checkout = live_checkout(&cache, &[&key(54)]);
    let recent = abi_generation(&cache, "programs", "bash", 48, &key(55), HOUR);
    let old = abi_generation(&cache, "programs", "bash", 48, &key(56), 2 * DAY);
    let lock = CacheUseLock::acquire_shared(&cache.base, "test").unwrap();
    assert!(matches!(
        collect_binary(&cache, &below_abi(49), true),
        GcOutcome::Skipped
    ));
    assert!(old.is_dir());
    drop(lock);

    let GcOutcome::Completed(report) = collect_binary(&cache, &below_abi(49), true) else {
        panic!()
    };
    assert!(protected.is_dir() && recent.is_dir());
    assert!(!old.exists());
    assert_eq!(report.plan.generations_below_abi_kept, 2);
    assert_eq!(
        report.plan.below_abi_protected_bytes,
        disk_usage(&protected)
    );
    assert_eq!(report.plan.below_abi_recent_bytes, disk_usage(&recent));
}

#[test]
fn abandoned_archive_downloads_obey_pid_and_age_protection_in_both_layouts() {
    let dead = dead_pid();
    let live = std::process::id();
    for layout in [CacheLayout::SourceOnly, CacheLayout::Binary] {
        let cache = if layout == CacheLayout::Binary {
            binary_cache()
        } else {
            cache()
        };
        let libs = cache.compiled.join("libs");
        let old = libs.join(format!(".tmp-package-archive-label-archive-{dead}-0"));
        let young = libs.join(format!(".tmp-package-archive-{dead}-1"));
        let running = libs.join(format!(".tmp-package-archive-{live}-0"));
        let unknown = libs.join(".tmp-package-archive-nonsense");
        for path in [&old, &young, &running, &unknown] {
            fs::write(path, b"incomplete archive").unwrap();
            set_mtime(path, SystemTime::now() - 2 * DAY);
        }
        set_mtime(&young, SystemTime::now() - HOUR);
        let _ = collect_with_layout(&cache.base, &below_abi(49), true, SystemTime::now(), layout)
            .unwrap();
        assert!(!old.exists());
        assert!(young.exists() && running.exists() && unknown.exists());
    }
}

#[test]
fn a_symlinked_cache_kind_is_never_scanned_or_collected() {
    let cache = binary_cache();
    let outside = binary_cache();
    let old = abi_generation(&outside, "libs", "zlib", 48, &key(57), 90 * DAY);
    fs::remove_dir(cache.base.join("libs")).unwrap();
    std::os::unix::fs::symlink(outside.base.join("libs"), cache.base.join("libs")).unwrap();
    let GcOutcome::Completed(report) = collect_binary(&cache, &below_abi(49), true) else {
        panic!()
    };
    assert!(old.is_dir());
    assert!(report.plan.candidates.is_empty());
    assert_eq!(report.plan.unrecognized_entries, 1);
}

#[test]
fn binary_cache_override_requires_an_abi_floor_and_absolute_path() {
    let error = run(vec!["--binary-cache-root=/tmp/example".to_string()]).unwrap_err();
    assert!(error.contains("requires --below-abi"));
    let error = run(vec![
        "--below-abi=49".to_string(),
        "--binary-cache-root=relative".to_string(),
    ])
    .unwrap_err();
    assert!(error.contains("must be an absolute path"));
}

#[test]
fn legacy_short_key_generations_and_debris_are_collected_without_prefix_alias_eviction() {
    let cache = binary_cache();
    let libs = cache.compiled.join("libs");
    let old = libs.join("zlib-1.0-rev1-wasm32-12345678");
    let protected = libs.join("zlib-1.0-rev1-wasm32-abcdef01");
    let full_key = format!("abcdef01{}", "0".repeat(56));
    let _checkout = live_checkout(&cache, &[&full_key]);
    let sidecar = libs.join(".zlib-1.0-rev1-wasm32-12345678.kandelo-provenance.toml");
    let work = libs.join(format!(
        ".zlib-1.0-rev1-wasm32-12345678.work-{}-0",
        dead_pid()
    ));
    for path in [&old, &protected, &work] {
        fs::create_dir(path).unwrap();
        fs::write(path.join("payload"), b"old artifact").unwrap();
        set_mtime(path, SystemTime::now() - 2 * DAY);
    }
    fs::write(&sidecar, "old provenance").unwrap();
    let GcOutcome::Completed(report) = collect_binary(&cache, &below_abi(49), true) else {
        panic!()
    };
    assert!(!old.exists() && !sidecar.exists() && !work.exists());
    assert!(
        protected.is_dir(),
        "a live full key protects every colliding legacy prefix"
    );
    assert_eq!(report.plan.generations_protected, 1);
    assert_eq!(generation_key("random-user-directory-12345678"), None);
}

#[test]
fn identical_basenames_in_different_kinds_do_not_share_sidecar_eviction() {
    let cache = cache();
    let old = abi_generation(&cache, "libs", "same", 48, &key(60), 90 * DAY);
    let recent = abi_generation(&cache, "programs", "same", 48, &key(60), HOUR);
    let recent_receipt = receipt(&recent, &key(60));
    apply(&cache, &policy());
    assert!(!old.exists());
    assert!(recent.is_dir() && recent_receipt.exists());
}

#[test]
fn above_abi_collects_strictly_newer_library_program_generations_and_sidecars() {
    let cache = cache();
    let future_lib = abi_generation(&cache, "libs", "zlib", 55, &key(100), 2 * DAY);
    let future_program = abi_generation(&cache, "programs", "bash", 59, &key(101), 2 * DAY);
    let boundary = abi_generation(&cache, "libs", "zlib", 54, &key(102), 2 * DAY);
    let older = abi_generation(&cache, "programs", "bash", 53, &key(103), 2 * DAY);
    let sidecar = receipt(&future_lib, &key(100));
    apply(&cache, &policy());
    assert!(future_lib.is_dir() && future_program.is_dir());
    let report = apply(&cache, &above_abi(54));
    assert!(!future_lib.exists() && !future_program.exists() && !sidecar.exists());
    assert!(boundary.is_dir() && older.is_dir());
    assert_eq!(report.plan.generations_recent, 2);
    let removed: Vec<_> = report
        .plan
        .candidates
        .iter()
        .filter(|candidate| candidate.category == Category::Generation)
        .collect();
    assert_eq!(removed.len(), 2);
    assert!(removed
        .iter()
        .all(|candidate| candidate.reason.contains("above --above-abi 54")));
}

#[test]
fn above_abi_preserves_roots_recent_use_and_running_builds_in_both_layouts() {
    for layout in [CacheLayout::SourceOnly, CacheLayout::Binary] {
        let cache = if layout == CacheLayout::SourceOnly {
            cache()
        } else {
            binary_cache()
        };
        let protected = abi_generation(&cache, "libs", "zlib", 59, &key(104), 90 * DAY);
        let _checkout = live_checkout(&cache, &[&key(104)]);
        let recent = abi_generation(&cache, "programs", "bash", 58, &key(105), HOUR);
        let eligible = abi_generation(&cache, "libs", "zlib", 57, &key(106), 2 * DAY);
        let lock = CacheUseLock::acquire_shared(&cache.base, "above ABI test").unwrap();
        assert!(matches!(
            collect_with_layout(&cache.base, &above_abi(54), true, SystemTime::now(), layout)
                .unwrap(),
            GcOutcome::Skipped
        ));
        assert!(eligible.is_dir());
        drop(lock);
        let GcOutcome::Completed(report) =
            collect_with_layout(&cache.base, &above_abi(54), true, SystemTime::now(), layout)
                .unwrap()
        else {
            panic!("collection skipped")
        };
        assert!(!eligible.exists());
        assert!(protected.is_dir() && recent.is_dir());
        assert_eq!(report.plan.generations_above_abi_kept, 2);
        assert_eq!(
            report.plan.above_abi_protected_bytes,
            disk_usage(&protected)
        );
        assert_eq!(report.plan.above_abi_recent_bytes, disk_usage(&recent));
    }
}

#[test]
fn above_abi_never_infers_a_match_for_unnamed_or_source_generations() {
    let cache = cache();
    let unnamed = generation(&cache, "libs", "zlib", &key(107), 2 * DAY);
    fs::create_dir_all(cache.compiled.join("sources")).unwrap();
    let source = abi_generation(&cache, "sources", "upstream", 59, &key(108), 2 * DAY);
    let report = apply(&cache, &above_abi(1));
    assert!(unnamed.is_dir() && source.is_dir());
    assert!(report.plan.candidates.is_empty());
    assert_eq!(report.plan.generations_abi_unknown, 1);
}

#[test]
fn above_abi_and_below_abi_collect_the_union_outside_the_bounds() {
    let cache = cache();
    let entries: Vec<_> = (53..=57)
        .map(|abi| abi_generation(&cache, "libs", "zlib", abi, &key(abi), 2 * DAY))
        .collect();
    let mut bounds = below_abi(54);
    bounds.above_abi = Some(56);
    let report = apply(&cache, &bounds);
    assert!(!entries[0].exists() && !entries[4].exists());
    assert!(entries[1..4].iter().all(|path| path.is_dir()));
    assert_eq!(report.plan.generations_recent, 3);
}

#[test]
fn overlapping_abi_filters_count_protections_without_duplicate_eviction() {
    let cache = cache();
    let protected = abi_generation(&cache, "libs", "zlib", 55, &key(112), 90 * DAY);
    let _checkout = live_checkout(&cache, &[&key(112)]);
    let eligible = abi_generation(&cache, "programs", "bash", 55, &key(113), 2 * DAY);
    let mut bounds = below_abi(56);
    bounds.above_abi = Some(54);
    let report = apply(&cache, &bounds);
    assert!(protected.is_dir() && !eligible.exists());
    assert_eq!(report.plan.generations_below_abi_kept, 1);
    assert_eq!(report.plan.generations_above_abi_kept, 1);
    assert_eq!(
        report.plan.above_abi_protected_bytes,
        disk_usage(&protected)
    );
    assert_eq!(
        report.plan.below_abi_protected_bytes,
        disk_usage(&protected)
    );
    assert_eq!(
        report
            .plan
            .candidates
            .iter()
            .filter(|candidate| candidate.category == Category::Generation
                && candidate.path == eligible)
            .count(),
        1
    );
}

#[test]
fn above_abi_does_not_replace_source_only_age_collection() {
    let cache = cache();
    let older = abi_generation(&cache, "libs", "zlib", 53, &key(109), 90 * DAY);
    let recent_future = abi_generation(&cache, "libs", "zlib", 59, &key(110), HOUR);
    let report = apply(&cache, &above_abi(54));
    assert!(
        !older.exists(),
        "ABI filters supplement the existing age policy"
    );
    assert!(recent_future.is_dir());
    assert!(report
        .plan
        .candidates
        .iter()
        .any(|candidate| candidate.path == older && candidate.reason.starts_with("unused for")));
}

#[test]
fn above_abi_handles_the_largest_abi_without_overflow() {
    let cache = cache();
    let highest = abi_generation(&cache, "libs", "zlib", u32::MAX, &key(111), 2 * DAY);
    apply(&cache, &above_abi(u32::MAX));
    assert!(highest.is_dir());
    apply(&cache, &above_abi(u32::MAX - 1));
    assert!(!highest.exists());
}

#[test]
fn above_abi_rejects_missing_invalid_and_overflowing_values() {
    for value in ["0", "-1", "forty", "", "4294967296"] {
        let error = run(vec!["--above-abi".to_string(), value.to_string()]).unwrap_err();
        assert!(error.contains("--above-abi"), "{value:?}: {error}");
    }
    assert!(run(vec!["--above-abi".to_string()])
        .unwrap_err()
        .contains("needs a value"));
}
