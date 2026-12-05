/* The kgpu v2 entry point declared without its import module: the control
 * for kgpu-gl-link.test.ts's v2_import_links_without_allowance. The SDK's
 * link allowance (libc/glue/kandelo-link-imports.txt) does not name
 * __kandelo_kgpu_v2, so this must fail to link; the driver's
 * module-qualified import is what lets it link. */
extern int __kandelo_kgpu_v2(void *arg, int size, int op);

int main(void) {
    return __kandelo_kgpu_v2(0, 0, 0);
}
