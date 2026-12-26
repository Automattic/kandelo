//! Generates the C sources of a library of a chosen size for the
//! shared-library measurements (build.sh compiles them).
//!
//! generate OUT FUNCTIONS EXPORTED ADDRESSES DATA_BYTES [preemptible]
//!
//! FUNCTIONS functions of about 300 bytes of Wasm each, EXPORTED of them with
//! default visibility; ADDRESSES pointers in initialized data, half to
//! functions and half to data; DATA_BYTES of initialized data in all. With
//! `preemptible`, those pointers may also name exported functions.
use std::fmt::Write as _;
use std::{env, fs, path::Path};

const PER_FILE: usize = 1000;

struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
    fn below(&mut self, limit: usize) -> usize {
        self.next() as usize % limit
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let out = Path::new(&args[1]);
    let number = |i: usize| -> usize { args[i].parse().expect("a number") };
    let (functions, exported, addresses, data) = (number(2), number(3), number(4), number(5));
    let preemptible = args.get(6).is_some_and(|word| word == "preemptible");
    fs::create_dir_all(out).unwrap();
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let files = functions.div_ceil(PER_FILE);
    // Programs name the first functions; the rest are spread evenly.
    let is_exported = |i: usize| i < 8 || (i * 2_654_435_761 % functions) < exported;

    for file in 0..files {
        let first = file * PER_FILE;
        let count = PER_FILE.min(functions - first);
        let mut c = String::from(
            "#define KEEP __attribute__((used, noinline))\n\
             #define PUBLIC __attribute__((visibility(\"default\")))\n\
             #define PRIVATE __attribute__((visibility(\"hidden\")))\n",
        );
        let here = addresses / files + usize::from(file < addresses % files);
        let words = ((data / files).saturating_sub(here * 4) / 4).max(256);
        let _ = write!(c, "__attribute__((used)) static unsigned data[{words}] = {{");
        for _ in 0..words {
            let _ = write!(c, "{}u,", random.next());
        }
        c.push_str("};\n");
        let calls: Vec<usize> = (0..count).map(|_| random.below(functions)).collect();
        let mut declared: Vec<usize> = calls.clone();
        declared.extend(first..first + count);
        declared.sort_unstable();
        declared.dedup();
        for i in &declared {
            let visibility = if is_exported(*i) { "PUBLIC" } else { "PRIVATE" };
            let _ = writeln!(c, "{visibility} int fn_{i}(int, int);");
        }
        c.push_str(
            "typedef int (*function)(int, int);\n\
             __attribute__((used)) static const void *addresses[] = {(void *)data,",
        );
        for slot in 0..here {
            if slot % 2 == 0 {
                let mut target = first + random.below(count);
                for _ in 0..64 {
                    if preemptible || !is_exported(target) {
                        break;
                    }
                    target = first + random.below(count);
                }
                let _ = write!(c, "(void *)fn_{target},");
            } else {
                let _ = write!(c, "(void *)&data[{}],", random.below(words));
            }
        }
        c.push_str("};\n");
        for (n, call) in calls.iter().enumerate() {
            let i = first + n;
            let mut body = String::new();
            for _ in 0..4 {
                let (a, b, shift) = (random.next(), random.next(), random.below(13) + 3);
                let _ = writeln!(
                    body,
                    "    if (x & {}u) x = (x ^ data[(x >> {shift}) & 255]) * {a}u; else x += data[x & 255] + {b}u;",
                    1u32 << random.below(12)
                );
            }
            // One function in eight can call through a pointer in the data.
            let indirect = if n % 8 == 0 && here > 1 {
                "    if (b > 0 && (x & 1023) == 9) x += ((function)addresses[1])(x, b - 1);\n"
            } else {
                ""
            };
            let _ = writeln!(
                c,
                "KEEP int fn_{i}(int a, int b) {{\n    unsigned x = a * {}u + b;\n{body}{indirect}    \
                 if (b > 0) {{ data[x & 255] = x; return x + fn_{call}(x, b - 1); }}\n    return x;\n}}",
                random.next()
            );
        }
        fs::write(out.join(format!("lib_{file}.c")), c).unwrap();
    }
    // What the call benchmark uses, small enough that the call dominates.
    fs::write(
        out.join("lib_leaf.c"),
        "#define PUBLIC __attribute__((visibility(\"default\"), used, noinline))\n\
         __attribute__((visibility(\"default\"), used)) int library_value = 1;\n\
         PUBLIC int library_leaf(int a, int b) { __asm__ volatile (\"\"); return a + b; }\n\
         PUBLIC int library_callback(int (*f)(int, int), int n) { int t = 0; for (int i = 0; i < n; ++i) t = f(t, i); return t; }\n\
         PUBLIC int library_internal(int n) { int t = 0; for (int i = 0; i < n; ++i) t = library_leaf(t, i); return t; }\n",
    )
    .unwrap();
}
