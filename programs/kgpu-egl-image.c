/*
 * A kgpu BO shared between two processes as an EGLImage (Rust GPU slice 5
 * Task 7, ruling G9), on a kgpu display machine.
 *
 * The parent makes a 64x64 ARGB8888 GPU BO with gbm_bo_create, imports
 * its dma-buf as an EGLImage, makes a renderbuffer its sibling, clears it
 * red through a framebuffer object and waits with glFinish. It then sends
 * the dma-buf's PRIME fd over a socketpair (SCM_RIGHTS) to a forked child,
 * which imports it as an EGLImage texture, draws it into a pbuffer and
 * reads back 255 0 0 255. The child then draws it again and deletes the
 * texture before the draw is flushed, which must still read red (review
 * I1). Each prints "image ok". The parent destroys its
 * image right after the renderbuffer becomes its sibling, so the
 * renderbuffer's own reference must keep the storage (review I4).
 *
 * Links the Rust driver (libkandelo_gl.a), then libgbm and libdrm
 * (scripts/build-programs.sh), never the old-stack EGL and GLES archives.
 */
#define EGL_EGLEXT_PROTOTYPES
#define GL_GLEXT_PROTOTYPES
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <fcntl.h>
#include <gbm.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define SIZE 64
#define FOURCC_ARGB8888 0x34325241

static int fail(const char *who, const char *call, unsigned error) {
  printf("kgpu-egl-image %s: %s failed: 0x%x\n", who, call, error);
  return 1;
}

/* A surfaceless display with an ES2 context current on a SIZE x SIZE
 * pbuffer. */
static int egl_setup(const char *who, EGLDisplay *out) {
  EGLDisplay dpy = eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL);
  if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, NULL, NULL)) return fail(who, "eglInitialize", eglGetError());
  const EGLint config_attribs[] = {
      EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE,
  };
  EGLConfig config;
  EGLint n = 0;
  if (!eglChooseConfig(dpy, config_attribs, &config, 1, &n) || n < 1) return fail(who, "eglChooseConfig", eglGetError());
  const EGLint surface_attribs[] = {EGL_WIDTH, SIZE, EGL_HEIGHT, SIZE, EGL_NONE};
  EGLSurface surface = eglCreatePbufferSurface(dpy, config, surface_attribs);
  const EGLint context_attribs[] = {EGL_CONTEXT_MAJOR_VERSION, 2, EGL_NONE};
  EGLContext context = eglCreateContext(dpy, config, EGL_NO_CONTEXT, context_attribs);
  if (surface == EGL_NO_SURFACE || context == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, surface, surface, context)) {
    return fail(who, "context setup", eglGetError());
  }
  *out = dpy;
  return 0;
}

static EGLImageKHR import(EGLDisplay dpy, int fd) {
  const EGLint attribs[] = {
      EGL_WIDTH, SIZE, EGL_HEIGHT, SIZE, EGL_LINUX_DRM_FOURCC_EXT, FOURCC_ARGB8888,
      EGL_DMA_BUF_PLANE0_FD_EXT, fd, EGL_DMA_BUF_PLANE0_OFFSET_EXT, 0,
      EGL_DMA_BUF_PLANE0_PITCH_EXT, SIZE * 4, EGL_NONE,
  };
  return eglCreateImageKHR(dpy, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attribs);
}

static int send_fd(int sock, int fd) {
  char byte = 'f';
  struct iovec iov = {&byte, 1};
  char control[CMSG_SPACE(sizeof(int))];
  memset(control, 0, sizeof control);
  struct msghdr msg = {0};
  msg.msg_iov = &iov;
  msg.msg_iovlen = 1;
  msg.msg_control = control;
  msg.msg_controllen = sizeof control;
  struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
  c->cmsg_level = SOL_SOCKET;
  c->cmsg_type = SCM_RIGHTS;
  c->cmsg_len = CMSG_LEN(sizeof(int));
  memcpy(CMSG_DATA(c), &fd, sizeof fd);
  return sendmsg(sock, &msg, 0) == 1 ? 0 : -1;
}

static int recv_fd(int sock) {
  char byte;
  struct iovec iov = {&byte, 1};
  char control[CMSG_SPACE(sizeof(int))];
  struct msghdr msg = {0};
  msg.msg_iov = &iov;
  msg.msg_iovlen = 1;
  msg.msg_control = control;
  msg.msg_controllen = sizeof control;
  if (recvmsg(sock, &msg, 0) != 1) return -1;
  struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
  if (!c || c->cmsg_type != SCM_RIGHTS) return -1;
  int fd;
  memcpy(&fd, CMSG_DATA(c), sizeof fd);
  return fd;
}

static GLuint shader(GLenum type, const char *source) {
  GLuint s = glCreateShader(type);
  glShaderSource(s, 1, &source, NULL);
  glCompileShader(s);
  GLint ok = 0;
  glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
  return ok ? s : 0;
}

/* The child: sample the shared BO into its pbuffer and read the center. */
static int child(int sock) {
  int fd = recv_fd(sock);
  if (fd < 0) return fail("child", "recvmsg", 0);
  EGLDisplay dpy;
  if (egl_setup("child", &dpy)) return 1;
  EGLImageKHR image = import(dpy, fd);
  if (image == EGL_NO_IMAGE_KHR) return fail("child", "eglCreateImageKHR", eglGetError());
  close(fd);
  GLuint texture;
  glGenTextures(1, &texture);
  glBindTexture(GL_TEXTURE_2D, texture);
  glEGLImageTargetTexture2DOES(GL_TEXTURE_2D, (GLeglImageOES)image);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
  /* The BO is one color, so one texel tells; a constant coordinate also
   * keeps the draw within what the host tests' WebGL 2 double evaluates. */
  GLuint v = shader(GL_VERTEX_SHADER, "attribute vec4 a_pos; void main() { gl_Position = a_pos; }\n");
  GLuint f = shader(GL_FRAGMENT_SHADER,
      "precision mediump float; uniform sampler2D u_tex;\n"
      "void main() { gl_FragColor = texture2D(u_tex, vec2(0.5, 0.5)); }\n");
  if (!v || !f) return fail("child", "glCompileShader", glGetError());
  GLuint p = glCreateProgram();
  glAttachShader(p, v);
  glAttachShader(p, f);
  glBindAttribLocation(p, 0, "a_pos");
  glLinkProgram(p);
  glUseProgram(p);
  glUniform1i(glGetUniformLocation(p, "u_tex"), 0);
  static const GLfloat quad[] = {-1, -1, 0, 1, 3, -1, 0, 1, -1, 3, 0, 1};
  glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, 0, quad);
  glEnableVertexAttribArray(0);
  glViewport(0, 0, SIZE, SIZE);
  glClearColor(0, 0, 1, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  unsigned char px[4] = {0};
  glReadPixels(SIZE / 2, SIZE / 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
  GLenum error = glGetError();
  if (error != GL_NO_ERROR) return fail("child", "draw", error);
  printf("kgpu-egl-image child: %u %u %u %u\n", px[0], px[1], px[2], px[3]);
  if (px[0] != 255 || px[1] != 0 || px[2] != 0 || px[3] != 255) return 1;
  /* A draw that samples the sibling is still queued when the texture is
   * deleted: the submission that carries it must still list the BO, or
   * the executor refuses the draw (slice 5 Task 7 review I1). */
  glClear(GL_COLOR_BUFFER_BIT);
  glDrawArrays(GL_TRIANGLES, 0, 3);
  glDeleteTextures(1, &texture);
  glFinish();
  error = glGetError();
  if (error != GL_NO_ERROR) return fail("child", "draw then delete", error);
  px[0] = px[1] = px[2] = px[3] = 0;
  glReadPixels(SIZE / 2, SIZE / 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
  printf("kgpu-egl-image child: after delete %u %u %u %u\n", px[0], px[1], px[2], px[3]);
  if (px[0] != 255 || px[1] != 0 || px[2] != 0 || px[3] != 255) return 1;
  eglDestroyImageKHR(dpy, image);
  printf("kgpu-egl-image child: image ok\n");
  return 0;
}

int main(void) {
  int drm = open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC);
  if (drm < 0) return fail("parent", "open", 0);
  struct gbm_device *gbm = gbm_create_device(drm);
  struct gbm_bo *bo = gbm ? gbm_bo_create(gbm, SIZE, SIZE, GBM_FORMAT_ARGB8888, GBM_BO_USE_RENDERING) : NULL;
  if (!bo) return fail("parent", "gbm_bo_create", 0);
  int prime = gbm_bo_get_fd(bo);
  if (prime < 0) return fail("parent", "gbm_bo_get_fd", 0);

  EGLDisplay dpy;
  if (egl_setup("parent", &dpy)) return 1;
  EGLImageKHR image = import(dpy, prime);
  if (image == EGL_NO_IMAGE_KHR) return fail("parent", "eglCreateImageKHR", eglGetError());
  GLuint rb, fb;
  glGenRenderbuffers(1, &rb);
  glBindRenderbuffer(GL_RENDERBUFFER, rb);
  glEGLImageTargetRenderbufferStorageOES(GL_RENDERBUFFER, (GLeglImageOES)image);
  /* The renderbuffer's own reference keeps the BO (review I4). */
  if (!eglDestroyImageKHR(dpy, image)) return fail("parent", "eglDestroyImageKHR", eglGetError());
  glGenFramebuffers(1, &fb);
  glBindFramebuffer(GL_FRAMEBUFFER, fb);
  glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
  GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
  if (status != GL_FRAMEBUFFER_COMPLETE) return fail("parent", "glCheckFramebufferStatus", status);
  glViewport(0, 0, SIZE, SIZE);
  glClearColor(1, 0, 0, 1);
  glClear(GL_COLOR_BUFFER_BIT);
  glFinish();
  GLenum error = glGetError();
  if (error != GL_NO_ERROR) return fail("parent", "clear", error);

  int pair[2];
  if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair) != 0) return fail("parent", "socketpair", 0);
  fflush(stdout);
  pid_t pid = fork();
  if (pid < 0) return fail("parent", "fork", 0);
  if (pid == 0) {
    close(pair[0]);
    int code = child(pair[1]);
    fflush(stdout);
    _exit(code);
  }
  close(pair[1]);
  if (send_fd(pair[0], prime) != 0) return fail("parent", "sendmsg", 0);
  int wstatus = 0;
  if (waitpid(pid, &wstatus, 0) != pid || !WIFEXITED(wstatus) || WEXITSTATUS(wstatus) != 0) {
    return fail("parent", "child", (unsigned)wstatus);
  }
  printf("kgpu-egl-image parent: image ok\n");
  return 0;
}
