import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

// Perl's functions that call the system, each of which its build can leave
// out: a script that calls one then fails with "The getlogin function is
// unimplemented". LLVM's scan-build stopped that way.
const perl = tryResolveBinary("programs/perl/perl.wasm");

const script = String.raw`
print "getlogin ", getlogin() // "undef", "\n";
print "getpwuid ", scalar(getpwuid(0)), "\n";
my %users; while (my $name = getpwent()) { $users{$name} = 1 } endpwent();
print "getpwent ", $users{root} ? "root" : "no root", "\n";
my %groups; while (my $name = getgrent()) { $groups{$name} = 1 } endgrent();
print "getgrent ", $groups{root} ? "root" : "no root", "\n";
my $file = "/tmp/perl-system-functions";
open(my $out, ">", $file) or die "open: $!"; close $out;
print "chown ", chown(12, 34, $file), " ", join(":", (stat $file)[4, 5]), "\n";
setpriority(0, 0, 5) or die "setpriority: $!";
print "getpriority ", getpriority(0, 0), "\n";
my $shm = shmget(0, 64, 01600) // die "shmget: $!";
shmwrite($shm, "shared", 0, 6) or die "shmwrite: $!";
shmread($shm, my $data, 0, 6) or die "shmread: $!";
shmctl($shm, 0, 0) or die "shmctl: $!";
print "shmread $data\n";
my $queue = msgget(0, 01600) // die "msgget: $!";
msgsnd($queue, pack("l! a*", 1, "message"), 0) or die "msgsnd: $!";
msgrcv($queue, my $message, 64, 0, 0) or die "msgrcv: $!";
msgctl($queue, 0, 0) or die "msgctl: $!";
print "msgrcv ", (unpack("l! a*", $message))[1], "\n";
my $semaphore = semget(0, 1, 01600) // die "semget: $!";
semop($semaphore, pack("s!3", 0, 3, 0)) or die "semop: $!";
print "semctl ", semctl($semaphore, 0, 12, 0), "\n";
semctl($semaphore, 0, 0, 0) or die "semctl: $!";
$> = 1000;
print "seteuid $>\n";
`;

describe.skipIf(!perl)("Perl's system functions", () => {
  it("calls the system for accounts, owners, priorities and System V IPC", async () => {
    const result = await runCentralizedProgram({
      programPath: perl!,
      argv: ["perl", "-e", script],
      env: ["LOGNAME=maker", "PATH=/usr/bin:/bin"],
      uid: 0,
    });
    expect(result.stdout + result.stderr).toBe([
      "getlogin maker",
      "getpwuid root",
      "getpwent root",
      "getgrent root",
      "chown 1 12:34",
      "getpriority 5",
      "shmread shared",
      "msgrcv message",
      "semctl 3",
      "seteuid 1000",
      "",
    ].join("\n"));
    expect(result.exitCode).toBe(0);
  });
});
