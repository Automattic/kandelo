#!/bin/bash
# Rebuild the in-thread kernel PR stack from t3/in-thread-kernel-rebase on origin/develop.
# Run inside .scratch/split-wt. Commit messages come from /tmp/m-{kernel,host,exp}.
set -euo pipefail
SRC=t3/in-thread-kernel-rebase
git checkout -q --detach origin/develop
git branch -D t3/in-thread-kernel-kernel t3/in-thread-kernel-host t3/in-thread-kernel-experiments >/dev/null 2>&1 || true
git checkout -q -b t3/in-thread-kernel-kernel
git checkout $SRC -- crates/ benchmarks/in-thread-kernel/sync-check/
git commit -q -F /tmp/m-kernel
git checkout -q -b t3/in-thread-kernel-host
git checkout $SRC -- host/
python3 - <<'PY'
import re
p='host/test/kernel-scratch-contract.test.ts'
s=open(p).read()
pat=re.compile(r'  \{\n    key: "benchmarks/in-thread-kernel/[^\n]*\n(?:    [^\n]*\n)*?  \},\n')
open(p,'w').write(pat.sub('',s))
PY
git add host/test/kernel-scratch-contract.test.ts && git commit -q -F /tmp/m-host
git checkout -q -b t3/in-thread-kernel-experiments
git checkout $SRC -- benchmarks/ host/test/kernel-scratch-contract.test.ts
git add host/test/kernel-scratch-contract.test.ts && git commit -q -F /tmp/m-exp
git log --oneline origin/develop..HEAD
echo "diff vs source: $(git diff --stat $SRC HEAD | tail -1)"
