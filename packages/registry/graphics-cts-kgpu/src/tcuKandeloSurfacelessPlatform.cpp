// SPDX-License-Identifier: Apache-2.0
// dEQP platform port for the Rust GL driver (crates/kandelo-gl). All CTS
// cases, dispatch, comparisons and results are upstream.
//
// The driver offers EGL_MESA_platform_surfaceless and pbuffer surfaces
// only (slice 2 ruling S1), so this platform registers one surfaceless
// display factory and no native window or pixmap factory. Run the module
// with --deqp-surface-type=pbuffer; a window or pixmap request reaches
// upstream's "EGL platform doesn't support windows/pixmaps"
// NotSupportedError, which is the truthful answer. Upstream's
// eglu::GLContextFactory creates the pbuffer, the context and the GLES2
// function table (direct-linked, DEQP_GLES2_DIRECT_LINK).
#include "tcuPlatform.hpp"
#include "gluPlatform.hpp"
#include "egluPlatform.hpp"
#include "egluNativeDisplay.hpp"
#include "egluGLContextFactory.hpp"
#include "eglwLibrary.hpp"
#include "tcuFunctionLibrary.hpp"
#include "eglwEnums.hpp"
#include <EGL/egl.h>
#include <EGL/eglext.h>

namespace {
// The driver is linked statically: the EGL 1.4 functions come from the
// unchanged upstream static table, and everything later (here only
// eglGetPlatformDisplay) from the driver's own eglGetProcAddress. A
// function the driver lacks stays null; nothing is substituted.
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

// Only eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, ...) is used, so
// the runner exercises the surfaceless platform path. The driver also
// answers eglGetDisplay(EGL_DEFAULT_DISPLAY) with the same display; it does
// not advertise EGL_EXT_platform_base.
constexpr eglu::NativeDisplay::Capability displayCaps = eglu::NativeDisplay::CAPABILITY_GET_DISPLAY_PLATFORM;

class Display final : public eglu::NativeDisplay {
public:
    Display() : NativeDisplay(displayCaps, EGL_PLATFORM_SURFACELESS_MESA, "EGL_MESA_platform_surfaceless") {}
    // EGL_MESA_platform_surfaceless: native_display must be EGL_DEFAULT_DISPLAY,
    // which is the null native handle whatever EGLNativeDisplayType is.
    void *getPlatformNative() override { return nullptr; }
    const eglw::EGLAttrib *getPlatformAttributes() const override { return nullptr; }
    const eglw::Library &getLibrary() const override { return m_library; }
private:
    Library m_library;
};

class DisplayFactory final : public eglu::NativeDisplayFactory {
public:
    DisplayFactory() : NativeDisplayFactory("surfaceless", "Kandelo kgpu surfaceless display", displayCaps,
                                           EGL_PLATFORM_SURFACELESS_MESA, "EGL_MESA_platform_surfaceless") {}
    eglu::NativeDisplay *createDisplay(const eglw::EGLAttrib *attributes = nullptr) const override {
        if (attributes && attributes[0] != EGL_NONE)
            TCU_THROW(NotSupportedError, "surfaceless display factory attributes are not supported");
        return new Display();
    }
};

class Platform final : public tcu::Platform, public glu::Platform, public eglu::Platform {
public:
    Platform() {
        m_nativeDisplayFactoryRegistry.registerFactory(new DisplayFactory());
        m_contextFactoryRegistry.registerFactory(new eglu::GLContextFactory(m_nativeDisplayFactoryRegistry));
    }
    const glu::Platform &getGLPlatform() const override { return *this; }
    const eglu::Platform &getEGLPlatform() const override { return *this; }
};
} // namespace

tcu::Platform *createPlatform() { return new Platform(); }
