// Translator micro-benchmark kernels: ordinary and translated builds of this
// file run the same work, so the time ratio is the translation's cost. Each
// kernel returns a checksum so neither build can skip the work, and both
// builds must agree on it.
#include <stdint.h>
#define EXPORT(name) __attribute__((export_name(name)))
#define NOVEC _Pragma("clang loop vectorize(disable) interleave(disable)")
EXPORT("__abi_version") int abi_version(void) { return ABI_VERSION; }

#define WORDS (64 * 1024)            // 256 KiB: four 64 KiB pages
static uint32_t table[WORDS];
#define NODES (64 * 1024)            // 16-byte nodes: 1 MiB, sixteen pages
struct node { uint32_t next, value, pad[2]; };
static struct node nodes[NODES];
static uint8_t blocks[2][256 * 1024];

// Scalar loads and stores, the shape of an interpreter's register file and
// table updates: two loads and one store per step.
EXPORT("loadstore") uint32_t loadstore(uint32_t rounds) {
    uint32_t sum = 0;
    for (uint32_t r = 0; r < rounds; r++) {
        NOVEC for (uint32_t i = 0; i < WORDS; i++) {
            uint32_t a = table[i], b = table[(i * 7 + r) & (WORDS - 1)];
            table[i] = a * 3 + b + r;
            sum += a;
        }
    }
    return sum;
}

// A word copy like musl's memcpy, built without the builtin so it stays a
// loop of loads and stores, plus a bulk memory.copy of the same blocks.
__attribute__((noinline)) static void word_copy(uint32_t *d, const uint32_t *s, uint32_t n) {
    NOVEC for (uint32_t i = 0; i < n; i++) d[i] = s[i];
}
EXPORT("copies") uint32_t copies(uint32_t rounds, uint32_t size) {
    uint32_t sum = 0, span = sizeof blocks[0] - size;
    for (uint32_t r = 0; r < rounds; r++) {
        for (uint32_t at = 0; at <= span; at += size + 4) {
            word_copy((uint32_t *)(blocks[1] + at), (const uint32_t *)(blocks[0] + at), size / 4);
            sum += blocks[1][at + (r & 3)];
        }
    }
    return sum;
}
EXPORT("bulk_copies") uint32_t bulk_copies(uint32_t rounds, uint32_t size) {
    uint32_t sum = 0, span = sizeof blocks[0] - size;
    for (uint32_t r = 0; r < rounds; r++) {
        for (uint32_t at = 0; at <= span; at += size + 4) {
            __builtin_memcpy(blocks[1] + at, blocks[0] + at, size);
            sum += blocks[1][at + (r & 3)];
        }
    }
    return sum;
}

// Inputs: one pseudo-random cycle through all nodes (Sattolo), and data.
EXPORT("setup") void setup(void) {
    uint32_t x = 1;
    for (uint32_t i = 0; i < NODES; i++) { nodes[i].next = i; nodes[i].value = i * 2654435761u; }
    for (uint32_t i = NODES - 1; i > 0; i--) {
        x = x * 1103515245u + 12345u;
        uint32_t j = (x >> 8) % i, t = nodes[i].next;
        nodes[i].next = nodes[j].next; nodes[j].next = t;
    }
    for (uint32_t i = 0; i < WORDS; i++) table[i] = i;
    for (uint32_t i = 0; i < sizeof blocks[0]; i++) blocks[0][i] = (uint8_t)(i * 31);
}
// Pointer chasing along that cycle.
EXPORT("chase") uint32_t chase(uint32_t steps) {
    uint32_t at = 0, sum = 0;
    for (uint32_t i = 0; i < steps; i++) { sum += nodes[at].value; at = nodes[at].next; }
    return sum + at;
}
