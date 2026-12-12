__attribute__((import_module("env"), import_name("capture"))) extern void capture(void);
static inline __attribute__((always_inline)) void leaf(int value) {
  if (value == 42)
    capture();
}
static inline __attribute__((always_inline)) void middle(int value) {
  leaf(value + 1);
}
__attribute__((noinline)) void outer(void) {
  middle(41);
}
