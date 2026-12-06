/**
 * GNU coreutils multicall binary command names.
 *
 * Shared by VFS image builders. Each command has one FHS location, even
 * though the implementation is the same multicall executable.
 */
export const COREUTILS_NAMES = [
  "arch", "b2sum", "base32", "base64", "basename", "basenc", "cat",
  "chcon", "chgrp", "chmod", "chown", "chroot", "cksum", "comm", "cp",
  "csplit", "cut", "date", "dd", "df", "dir", "dircolors", "dirname",
  "du", "echo", "env", "expand", "expr", "factor", "false", "fmt",
  "fold", "groups", "head", "hostid", "id", "install", "join", "link",
  "ln", "logname", "ls", "md5sum", "mkdir", "mkfifo", "mknod", "mktemp",
  "mv", "nice", "nl", "nohup", "nproc", "numfmt", "od", "paste",
  "pathchk", "pr", "printenv", "printf", "ptx", "pwd", "readlink",
  "realpath", "rm", "rmdir", "runcon", "seq", "sha1sum", "sha224sum",
  "sha256sum", "sha384sum", "sha512sum", "shred", "shuf", "sleep",
  "sort", "split", "stat", "stty", "sum", "sync", "tac", "tail",
  "tee", "test", "timeout", "touch", "tr", "true", "truncate", "tsort",
  "tty", "uname", "unexpand", "uniq", "unlink", "vdir", "wc", "whoami",
  "yes",
] as const;

// FHS 3.0 /bin essentials, plus small recovery/shell utilities. Everything
// else belongs in /usr/bin; administrative chroot belongs in /usr/sbin.
const ESSENTIAL_COREUTILS: ReadonlySet<string> = new Set([
  "cat", "chgrp", "chmod", "chown", "cp", "date", "dd", "df", "echo",
  "false", "ln", "ls", "mkdir", "mknod", "mv", "pwd", "rm", "rmdir",
  "sleep", "stty", "sync", "true", "uname",
]);

export function coreutilsCommandPath(name: string): string {
  if (name === "chroot") return "/usr/sbin/chroot";
  return `${ESSENTIAL_COREUTILS.has(name) ? "/bin" : "/usr/bin"}/${name}`;
}

/**
 * The syslog daemon the shell image's init starts at boot (see
 * `/sbin/kandelo-shell-init`). /usr/sbin because it is a service daemon
 * rather than boot administration; see docs/filesystem-layout.md.
 */
export const SHELL_SYSLOGD_PATH = "/usr/sbin/syslogd";

/**
 * The shell image's init: it starts the system log daemon and then becomes the
 * login session. /sbin because starting the machine is boot administration.
 */
export const SHELL_INIT_PATH = "/sbin/kandelo-shell-init";
