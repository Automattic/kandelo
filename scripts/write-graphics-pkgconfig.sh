#!/usr/bin/env bash
# Write relocatable pkg-config metadata for Kandelo's sysroot graphics shims.
set -euo pipefail

group="${1:-}"
pc_dir="${2:-}"
if [ -z "$group" ] || [ -z "$pc_dir" ]; then
    echo "usage: write-graphics-pkgconfig.sh <dri|gles> <pkgconfig-dir>" >&2
    exit 2
fi

mkdir -p "$pc_dir"

case "$group" in
    dri)
        # The sysroot's libdrm.a comes from this package, and programs check
        # its version: wlroots 0.20.3 needs 2.4.129.
        libdrm_toml="$(dirname "$0")/../packages/registry/libdrm/package.toml"
        libdrm_version="$(sed -n 's/^version = "\([0-9.]*\)"$/\1/p' "$libdrm_toml")"
        if [ -z "$libdrm_version" ]; then
            echo "write-graphics-pkgconfig.sh: no version in $libdrm_toml" >&2
            exit 1
        fi
        cat >"$pc_dir/libdrm.pc" <<EOF
prefix=\${pcfiledir}/../..
libdir=\${prefix}/lib
includedir=\${prefix}/include

Name: libdrm
Description: Direct Rendering Manager library, KMS subset
Version: $libdrm_version
Libs: -L\${libdir} -ldrm
Cflags: -I\${includedir} -I\${includedir}/libdrm -I\${includedir}/drm
EOF

        # The version is the Mesa gbm API level the shim implements: 21.1
        # added gbm_bo_get_fd_for_plane, which wlroots' allocator requires.
        cat >"$pc_dir/gbm.pc" <<'EOF'
prefix=${pcfiledir}/../..
libdir=${prefix}/lib
includedir=${prefix}/include

Name: gbm
Description: Kandelo wasm GBM userspace shim
Version: 21.1.0
Libs: -L${libdir} -lgbm -ldrm
Cflags: -I${includedir} -I${includedir}/libdrm -I${includedir}/drm
EOF
        ;;
    gles)
        cat >"$pc_dir/egl.pc" <<'EOF'
prefix=${pcfiledir}/../..
libdir=${prefix}/lib
includedir=${prefix}/include

Name: egl
Description: Kandelo wasm EGL userspace shim
Version: 1.0.0
Libs: -L${libdir} -lEGL
Cflags: -I${includedir}
EOF

        cat >"$pc_dir/glesv2.pc" <<'EOF'
prefix=${pcfiledir}/../..
libdir=${prefix}/lib
includedir=${prefix}/include

Name: glesv2
Description: Kandelo wasm GLESv2 userspace shim
Version: 1.0.0
Libs: -L${libdir} -lGLESv2
Cflags: -I${includedir}
EOF
        ;;
    *)
        echo "write-graphics-pkgconfig.sh: unsupported group '$group' (expected dri or gles)" >&2
        exit 2
        ;;
esac
