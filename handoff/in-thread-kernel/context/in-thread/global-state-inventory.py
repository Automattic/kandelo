# Mechanical inventory of kernel global state. Prints a Markdown table.
import re, os, sys, collections
roots = ["crates/kernel/src", "crates/runtime-core/src"]
static_re = re.compile(r'^\s*(?:pub(?:\([a-z]+\))?\s+)?static\s+(mut\s+)?([A-Z_][A-Z0-9_]*)\s*:\s*([^=]+?)\s*=\s*(.*)$')
rows = []
for root in roots:
    for dp, dn, fn in os.walk(root):
        for f in fn:
            if not f.endswith(".rs"): continue
            path = os.path.join(dp, f)
            if "/tests/" in path or f.endswith("_tests.rs") or f == "tests.rs": continue
            lines = open(path, encoding="utf8").read().split("\n")
            test_depth = None; depth = 0; pending_cfg_test = False
            for i, line in enumerate(lines):
                stripped = line.strip()
                if re.match(r'#\[cfg\((all\()?test', stripped): pending_cfg_test = True
                opens, closes = line.count("{"), line.count("}")
                if pending_cfg_test and ("mod " in stripped or "fn " in stripped) and opens:
                    test_depth = depth; pending_cfg_test = False
                m = static_re.match(line)
                in_test = test_depth is not None or pending_cfg_test or "thread_local" in "".join(lines[max(0,i-3):i])
                if m and not in_test:
                    mut, name, ty, init = m.groups()
                    t = ty + " " + init
                    if mut: kind = "static mut"
                    elif re.search(r'Atomic', ty): kind = "atomic"
                    elif re.search(r'spin::|Mutex|Locked', t): kind = "lock (spin/Mutex)"
                    elif re.search(r'UnsafeCell|Global|Cell|RefCell', t): kind = "UnsafeCell/Cell global (relies on serialization)"
                    elif re.search(r'MetadataBudget|AdmissionTracker', t): kind = "budget counter (atomics inside)"
                    elif re.match(r'\s*\[\[?u', ty) or "&'static" in ty or "&[" in ty: kind = "immutable table"
                    else: kind = "other"
                    rows.append((path.replace("crates/",""), i+1, name, kind, ty.strip()[:60]))
                if test_depth is not None:
                    depth += opens - closes
                    if depth <= test_depth: test_depth = None
                else:
                    depth += opens - closes
by_kind = collections.Counter(r[3] for r in rows)
print(f"Total non-test statics: {len(rows)}\n")
for k, c in by_kind.most_common(): print(f"- {k}: {c}")
print()
print("| File:line | Static | Kind | Type |\n|---|---|---|---|")
for r in sorted(rows, key=lambda r: (r[3], r[0], r[1])):
    print(f"| `{r[0]}:{r[1]}` | `{r[2]}` | {r[3]} | `{r[4].replace('|','/')}` |")
