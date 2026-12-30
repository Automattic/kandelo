import { constants } from "node:os";
import { getSystemErrorMap } from "node:util";
import { describe, expect, it } from "vitest";
import { ERRNO } from "../src/generated/abi";
import { negErrno } from "../src/program/host-file-records";

/** The errors of Linux, which the kernel numbers alike. */
const LINUX = new Map(`
  EPERM 1 ENOENT 2 ESRCH 3 EINTR 4 EIO 5 ENXIO 6 E2BIG 7 ENOEXEC 8 EBADF 9 ECHILD 10 EAGAIN 11 ENOMEM 12
  EACCES 13 EFAULT 14 ENOTBLK 15 EBUSY 16 EEXIST 17 EXDEV 18 ENODEV 19 ENOTDIR 20 EISDIR 21 EINVAL 22 ENFILE
  23 EMFILE 24 ENOTTY 25 ETXTBSY 26 EFBIG 27 ENOSPC 28 ESPIPE 29 EROFS 30 EMLINK 31 EPIPE 32 EDOM 33 ERANGE
  34 EDEADLK 35 ENAMETOOLONG 36 ENOLCK 37 ENOSYS 38 ENOTEMPTY 39 ELOOP 40 ENOMSG 42 EIDRM 43 ECHRNG 44
  EL2NSYNC 45 EL3HLT 46 EL3RST 47 ELNRNG 48 EUNATCH 49 ENOCSI 50 EL2HLT 51 EBADE 52 EBADR 53 EXFULL 54
  ENOANO 55 EBADRQC 56 EBADSLT 57 EBFONT 59 ENOSTR 60 ENODATA 61 ETIME 62 ENOSR 63 ENONET 64 ENOPKG 65
  EREMOTE 66 ENOLINK 67 EADV 68 ESRMNT 69 ECOMM 70 EPROTO 71 EMULTIHOP 72 EDOTDOT 73 EBADMSG 74 EOVERFLOW 75
  ENOTUNIQ 76 EBADFD 77 EREMCHG 78 ELIBACC 79 ELIBBAD 80 ELIBSCN 81 ELIBMAX 82 ELIBEXEC 83 EILSEQ 84
  ERESTART 85 ESTRPIPE 86 EUSERS 87 ENOTSOCK 88 EDESTADDRREQ 89 EMSGSIZE 90 EPROTOTYPE 91 ENOPROTOOPT 92
  EPROTONOSUPPORT 93 ESOCKTNOSUPPORT 94 EOPNOTSUPP 95 EPFNOSUPPORT 96 EAFNOSUPPORT 97 EADDRINUSE 98
  EADDRNOTAVAIL 99 ENETDOWN 100 ENETUNREACH 101 ENETRESET 102 ECONNABORTED 103 ECONNRESET 104 ENOBUFS 105
  EISCONN 106 ENOTCONN 107 ESHUTDOWN 108 ETOOMANYREFS 109 ETIMEDOUT 110 ECONNREFUSED 111 EHOSTDOWN 112
  EHOSTUNREACH 113 EALREADY 114 EINPROGRESS 115 ESTALE 116 EUCLEAN 117 ENOTNAM 118 ENAVAIL 119 EISNAM 120
  EREMOTEIO 121 EDQUOT 122 ENOMEDIUM 123 EMEDIUMTYPE 124 ECANCELED 125 ENOKEY 126 EKEYEXPIRED 127
  EKEYREVOKED 128 EKEYREJECTED 129 EOWNERDEAD 130 ENOTRECOVERABLE 131 ERFKILL 132 EHWPOISON 133
`.trim().match(/\S+\s+\d+/g)!.map((row) => { const [name, errno] = row.split(/\s+/); return [name!, Number(errno)]; }));

describe("negErrno", () => {
  it.each([
    ["EBADF", -9],
    ["EMFILE", -24],
    ["ENFILE", -23],
    ["EROFS", -30],
    ["ENOTSUP", -95],
    ["EOPNOTSUPP", -95],
  ])("maps a plain %s platform error", (name, expected) => {
    expect(negErrno(new Error(`${name}: backend failure`))).toBe(expected);
  });

  // The number in `code` is 22, 11, 8 and 7: EINVAL, EAGAIN, ENOEXEC and E2BIG.
  it.each([
    ["QuotaExceededError", -28],
    ["InvalidStateError", -5],
    ["NotFoundError", -2],
    ["NoModificationAllowedError", -5],
  ])("does not take the number of a DOMException for an errno: %s", (name, expected) => {
    expect(negErrno(new DOMException("", name))).toBe(expected);
  });

  it("knows Firefox's error for a full device", () => {
    expect(negErrno({ name: "NS_ERROR_FILE_NO_DEVICE_SPACE" })).toBe(-28);
  });

  it("preserves names and numeric Node errno values", () => {
    expect(negErrno({ code: "ENOSPC" })).toBe(-28);
    expect(negErrno({ code: "EDQUOT" })).toBe(-28);
    expect(negErrno({ errno: -2 })).toBe(-2);
  });

  // Beside the name, Node gives the number of the machine it runs on.
  const machine = new Map([
    ...[...getSystemErrorMap()].map(([errno, [name]]) => [name, -errno] as const),
    ...Object.entries(constants.errno),
  ]);
  it.each([["this machine", machine], ["Linux", LINUX]])("never takes the number of a named error: %s", (_which, numbers) => {
    const known: Record<string, number> = {
      ...ERRNO, EWOULDBLOCK: ERRNO.EAGAIN, ENOTSUP: ERRNO.EOPNOTSUPP, EDQUOT: ERRNO.ENOSPC,
    };
    for (const [code, errno] of numbers) {
      const error = Object.assign(new Error(`${code}: a failure, open 'x'`), { code, errno: -errno, syscall: "open" });
      expect(negErrno(error), code).toBe(-(known[code] ?? ERRNO.EIO));
    }
  });

  it("knows each of the kernel's errors by name, whatever number is beside it", () => {
    for (const [code, errno] of Object.entries(ERRNO)) {
      expect(negErrno(Object.assign(new Error(code), { code, errno: -4000 })), code).toBe(-errno);
      expect(LINUX.get(code), code).toBe(errno);
    }
    // What the files and the network of a host can give and programs know.
    for (const name of ["EILSEQ", "ESTALE", "ENETDOWN", "ENETRESET", "EHOSTDOWN", "EHOSTUNREACH", "ENOBUFS", "ENOLCK"]) {
      expect(ERRNO).toHaveProperty(name);
    }
  });

  it("uses EIO only for an unclassified error", () => {
    expect(negErrno(new Error("opaque backend failure"))).toBe(-5);
  });
});
