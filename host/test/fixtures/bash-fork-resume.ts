// Bash fork cases shared by the Node test (host/node/test/bash-fork-resume.test.ts)
// and the browser spec (apps/browser-demos/test/bash-fork-resume.spec.ts).
// Each line forks: subshells and command substitutions in loops, nested and
// recursive substitutions (deeper stacks at the fork site), and the paths
// where bash leaves a frame by longjmp (`return` in a subshell or
// substitution, an unbound variable, an arithmetic error, `exit` with a
// trap). The expected output is GNU Bash 5.3's on a Unix host; Kandelo ships
// 5.2, which behaves the same on every line.
export const bashForkScript = [
  "n=0; for ((i = 1; i <= 40; i++)); do ( : ) && n=$((n + 1)); done; echo subshells=$n",
  "s=; for ((i = 1; i <= 40; i++)); do s=$s$(printf %s $((i % 10))); done; echo subst=$s",
  "echo nested=$(echo a$(echo b$(echo c)))",
  "( exit 3 ); echo status=$?",
  "f() { ( return 5 ); echo sub-return=$?; v=$(return 6; echo unreachable); echo \"subst-return=$?[$v]\"; return 7; }",
  "f; echo func-return=$?",
  "v=$( exec 2>/dev/null; set -u; : \"$undefined_name\"; echo unreachable ); echo \"unset=$?[$v]\"",
  "v=$( exec 2>/dev/null; echo $((1 / 0)); echo unreachable ); echo \"div=$?[$v]\"",
  "( trap 'echo exit-trap' EXIT; exit 2 ); echo trap-status=$?",
  "echo pipe | ( read -r x; echo got-$x )",
  "( exit 9 ) & wait $!; echo background=$?",
  "g() { if [ \"$1\" -gt 0 ]; then echo \"$(g $(($1 - 1)))\"; else echo deep; fi; }",
  "echo recurse=$(g 8)",
].join("\n");

export const bashForkExpected = [
  "subshells=40",
  "subst=1234567890123456789012345678901234567890",
  "nested=abc",
  "status=3",
  "sub-return=5",
  "subst-return=6[]",
  "func-return=7",
  "unset=1[]",
  "div=1[]",
  "exit-trap",
  "trap-status=2",
  "got-pipe",
  "background=9",
  "recurse=deep",
].join("\n");
