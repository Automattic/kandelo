# Exercise the Linux client from the same Kandelo shell on Node and in Chromium.
failed=0
step() { printf '\n== %s\n' "$*"; }
check() { # NAME EXPECTED ACTUAL
	if [ "$2" = "$3" ]; then printf 'PASS %s: %s\n' "$1" "$3"
	else printf 'FAIL %s: expected [%s], got [%s]\n' "$1" "$2" "$3"; failed=$((failed + 1)); fi
}
kandelo_path=/usr/local/bin:/usr/bin:/bin

step "uname: Kandelo's own, then the Linux one through linux-run"
kandelo_uname=$(uname -srm)
linux_uname=$(linux-run uname -srm </dev/null)
echo "Kandelo: $kandelo_uname"; echo "Linux:   $linux_uname"
check kandelo-uname "$(PATH=$kandelo_path command -v uname)" "$(command -v uname)"
case $kandelo_uname in *aarch64*) check kandelo-uname-machine "not aarch64" "$kandelo_uname" ;; *) check kandelo-uname-machine ok ok ;; esac
check linux-uname "Linux aarch64" "$(echo "$linux_uname" | cut -d' ' -f1,3)"

step "a program only Alpine has, in a Kandelo pipeline: printf | hexdump | head"
check alpine-hexdump-pipe "00000000  4b 61 6e 64 65 6c 6f 0a" "$(printf 'Kandelo\n' | linux-run hexdump -C | head -n 1 | cut -c1-33)"

step "Kandelo ls | Linux grep | Kandelo wc"
check ls-grep-count "$(ls / | wc -l | tr -d ' ')" "$(ls / | linux-run grep -c .)"
check ls-grep-wc "$(ls / | grep -e '^[a-m]' | wc -l | tr -d ' ')" "$(ls / | linux-run grep -e '^[a-m]' | wc -l | tr -d ' ')"

step "Kandelo file -> Linux grep -> Kandelo file"
printf 'apple\nbanana\ncherry\nbandana\n' > fruit.txt
linux-run grep an < fruit.txt > matched.txt
check redirections "banana bandana" "$(tr '\n' ' ' < matched.txt | sed 's/ $//')"

step "exit statuses come back: grep finds nothing (1), bad option (2)"
echo nothing | linux-run grep zzz; check no-match 1 $?
linux-run grep --no-such-option x </dev/null 2>/dev/null; check bad-option 2 $?

step "a Linux program killed by a signal: Kandelo sees it as killed by that signal"
linux-run sh -c 'kill -TERM $$' </dev/null; check signal-exit 143 $?

step "kill -INT from Kandelo reaches the Linux program"
linux-run sleep 30 </dev/null & p=$!
sleep 1
kill -INT "$p"; wait "$p"; check kill-int 130 $?

step "SIGPIPE: Kandelo head closes the pipe, Linux yes stops"
(linux-run yes </dev/null; echo $? > yes.status) | head -n 3
check sigpipe 141 "$(cat yes.status)"

step "1 MiB through Linux cat and back: the same bytes"
head -c 1048576 /dev/urandom > blob
sent=$(md5sum < blob | cut -d' ' -f1)
back=$(linux-run cat < blob | md5sum | cut -d' ' -f1)
echo "md5 $sent -> $back"
check round-trip "$sent" "$back"
check linux-wc 1048576 "$(linux-run wc -c < blob | tr -d ' ')"

step "stop and continue: kill -TSTP, then -CONT, on the stand-in"
linux-run sleep 3 </dev/null & p=$!
sleep 1
kill -TSTP "$p"; sleep 1
check stopped-state T "$(cut -d' ' -f3 /proc/$p/stat)"
kill -CONT "$p"; wait "$p"; check continued-exit 0 $?

step "the stand-in is a Kandelo process"
linux-run sleep 2 </dev/null & p=$!
sleep 1
cmdline=$(tr '\0' ' ' < /proc/$p/cmdline)
echo "pid $p cmdline: $cmdline"
case $cmdline in *linux-run*sleep*) check proc-cmdline ok ok ;; *) check proc-cmdline "linux-run ... sleep" "$cmdline" ;; esac
wait "$p"

rm -f blob fruit.txt matched.txt yes.status
if [ "$failed" -eq 0 ]; then
	echo "demo: all checks passed"
else
	echo "demo: $failed checks failed"
	exit 1
fi
