# kandelo-gl

Kandelo's EGL and OpenGL ES driver (`crates/kandelo-gl`) as one shared
library, `/usr/lib/libkandelo-gl.so.1`. Depend on it from a shared library
that calls EGL or GLES, and from the programs linked against such a library.
Other programs keep the static driver in the SDK sysroot.
[The SDK guide](../../../docs/sdk-guide.md#the-gl-driver-as-a-shared-library)
says how to use it.

`libEGL.so` and `libGLESv2.so` are for the linker only. Both are the library
above under its own soname, so a program has one driver whichever it names.
Do not install them in an image: files of their own would be drivers of their
own.

`libEGL.a` and `libGLESv2.a` are the sysroot's archives, for a program that
chooses `-fkandelo-link=static`.
