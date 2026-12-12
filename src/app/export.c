#define GL_GLEXT_PROTOTYPES
#include <GL/gl.h>
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <gbm.h>
#include <fcntl.h>
#include <gst/gl/gl.h>
#include <stdatomic.h>
#include <stdint.h>
#include <unistd.h>

// NVDEC needs desktop GL pixel buffers for CUDA interop.
int video_display(GstElement *sink) {
    GstGLDisplay *display = gst_gl_display_new_with_type(GST_GL_DISPLAY_TYPE_WAYLAND);
    if (!display) return 0;
    gst_gl_display_filter_gl_api(display, GST_GL_API_OPENGL3);
    GstContext *context = gst_context_new(GST_GL_DISPLAY_CONTEXT_TYPE, TRUE);
    gst_context_set_gl_display(context, display);
    gst_element_set_context(sink, context);
    gst_context_unref(context);
    gst_object_unref(display);
    return 1;
}

typedef struct {
    uint64_t modifier, allocation;
    int format, stride, offset, fd;
} Export;

typedef struct {
    GstGLMemory *memory;
    Export *out;
    const uint64_t *modifiers;
    size_t count;
    int node;
} Request;

typedef struct {
    int node;
    struct gbm_device *device;
    struct gbm_bo *bo;
    uint64_t id;
} Target;

static void destroy_target(gpointer data) {
    Target *target = data;
    if (target->bo) gbm_bo_destroy(target->bo);
    if (target->device) gbm_device_destroy(target->device);
    if (target->node >= 0) close(target->node);
    g_free(target);
}

static Target *target_for(Request *request, int width, int height) {
    GstMiniObject *memory = GST_MINI_OBJECT_CAST(request->memory);
    GQuark key = g_quark_from_static_string("video-dma-target");
    Target *target = gst_mini_object_get_qdata(memory, key);
    if (target) return target;

    target = g_new0(Target, 1);
    target->node = fcntl(request->node, F_DUPFD_CLOEXEC, 0);
    if (target->node < 0) goto fail;
    target->device = gbm_create_device(target->node);
    if (!target->device) goto fail;
    target->bo = gbm_bo_create_with_modifiers2(target->device, width, height,
        GBM_FORMAT_ABGR8888, request->modifiers, request->count, GBM_BO_USE_RENDERING);
    if (!target->bo || gbm_bo_get_plane_count(target->bo) != 1) goto fail;

    static _Atomic uint64_t next = 1;
    target->id = atomic_fetch_add(&next, 1);
    // Holding the sample through the renderer's lease also reserves this target.
    gst_mini_object_set_qdata(memory, key, target, destroy_target);
    return target;
fail:
    destroy_target(target);
    return NULL;
}

static void export_texture(GstGLContext *context, gpointer data) {
    Request *request = data;
    Export *out = request->out;
    EGLDisplay display = eglGetCurrentDisplay();
    if (display == EGL_NO_DISPLAY ||
        !gst_gl_check_extension("EGL_EXT_image_dma_buf_import_modifiers",
            eglQueryString(display, EGL_EXTENSIONS))) return;
    void (*bind_image)(GLenum, void *) = (void (*)(GLenum, void *))
        gst_gl_context_get_proc_address(context, "glEGLImageTargetTexture2DOES");
    if (!bind_image) return;
    int width = GST_VIDEO_INFO_WIDTH(&request->memory->info);
    int height = GST_VIDEO_INFO_HEIGHT(&request->memory->info);
    Target *target = target_for(request, width, height);
    if (!target) return;
    int fd = gbm_bo_get_fd(target->bo);
    if (fd < 0) return;
    out->modifier = gbm_bo_get_modifier(target->bo);
    out->stride = gbm_bo_get_stride(target->bo);
    out->offset = gbm_bo_get_offset(target->bo, 0);
    out->format = GBM_FORMAT_ABGR8888;
    out->allocation = target->id;

    // EGL may otherwise choose a compressed layout Vulkan cannot sample.
    const EGLAttrib attrs[] = {
        EGL_WIDTH, width, EGL_HEIGHT, height, EGL_LINUX_DRM_FOURCC_EXT, out->format,
        EGL_DMA_BUF_PLANE0_FD_EXT, fd, EGL_DMA_BUF_PLANE0_OFFSET_EXT, out->offset,
        EGL_DMA_BUF_PLANE0_PITCH_EXT, out->stride,
        EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, (EGLint)out->modifier,
        EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, (EGLint)(out->modifier >> 32), EGL_NONE
    };
    EGLImage image = eglCreateImage(display, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attrs);
    if (image == EGL_NO_IMAGE_KHR) { close(fd); return; }
    GLint read, draw, binding;
    glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING, &read);
    glGetIntegerv(GL_DRAW_FRAMEBUFFER_BINDING, &draw);
    glGetIntegerv(GL_TEXTURE_BINDING_2D, &binding);
    GLuint texture, fb[2];
    glGenTextures(1, &texture);
    glBindTexture(GL_TEXTURE_2D, texture);
    bind_image(GL_TEXTURE_2D, image);
    glGenFramebuffers(2, fb);
    glBindFramebuffer(GL_READ_FRAMEBUFFER, fb[0]);
    glFramebufferTexture2D(GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D,
        gst_gl_memory_get_texture_id(request->memory), 0);
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, fb[1]);
    glFramebufferTexture2D(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    if (glCheckFramebufferStatus(GL_READ_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE &&
        glCheckFramebufferStatus(GL_DRAW_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE) {
        glBlitFramebuffer(0,0,width,height, 0,0,width,height, GL_COLOR_BUFFER_BIT, GL_NEAREST);
        glFinish();
        if (glGetError() == GL_NO_ERROR) out->fd = fd;
    }
    glBindFramebuffer(GL_READ_FRAMEBUFFER, read);
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, draw);
    glBindTexture(GL_TEXTURE_2D, binding);
    glDeleteFramebuffers(2, fb);
    glDeleteTextures(1, &texture);
    eglDestroyImage(display, image);
    if (out->fd < 0) close(fd);
}

void video_export(GstBuffer *buffer, Export *out, const uint64_t *modifiers, size_t count, int node) {
    if (gst_buffer_n_memory(buffer) != 1) return;
    GstMemory *memory = gst_buffer_peek_memory(buffer, 0);
    if (!gst_is_gl_memory(memory)) return;
    GstGLContext *context = GST_GL_BASE_MEMORY_CAST(memory)->context;
    GstGLSyncMeta *sync = gst_buffer_get_gl_sync_meta(buffer);
    if (sync) gst_gl_sync_meta_wait(sync, context);
    Request request = { GST_GL_MEMORY_CAST(memory), out, modifiers, count, node };
    gst_gl_context_thread_add(context, export_texture, &request);
}
