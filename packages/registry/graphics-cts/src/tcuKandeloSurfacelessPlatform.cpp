// SPDX-License-Identifier: Apache-2.0
// dEQP platform port for the Rust GL driver (crates/kandelo-gl). All CTS
// cases, dispatch, comparisons and results are upstream.
//
// Two display factories, written for this package from the dEQP platform
// API (egluNativeDisplay.hpp, egluNativeWindow.hpp):
//
// - "surfaceless" (registered first, so it is the default when no display
//   type is named): EGL_MESA_platform_surfaceless, pbuffers only. No native
//   window or pixmap factory, so a window or pixmap request reaches
//   upstream's "EGL platform doesn't support windows/pixmaps"
//   NotSupportedError. dEQP-GLES2 uses it only on pbuffers
//   (KANDELO_CTS_KGPU_SURFACE=pbuffer in scripts/run-graphics-cts.sh).
// - "gbm" (Rust GPU slice 5 Task 11; --deqp-egl-display-type=gbm):
//   EGL_KHR_platform_gbm on a gbm_device of /dev/dri/renderD128, with one
//   window factory that makes a gbm_surface per window. On a kgpu display
//   computer the surface's frames are kgpu BOs and the driver renders into
//   them directly (ruling G9). dEQP-EGL uses it, and so does dEQP-GLES2 by
//   default, on hidden windows (Rust GPU slice 6 Task 6,
//   tests/graphics/cts-guest.ts).
//
// Neither has a pixmap factory: the driver has no pixmap surfaces. Upstream's
// eglu::GLContextFactory creates the render contexts and the GLES2
// function table (direct-linked, DEQP_GLES2_DIRECT_LINK).
#include "tcuPlatform.hpp"
#include "gluPlatform.hpp"
#include "egluPlatform.hpp"
#include "egluNativeDisplay.hpp"
#include "egluNativeWindow.hpp"
#include "egluGLContextFactory.hpp"
#include "egluUtil.hpp"
#include "eglwLibrary.hpp"
#include "tcuFunctionLibrary.hpp"
#include "eglwEnums.hpp"
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <gbm.h>
#include <cerrno>
#include <cstring>
#include <fcntl.h>
#include <string>
#include <unistd.h>

namespace {
// The driver is linked statically: the EGL 1.4 functions come from the
// unchanged upstream static table, and everything later (eglGetPlatformDisplay,
// eglCreatePlatformWindowSurface, the sync and image functions) from the
// driver's own eglGetProcAddress. A function the driver lacks stays null;
// nothing is substituted.
const tcu::StaticFunctionLibrary::Entry core14Entries[] = {
#include "eglwStaticLibrary14.inl"
};

class Loader final : public eglw::FunctionLoader {
public:
    Loader() : m_core(core14Entries, DE_LENGTH_OF_ARRAY(core14Entries)) {}
    eglw::GenericFuncType get(const char *name) const override {
        const deFunctionPtr linked = m_core.getFunction(name);
        return linked ? reinterpret_cast<eglw::GenericFuncType>(linked)
                      : reinterpret_cast<eglw::GenericFuncType>(eglGetProcAddress(name));
    }
private:
    tcu::StaticFunctionLibrary m_core;
};

class Library final : public eglw::FuncPtrLibrary {
public:
    Library() {
        const Loader loader;
        eglw::initCore(&m_egl, &loader);
        eglw::initExtensions(&m_egl, &loader);
    }
};

std::string errnoText(const char *what) {
    return std::string(what) + " failed: " + std::strerror(errno);
}

// ---------------------------------------------------------------------------
// Surfaceless

// Only eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, ...) is used, so
// the runner exercises the surfaceless platform path. The driver also
// answers eglGetDisplay(EGL_DEFAULT_DISPLAY) with the same display; it does
// not advertise EGL_EXT_platform_base.
constexpr eglu::NativeDisplay::Capability surfacelessCaps = eglu::NativeDisplay::CAPABILITY_GET_DISPLAY_PLATFORM;

class SurfacelessDisplay final : public eglu::NativeDisplay {
public:
    SurfacelessDisplay()
        : NativeDisplay(surfacelessCaps, EGL_PLATFORM_SURFACELESS_MESA, "EGL_MESA_platform_surfaceless") {}
    // EGL_MESA_platform_surfaceless: native_display must be EGL_DEFAULT_DISPLAY,
    // which is the null native handle whatever EGLNativeDisplayType is.
    void *getPlatformNative() override { return nullptr; }
    const eglw::EGLAttrib *getPlatformAttributes() const override { return nullptr; }
    const eglw::Library &getLibrary() const override { return m_library; }
private:
    Library m_library;
};

class SurfacelessDisplayFactory final : public eglu::NativeDisplayFactory {
public:
    SurfacelessDisplayFactory()
        : NativeDisplayFactory("surfaceless", "Kandelo kgpu surfaceless display", surfacelessCaps,
                               EGL_PLATFORM_SURFACELESS_MESA, "EGL_MESA_platform_surfaceless") {}
    eglu::NativeDisplay *createDisplay(const eglw::EGLAttrib *attributes = nullptr) const override {
        if (attributes && attributes[0] != EGL_NONE)
            TCU_THROW(NotSupportedError, "surfaceless display factory attributes are not supported");
        return new SurfacelessDisplay();
    }
};

// ---------------------------------------------------------------------------
// GBM

// The driver takes a gbm_device through eglGetDisplay, the core
// eglGetPlatformDisplay and, since Rust GPU slice 7 Task 1,
// EGL_EXT_platform_base's eglGetPlatformDisplayEXT (EGL_KHR_platform_gbm
// for all three).
constexpr eglu::NativeDisplay::Capability gbmDisplayCaps = static_cast<eglu::NativeDisplay::Capability>(
    eglu::NativeDisplay::CAPABILITY_GET_DISPLAY_LEGACY | eglu::NativeDisplay::CAPABILITY_GET_DISPLAY_PLATFORM |
    eglu::NativeDisplay::CAPABILITY_GET_DISPLAY_PLATFORM_EXT);

// A window is a gbm_surface, passed as the native window to
// eglCreateWindowSurface, the core eglCreatePlatformWindowSurface and
// EGL_EXT_platform_base's eglCreatePlatformWindowSurfaceEXT
// (EGL_KHR_platform_gbm). Its size is fixed at creation, so it can be read
// but not changed: GBM has no resize, and a test that needs one gets
// upstream's NotSupportedError. A gbm_surface is not a window on a screen;
// its frames reach one only if the program scans them out through KMS, which
// dEQP does not do, so no screen size or screen readback is claimed.
constexpr eglu::NativeWindow::Capability gbmWindowCaps = static_cast<eglu::NativeWindow::Capability>(
    eglu::NativeWindow::CAPABILITY_CREATE_SURFACE_LEGACY | eglu::NativeWindow::CAPABILITY_CREATE_SURFACE_PLATFORM |
    eglu::NativeWindow::CAPABILITY_CREATE_SURFACE_PLATFORM_EXTENSION | eglu::NativeWindow::CAPABILITY_GET_SURFACE_SIZE);

// The size of a window the test leaves to the platform (SIZE_DONT_CARE). GBM
// needs a concrete size, and nothing else chooses one here.
constexpr int defaultWindowSide = 256;

// The render node: the driver's own device (ruling G9), and the node a
// program without DRM master allocates GBM buffers on.
constexpr const char *renderNode = "/dev/dri/renderD128";

class GbmDisplay final : public eglu::NativeDisplay {
public:
    GbmDisplay() : NativeDisplay(gbmDisplayCaps, EGL_PLATFORM_GBM_KHR, "EGL_KHR_platform_gbm") {
        m_fd = open(renderNode, O_RDWR | O_CLOEXEC);
        if (m_fd < 0)
            throw tcu::ResourceError(errnoText("open(/dev/dri/renderD128)"));
        m_device = gbm_create_device(m_fd);
        if (!m_device) {
            const std::string message = errnoText("gbm_create_device");
            close(m_fd);
            throw tcu::ResourceError(message);
        }
    }
    ~GbmDisplay() override {
        gbm_device_destroy(m_device);
        close(m_fd);
    }
    eglw::EGLNativeDisplayType getLegacyNative() override {
        return reinterpret_cast<eglw::EGLNativeDisplayType>(m_device);
    }
    // dEQP passes this to eglGetPlatformDisplayEXT too.
    void *getPlatformNative() override { return m_device; }
    // EGL_KHR_platform_gbm defines no display attributes.
    const eglw::EGLAttrib *getPlatformAttributes() const override { return nullptr; }
    const eglw::Library &getLibrary() const override { return m_library; }
    gbm_device *device() const { return m_device; }
private:
    Library m_library;
    int m_fd = -1;
    gbm_device *m_device = nullptr;
};

class GbmWindow final : public eglu::NativeWindow {
public:
    GbmWindow(gbm_device *device, int width, int height, uint32_t format)
        : NativeWindow(gbmWindowCaps), m_size(width, height) {
        // Rendering only: dEQP never scans a window out, and the CPU-front
        // usages (WRITE, LINEAR, CURSOR) are refused by kgpu windows (G12).
        m_surface = gbm_surface_create(device, static_cast<uint32_t>(width), static_cast<uint32_t>(height), format,
                                       GBM_BO_USE_RENDERING);
        if (!m_surface)
            throw tcu::ResourceError(errnoText("gbm_surface_create"));
    }
    ~GbmWindow() override { gbm_surface_destroy(m_surface); }
    eglw::EGLNativeWindowType getLegacyNative() override {
        return reinterpret_cast<eglw::EGLNativeWindowType>(m_surface);
    }
    void *getPlatformNative() override { return m_surface; }
    // The EXT entry point takes the same gbm_surface (EGL_KHR_platform_gbm).
    void *getPlatformExtension() override { return m_surface; }
    tcu::IVec2 getSurfaceSize() const override { return m_size; }
private:
    gbm_surface *m_surface = nullptr;
    const tcu::IVec2 m_size;
};

class GbmWindowFactory final : public eglu::NativeWindowFactory {
public:
    GbmWindowFactory() : NativeWindowFactory("gbm", "Kandelo kgpu GBM surface", gbmWindowCaps) {}

    // A gbm_surface's format must equal its config's native visual, so a
    // window is only made for a config.
    eglu::NativeWindow *createWindow(eglu::NativeDisplay *, const eglu::WindowParams &) const override {
        TCU_THROW(NotSupportedError, "a GBM surface takes its format from an EGLConfig's EGL_NATIVE_VISUAL_ID");
    }

    // The window's visibility is accepted as given: a gbm_surface has no
    // window system to map or hide it in, and the platform claims no
    // CAPABILITY_CHANGE_VISIBILITY, screen size or screen readback, so no
    // test can observe a screen through it. Surface attributes (attribList)
    // belong to the EGL surface, not the native window.
    eglu::NativeWindow *createWindow(eglu::NativeDisplay *nativeDisplay, eglw::EGLDisplay display,
                                     eglw::EGLConfig config, const eglw::EGLAttrib *,
                                     const eglu::WindowParams &params) const override {
        GbmDisplay *gbm = dynamic_cast<GbmDisplay *>(nativeDisplay);
        TCU_CHECK_INTERNAL(gbm != nullptr);
        const eglw::EGLint visual =
            eglu::getConfigAttribInt(nativeDisplay->getLibrary(), display, config, EGL_NATIVE_VISUAL_ID);
        const int width = params.width == eglu::WindowParams::SIZE_DONT_CARE ? defaultWindowSide : params.width;
        const int height = params.height == eglu::WindowParams::SIZE_DONT_CARE ? defaultWindowSide : params.height;
        return new GbmWindow(gbm->device(), width, height, static_cast<uint32_t>(visual));
    }
};

class GbmDisplayFactory final : public eglu::NativeDisplayFactory {
public:
    GbmDisplayFactory()
        : NativeDisplayFactory("gbm", "Kandelo kgpu GBM display on /dev/dri/renderD128", gbmDisplayCaps,
                               EGL_PLATFORM_GBM_KHR, "EGL_KHR_platform_gbm") {
        m_nativeWindowRegistry.registerFactory(new GbmWindowFactory());
    }
    eglu::NativeDisplay *createDisplay(const eglw::EGLAttrib *attributes = nullptr) const override {
        if (attributes && attributes[0] != EGL_NONE)
            TCU_THROW(NotSupportedError, "EGL_KHR_platform_gbm defines no display attributes");
        return new GbmDisplay();
    }
};

class Platform final : public tcu::Platform, public glu::Platform, public eglu::Platform {
public:
    Platform() {
        // The first factory is the default display type.
        m_nativeDisplayFactoryRegistry.registerFactory(new SurfacelessDisplayFactory());
        m_nativeDisplayFactoryRegistry.registerFactory(new GbmDisplayFactory());
        m_contextFactoryRegistry.registerFactory(new eglu::GLContextFactory(m_nativeDisplayFactoryRegistry));
    }
    const glu::Platform &getGLPlatform() const override { return *this; }
    const eglu::Platform &getEGLPlatform() const override { return *this; }
};
} // namespace

tcu::Platform *createPlatform() { return new Platform(); }
