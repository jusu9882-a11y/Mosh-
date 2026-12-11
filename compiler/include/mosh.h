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
 * Returns an owned JSON string. Release it with mosh_string_free().
 */
char *mosh_runtime_eval(MoshRuntime *runtime, const char *source_utf8);

/*
 * Submit a camera luminance frame. The runtime copies the input bytes.
 * The host must serialize this operation with evaluation and destruction.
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

/*
 * Submit a sensor reading. The runtime copies values_len floats before
 * returning; no caller-owned array is retained. sensor_type must be positive,
 * values_len must be 1..16, and every value must be finite. The host must
 * serialize this operation with evaluation and runtime destruction.
 */
bool mosh_runtime_submit_sensor_event(
    MoshRuntime *runtime,
    int32_t sensor_type,
    uint64_t timestamp_ns,
    int32_t accuracy,
    const float *values,
    size_t values_len
);

/* Returns an owned version string; release it with mosh_string_free(). */
char *mosh_runtime_version(void);

/* Release a string returned by the Mosh C ABI. */
void mosh_string_free(char *value);

#ifdef __cplusplus
}
#endif

#endif
