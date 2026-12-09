#ifndef MOSH_H
#define MOSH_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct MoshRuntime MoshRuntime;

/* Create and destroy a single-threaded interpreter runtime. */
MoshRuntime *mosh_runtime_new(void);
void mosh_runtime_free(MoshRuntime *runtime);

/*
 * Evaluate a complete NUL-terminated UTF-8 Mosh source string.
 * Returns an owned JSON string:
 *   {"ok":true,"value":"..."}
 *   {"ok":false,"error":"..."}
 * Release every returned string with mosh_string_free().
 */
char *mosh_runtime_eval(MoshRuntime *runtime, const char *source_utf8);

/*
 * Submit a camera luminance frame. The runtime copies the input bytes.
 * The host must keep runtime and luma valid for the duration of this call,
 * and serialize this operation with evaluation and runtime destruction.
 * Returns true only when the frame layout is valid and the frame is accepted.
 */
bool mosh_runtime_submit_camera_frame(
    MoshRuntime *runtime,
    uint32_t width,
    uint32_t height,
    uint16_t rotation_degrees,
    uint64_t timestamp_ns,
    size_t row_stride,
    size_t pixel_stride,
    const uint8_t *luma,
    size_t luma_len
);

/* Returns an owned version string; release it with mosh_string_free(). */
char *mosh_runtime_version(void);

/* Release a string returned by the Mosh C ABI. */
void mosh_string_free(char *value);

#ifdef __cplusplus
}
#endif

#endif
