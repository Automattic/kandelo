#include <stdint.h>
#include "group-layout.h"

// Trusted experimental address space. Root header: current pages, maximum
// pages, scatter-copy capacity, initialized. PTEs follow a 64-byte header.
// Each replica has its own control block and scratch; root word 13
// serializes growth against the owning kernel realm. Concurrent unmap still
// requires the application to stop using the unmapped addresses.
#define PAGE KANDELO_MG_PAGE_BYTES
#define HEADER KANDELO_MG_ROOT_HEADER_BYTES
#define AI static __inline__ __attribute__((always_inline))
#define EXPORT(name) __attribute__((export_name(name)))
// The normal translator validates each exact () -> i32 constant body against
// the Rust declaration before accepting this compiled helper. This proves
// layout agreement, not correctness of arbitrary helper implementation code.
#define LAYOUT_MARKER(name, value) \
    EXPORT("vm_layout_" #name) uint32_t vm_layout_##name(void) { return value; }
KANDELO_MG_LAYOUT_MARKERS(LAYOUT_MARKER)
#undef LAYOUT_MARKER
AI uint32_t *words(uint32_t p) { return (uint32_t *)(uintptr_t)p; }
AI void fail(void) { __builtin_trap(); }
AI uint32_t r_load(uint32_t replica, uint32_t offset) {
    return __atomic_load_n(words(replica+offset), __ATOMIC_ACQUIRE);
}
AI uint32_t r_alive(uint32_t root, uint32_t replica) {
    return __atomic_load_n(words(root+KANDELO_MG_ROOT_RUN), __ATOMIC_ACQUIRE)
        && r_load(replica,KANDELO_MG_REPLICA_RUN);
}
AI void r_ack(uint32_t replica,uint32_t epoch) {
    __atomic_store_n(words(replica+KANDELO_MG_REPLICA_ACK),epoch,__ATOMIC_RELEASE);
    __builtin_wasm_memory_atomic_notify((int*)words(replica+KANDELO_MG_REPLICA_ACK),1);
}
// Source safe points have no surviving physical address temporary. A queue
// acknowledgment is weaker: its physical wait target stays pinned until the
// returning helper retires its node. Neither acknowledgment is a stop fence.
EXPORT("vm_checkpoint")
void vm_checkpoint(uint32_t root,uint32_t replica) {
    if(!root||!replica||!r_alive(root,replica))fail();
    uint32_t epoch=r_load(replica,KANDELO_MG_REPLICA_REQUEST);
    while(epoch) {
        r_ack(replica,epoch);
        if(epoch&KANDELO_MG_REPLICA_REQUEST_GRACE) {
            // A grace request asks only that this task pass a safe point,
            // where it holds no translation: a copy-on-write break keeps the
            // old frame from being written in place or reused until every
            // other task of the image has. Clear it unless a newer request
            // replaced it, and restore the idle word. The kernel publishes a
            // stop or request before it clears idle, so the checks below see
            // any reason the idle word was cleared for.
            uint32_t expected=epoch;
            if(__atomic_compare_exchange_n(words(replica+KANDELO_MG_REPLICA_REQUEST),&expected,0,0,
                    __ATOMIC_SEQ_CST,__ATOMIC_SEQ_CST))
                __atomic_store_n(words(replica+KANDELO_MG_REPLICA_CHECKPOINT_IDLE),1,__ATOMIC_SEQ_CST);
        } else {
            while(r_load(replica,KANDELO_MG_REPLICA_REQUEST)==epoch) {
                if(!r_alive(root,replica))fail();
                __builtin_wasm_memory_atomic_wait32((int*)words(replica+KANDELO_MG_REPLICA_REQUEST),epoch,-1);
            }
        }
        if(!r_alive(root,replica))fail();
        epoch=r_load(replica,KANDELO_MG_REPLICA_REQUEST);
    }
    // ACK is the last acknowledged epoch. The owner must require its exact
    // currently requested epoch, never treat a stale ACK as current parking.
}
AI uint32_t effective(uint32_t p, uint64_t offset, uint32_t n, uint32_t root) {
    if (!root || offset > UINT32_MAX) fail();
    uint64_t q = (uint64_t)p + offset;
    uint64_t limit = (uint64_t)__atomic_load_n(&words(root)[0], __ATOMIC_ACQUIRE) * PAGE;
    if (q > limit || n > limit - q) fail();
    return (uint32_t)q;
}
// PTE bit 2: fork() left this private frame shared with another image.
#define COPY_ON_WRITE KANDELO_MG_PTE_COPY_ON_WRITE
// The import is bound to this exact task's kernel channel. The kernel gives
// the page a frame only this image names, copying it if another image still
// shares it, and returns the physical address, or -1 when it refuses.
__attribute__((import_module(KANDELO_MG_COW_MODULE), import_name(KANDELO_MG_COW_IMPORT)))
extern uint32_t kernel_break_cow(uint32_t address);
// `rights` bits 0-1 are the rights the entry must grant. A write (bit 1), or
// bit 2 for atomic wait and notify, must also land on a private frame. One
// test covers every refusal, so a load costs no branch beyond its rights
// check and a store only a few ALU operations.
AI uint32_t refused(uint32_t e, uint32_t rights) {
    return ((e & rights & 3) ^ (rights & 3)) | !(e & -PAGE)
        | (e & (rights | rights << 1) & COPY_ON_WRITE);
}
// The slow path of a translation: a refused access traps, and a write-class
// access to a copy-on-write page asks the kernel to break it. The kernel's
// answer is used only while this table still names that frame privately:
// while this task waited, a sibling's fork may have aliased it again.
__attribute__((noinline))
static uint32_t vm_break(uint32_t p, uint32_t rights, uint32_t root) {
    uint32_t *entry = words(root + HEADER) + (p >> 16);
    for (;;) {
        uint32_t e = __atomic_load_n(entry, __ATOMIC_ACQUIRE);
        if (((e & rights & 3) ^ (rights & 3)) | !(e & -PAGE)) fail();
        if (!refused(e, rights)) return (e & -PAGE) | (p & (PAGE - 1));
        uint32_t a = kernel_break_cow(p);
        if (a == UINT32_MAX || ((a ^ p) & (PAGE - 1))) fail();
        e = __atomic_load_n(entry, __ATOMIC_ACQUIRE);
        if (!refused(e, rights) && (e & -PAGE) == (a & -PAGE)) return a;
    }
}
AI uint32_t page(uint32_t p, uint32_t rights, uint32_t root) {
    uint32_t e = words(root + HEADER)[p >> 16];
    if (refused(e, rights)) return vm_break(p, rights, root);
    return (e & -PAGE) | (p & (PAGE - 1));
}
// The span of an already checked effective range [p, p + n). A break waits
// for the kernel, and a sibling may fork meanwhile, aliasing a page this span
// already translated. When a later page needs the slow path, translate the
// whole span again, so no translation survives a break.
AI uint32_t span(uint32_t p, uint32_t n, uint32_t rights, uint32_t root) {
    if (!n) return 0;
    uint64_t end = (uint64_t)p + n;
restart:;
    uint32_t first = page(p, rights, root), contiguous = 1;
    for (uint64_t q = ((uint64_t)p & -(uint64_t)PAGE) + PAGE; q < end; q += PAGE) {
        uint32_t e = words(root + HEADER)[q >> 16];
        if (refused(e, rights)) {
            (void)vm_break((uint32_t)q, rights, root);
            goto restart;
        }
        if ((e & -PAGE) != (uint64_t)first + q - p)
            contiguous = 0;
    }
    return contiguous ? first : 0;
}
// Inlined at each fixed-rights caller, so a load folds the copy-on-write test
// away and a store's is a constant mask.
EXPORT("vm_span")
uint32_t vm_span(uint32_t p, uint32_t n, uint32_t rights, uint32_t root) {
    return span(effective(p, 0, n, root), n, rights, root);
}
// The access helpers check the effective range once, then find its span.
EXPORT("vm_read_address")
uint32_t vm_read_address(uint32_t base, uint64_t offset, uint32_t n, uint32_t root, uint32_t scratch) {
    uint32_t p = effective(base, offset, n, root);
    uint32_t a = span(p, n, 1, root);
    if (a) return a;
    if (n > 16) fail();
    for (uint32_t i = 0; i < n; i++)
        *(uint8_t *)(uintptr_t)(scratch + i) = *(uint8_t *)(uintptr_t)page(p + i, 1, root);
    return scratch;
}
EXPORT("vm_write_address")
uint32_t vm_write_address(uint32_t base, uint64_t offset, uint32_t n, uint32_t root, uint32_t scratch) {
    uint32_t p = effective(base, offset, n, root);
    uint32_t a = span(p, n, 2, root);
    if (a) return a;
    if (n > 16) fail();
    return scratch;
}
EXPORT("vm_write_commit")
void vm_write_commit(uint32_t base, uint64_t offset, uint32_t n, uint32_t root, uint32_t scratch, uint32_t chosen) {
    if (chosen != scratch) return;
    uint32_t p = effective(base, offset, n, root);
    for (uint32_t i = 0; i < n; i++)
        *(uint8_t *)(uintptr_t)page(p + i, 2, root) = *(uint8_t *)(uintptr_t)(scratch + i);
}
EXPORT("vm_atomic_address")
uint32_t vm_atomic_address(uint32_t base, uint64_t offset, uint32_t n, uint32_t rights, uint32_t root) {
    uint32_t p = effective(base, offset, n, root);
    if (p & (n - 1)) fail();
    uint32_t a = span(p, n, rights, root);
    if (!a) fail();
    return a;
}
AI uint32_t vm_copy_address(uint32_t p, uint32_t rights, uint32_t root) { return page(p, rights, root); }
AI uint8_t vm_copy_read(uint32_t p) { return *(uint8_t *)(uintptr_t)p; }
AI void vm_copy_write(uint32_t p, uint8_t value) { *(uint8_t *)(uintptr_t)p = value; }
AI void vm_copy_raw(uint32_t d, uint32_t s, uint32_t n) {
    __builtin_memmove((void *)(uintptr_t)d, (void *)(uintptr_t)s, n);
}
AI void vm_copy_poll(uint32_t root, uint32_t replica) {
    // Stop may abandon a partial copy, just as terminating an ordinary writer
    // may. Do not acknowledge a reversible mapping barrier with live cursors.
    if (!r_alive(root, replica)) fail();
}
EXPORT("vm_bulk_poll")
void vm_bulk_poll(uint32_t root, uint32_t replica) { vm_copy_poll(root, replica); }
#define VM_COPY_INLINE AI
#define VM_COPY_PAGE_BYTES PAGE
#define VM_COPY_BITMAP_BYTES KANDELO_MG_BITMAP_BYTES
#include "copy-graph.h"
EXPORT("vm_copy")
void vm_copy(uint32_t dst, uint32_t src, uint32_t n, uint32_t root, uint32_t scratch, uint32_t replica) {
    // Break every destination page before translating any source page: a
    // source translated first could name the frame a break then replaces.
    uint32_t d = span(dst, n, 2, root), s = span(src, n, 1, root);
    struct vm_copy_graph_context context = {
        .dst = dst, .src = src, .n = n, .root = root, .replica = replica,
        .scratch = scratch, .capacity = words(root)[2],
    };
    vm_copy_bounded(&context, s, d);
}
EXPORT("vm_fill")
void vm_fill(uint32_t dst, uint32_t value, uint32_t n, uint32_t root) {
    uint32_t d = span(dst, n, 2, root);
    if (!n) return;
    if (d) { __builtin_memset((void *)(uintptr_t)d, value, n); return; }
    for (uint32_t i = 0; i < n; i++) *(uint8_t *)(uintptr_t)page(dst + i, 2, root) = value;
}
EXPORT("vm_size")
uint32_t vm_size(uint32_t root) { if (!root) fail(); return __atomic_load_n(&words(root)[0], __ATOMIC_ACQUIRE); }
EXPORT("vm_initialize_gate")
uint32_t vm_initialize_gate(uint32_t root, uint32_t fresh, uint32_t replica) {
    if (!root || !replica || replica%KANDELO_MG_REPLICA_BYTES || fresh > 2 || words(root)[0] > words(root)[1]
        || words(replica+KANDELO_MG_REPLICA_MAGIC_OFFSET)[0]!=KANDELO_MG_REPLICA_MAGIC
        || words(replica+KANDELO_MG_REPLICA_ROOT)[0]!=root || !r_alive(root,replica)) fail();
    if (fresh == 2) {
        if (__atomic_load_n(&words(root)[3], __ATOMIC_ACQUIRE) != 1) fail();
        return 0; // Attach: drop this instance's active data without replaying it.
    }
    uint32_t expected = 0;
    if (!__atomic_compare_exchange_n(&words(root)[3], &expected, 1, 0, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE)) fail();
    return fresh;
}
// The import is bound to this exact task's kernel channel. Frame selection,
// budget checks, zeroing, PTE publication and custody belong to the kernel.
__attribute__((import_module(KANDELO_MG_GROWTH_MODULE), import_name(KANDELO_MG_GROWTH_IMPORT)))
extern uint32_t kernel_private_grow(uint32_t delta);
EXPORT("vm_grow")
uint32_t vm_grow(uint32_t delta, uint32_t root) {
    if (!root) fail();
    return kernel_private_grow(delta);
}

#include "vm-wait-queue.h"
