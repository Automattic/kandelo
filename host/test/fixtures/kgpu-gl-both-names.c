/* One EGL and one GL call, for kgpu-gl-link.test.ts's
 * links_once_with_both_names (Rust GPU slice 6, ruling H1): linked against
 * the kandelo-gl package's libEGL.a and libGLESv2.a in both orders, and
 * against one of them alone, it must link without a duplicate symbol and
 * with the same code each time. */
#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <stdio.h>

int main(void) {
    EGLDisplay display = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    EGLBoolean initialized = eglInitialize(display, NULL, NULL);
    glClear(GL_COLOR_BUFFER_BIT);
    printf("initialize %d error 0x%x\n", (int)initialized, (unsigned)eglGetError());
    return 0;
}
