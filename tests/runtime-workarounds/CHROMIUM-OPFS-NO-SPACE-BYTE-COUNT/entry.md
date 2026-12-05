# OPFS write returns a quota error as a byte count

The standalone reproduction sets a disposable Chromium origin's limit to
32 KiB through DevTools in Playwright's `chromium` channel. A worker
prepares a 16 KiB OPFS file, closes and reopens its access handle, and
flushes an overwrite inside the prepared extent. It then tries a one-byte
write at 64 KiB. On Playwright Chromium 153.0.8010.12 on macOS arm64 the
write returned `4294967288` and the length stayed at 16 KiB. The expected
quota refusal is `QuotaExceededError`. The reproduction imports no
Kandelo code or artifacts.

The result equals Chromium's `FILE_ERROR_NO_SPACE` cast to an unsigned
32-bit value. Chromium's incognito delegate selects between bytes written
and a file error in the same integer expression. The sync access handle
converts a successful integer result to unsigned. This explains the
observed value. Chromium has a related fix for the regular-file delegate.
[File error encoding](https://chromium.googlesource.com/chromium/src/base/+/refs/heads/main/files/file.h)
[Incognito write delegate](https://chromium.googlesource.com/chromium/src/+/6b0ad3c48259d7f3b74d3ea1b4dee773066fb7fe/third_party/blink/renderer/modules/file_system_access/file_system_access_incognito_file_delegate.cc)
[Sync access handle](https://chromium.googlesource.com/chromium/src/+/a926f84cb05b49a7cd839a378f85d89317adbb3c/third_party/blink/renderer/modules/file_system_access/file_system_sync_access_handle.cc)
[Related regular-file fix](https://chromium.googlesource.com/chromium/src/third_party/+/4712e2c53b2dfe862cd6e57a8b1ef22cd464a782)

Kandelo's positioned OPFS writer maps the exact out-of-range value to
`ENOSPC`. All other invalid counts still map to `EIO`. Remove the mapping
when the reproduction stops reproducing on the supported released runtime
and older affected releases leave support.

On 2026-12-04 the suite repro no longer reproduced on Playwright 1.65.2's Chromium 159.0.8154.6 (build `chromium-1255`), macOS, in two runs. That is a development build, so the entry is only possibly retirable; a released Chrome must also stop reproducing before the status changes.
