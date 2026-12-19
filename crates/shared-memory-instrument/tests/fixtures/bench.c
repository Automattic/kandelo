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

// A register-machine interpreter in the shape of Lua's luaV_execute: one
// large dispatch loop over a code array, operands in a register file and a
// constant table reached through a state struct, and calls to small helpers
// that are not inlined (as luaH_get or luaD_call are not).
enum { OP_MOVE, OP_LOADK, OP_ADD, OP_MUL, OP_GETTAB, OP_SETTAB, OP_CALL, OP_JMPLT, OP_HALT };
struct vm { uint32_t *code; int32_t *reg; int32_t *k; int32_t *tab; uint32_t pc, steps, mask; };
static struct vm vm;
static uint32_t code[64];
static int32_t regs[256], consts[64], tab[4096];
__attribute__((noinline)) static int32_t tab_get(struct vm *v, int32_t key) { return v->tab[(uint32_t)key & v->mask]; }
__attribute__((noinline)) static void tab_set(struct vm *v, int32_t key, int32_t value) { v->tab[(uint32_t)key & v->mask] = value; }
__attribute__((noinline)) static int32_t helper_call(struct vm *v, int32_t a, int32_t b) { v->steps++; return a ^ (b * 5); }
#define INS(op, a, b, c) ((uint32_t)(op) | (uint32_t)(a) << 8 | (uint32_t)(b) << 16 | (uint32_t)(c) << 24)
static void interp_setup(void) {
    uint32_t p = 0;
    code[p++] = INS(OP_LOADK, 0, 0, 0);       // r0 = 0 (counter)
    code[p++] = INS(OP_LOADK, 1, 1, 0);       // r1 = 1
    code[p++] = INS(OP_LOADK, 2, 2, 0);       // r2 = limit
    // loop:
    code[p++] = INS(OP_ADD, 3, 3, 0);         // r3 += r0
    code[p++] = INS(OP_MUL, 4, 3, 1);         // r4 = r3 * r1
    code[p++] = INS(OP_GETTAB, 5, 4, 0);      // r5 = tab[r4]
    code[p++] = INS(OP_ADD, 6, 6, 5);         // r6 += r5
    code[p++] = INS(OP_SETTAB, 0, 6, 0);      // tab[r0] = r6
    code[p++] = INS(OP_MOVE, 7, 6, 0);        // r7 = r6
    code[p++] = INS(OP_CALL, 8, 7, 0);        // r8 = helper(r7, r0)
    code[p++] = INS(OP_ADD, 6, 6, 8);         // r6 += r8
    code[p++] = INS(OP_ADD, 0, 0, 1);         // r0 += 1
    code[p++] = INS(OP_JMPLT, 0, 2, 3);       // if r0 < r2 goto 3
    code[p++] = INS(OP_HALT, 6, 0, 0);
    consts[0] = 0; consts[1] = 1; consts[2] = 0;
    for (uint32_t i = 0; i < 4096; i++) tab[i] = (int32_t)(i * 2654435761u);
    vm.code = code; vm.reg = regs; vm.k = consts; vm.tab = tab; vm.mask = 4095;
}
EXPORT("interp") uint32_t interp(uint32_t iterations) {
    struct vm *v = &vm;
    v->k[2] = (int32_t)iterations;
    for (uint32_t i = 0; i < 16; i++) v->reg[i] = 0;
    v->pc = 0;
    for (;;) {
        uint32_t ins = v->code[v->pc++];
        int32_t *r = v->reg;
        uint32_t a = (ins >> 8) & 255, b = (ins >> 16) & 255, c = ins >> 24;
        switch (ins & 255) {
        case OP_MOVE: r[a] = r[b]; break;
        case OP_LOADK: r[a] = v->k[b]; break;
        case OP_ADD: r[a] = r[b] + r[c]; break;
        case OP_MUL: r[a] = r[b] * r[c]; break;
        case OP_GETTAB: r[a] = tab_get(v, r[b]); break;
        case OP_SETTAB: tab_set(v, r[a], r[b]); break;
        case OP_CALL: r[a] = helper_call(v, r[b], r[0]); break;
        case OP_JMPLT: if (r[a] < r[b]) v->pc = c; break;
        default: return (uint32_t)r[a] + v->steps;
        }
    }
}

// Rigid-body integration and contact impulses in the shape of Box2D's
// solver: arrays of float structs updated field by field, with pairs
// chosen by index.
struct body { float px, py, vx, vy, fx, fy, inv_mass, angle, w, torque, pad[2]; };
#define BODIES 4096
static struct body bodies[BODIES];
static uint32_t pairs[BODIES][2];
static void bodies_setup(void) {
    uint32_t x = 7;
    for (uint32_t i = 0; i < BODIES; i++) {
        bodies[i] = (struct body){ (float)i, (float)(i % 61), 0.5f, -0.25f, 0, -9.8f, 1.0f / (1 + i % 7), 0, 0.1f, 0 };
        x = x * 1103515245u + 12345u; pairs[i][0] = (x >> 8) % BODIES;
        x = x * 1103515245u + 12345u; pairs[i][1] = (x >> 8) % BODIES;
    }
}
EXPORT("bodies") uint32_t bodies_step(uint32_t steps) {
    const float dt = 1.0f / 60;
    for (uint32_t s = 0; s < steps; s++) {
        NOVEC for (uint32_t i = 0; i < BODIES; i++) {
            struct body *b = &bodies[i];
            b->vx += dt * b->inv_mass * b->fx;
            b->vy += dt * b->inv_mass * b->fy;
            b->w += dt * b->inv_mass * b->torque;
            b->px += dt * b->vx;
            b->py += dt * b->vy;
            b->angle += dt * b->w;
        }
        NOVEC for (uint32_t i = 0; i < BODIES; i++) {
            struct body *a = &bodies[pairs[i][0]], *b = &bodies[pairs[i][1]];
            float nx = b->px - a->px, ny = b->py - a->py;
            float rel = (b->vx - a->vx) * nx + (b->vy - a->vy) * ny;
            float j = rel < 0 ? -rel * 0.001f : 0;
            a->vx -= j * nx * a->inv_mass; a->vy -= j * ny * a->inv_mass;
            b->vx += j * nx * b->inv_mass; b->vy += j * ny * b->inv_mass;
        }
    }
    uint32_t sum = 0;
    for (uint32_t i = 0; i < BODIES; i++) sum += (uint32_t)(int32_t)(bodies[i].px * 16 + bodies[i].vy * 16);
    return sum;
}

// An inverse-transform butterfly over 16-bit samples with a twiddle table,
// in the shape of a Vorbis decoder's IMDCT and windowing.
#define SAMPLES 8192
static int32_t spectrum[SAMPLES];
static int16_t pcm[SAMPLES];
static int32_t twiddle[SAMPLES / 2];
static void decode_setup(void) {
    for (uint32_t i = 0; i < SAMPLES; i++) spectrum[i] = (int32_t)((i * 2654435761u) >> 12) - (1 << 19);
    for (uint32_t i = 0; i < SAMPLES / 2; i++) twiddle[i] = (int32_t)((i * 40503u) & 0x7fff) - 0x4000;
}
EXPORT("decode") uint32_t decode(uint32_t rounds) {
    uint32_t sum = 0;
    for (uint32_t r = 0; r < rounds; r++) {
        for (uint32_t span = SAMPLES / 2; span >= 8; span >>= 1) {
            NOVEC for (uint32_t i = 0; i < SAMPLES; i += 2 * span) {
                for (uint32_t j = 0; j < span; j++) {
                    int32_t a = spectrum[i + j], b = spectrum[i + j + span];
                    int32_t t = (int32_t)(((int64_t)b * twiddle[(j * (SAMPLES / 2 / span)) & (SAMPLES / 2 - 1)]) >> 14);
                    spectrum[i + j] = (a + t) >> 1;
                    spectrum[i + j + span] = (a - t) >> 1;
                }
            }
        }
        NOVEC for (uint32_t i = 0; i < SAMPLES; i++) {
            int32_t v = spectrum[i] >> 4;
            pcm[i] = (int16_t)(v > 32767 ? 32767 : v < -32768 ? -32768 : v);
            sum += (uint16_t)pcm[i];
            spectrum[i] = (spectrum[i] * 3 + (int32_t)r) | 1;
        }
    }
    return sum;
}

// A hash lookup in the shape of Lua's luaH_getshortstr: a short collision
// chain (one or two nodes) walked in a small function called per lookup.
#define HSLOTS 1024
struct hnode { int32_t key, val, next, pad; };
static struct hnode htab[2 * HSLOTS];
static void hash_setup(void) {
    for (int32_t i = 0; i < HSLOTS; i++) {
        htab[i] = (struct hnode){ i, i * 3, (i & 1) ? 0 : HSLOTS, 0 };
        htab[i + HSLOTS] = (struct hnode){ i + HSLOTS, i * 5, 0, 0 };
    }
}
__attribute__((noinline)) static int32_t hget(const struct hnode *t, int32_t key) {
    const struct hnode *n = &t[key & (HSLOTS - 1)];
    for (;;) {
        if (n->key == key) return n->val;
        int32_t next = n->next;
        if (next == 0) return -1;
        n += next;
    }
}
EXPORT("hlookup") uint32_t hlookup(uint32_t iters) {
    uint32_t sum = 0;
    for (uint32_t i = 0; i < iters; i++) sum += (uint32_t)hget(htab, (int32_t)((i * 2654435761u) >> 21));
    return sum;
}
EXPORT("setup2") void setup2(void) { interp_setup(); bodies_setup(); decode_setup(); hash_setup(); }
