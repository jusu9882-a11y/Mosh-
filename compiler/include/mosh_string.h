#ifndef MOSH_STRING_H
#define MOSH_STRING_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * Owned UTF-8 string ABI used by the Mosh runtime.
 *
 * The data allocation is owned by the value and MUST only be released with
 * mosh_string_drop. Do not free data directly or modify the fields.
 * Initialize an uninitialized MoshString with mosh_string_new,
 * mosh_string_clone, or mosh_string_concat (which requires two live inputs). Each initialized value must be dropped exactly once.
 */
typedef struct MoshString {
    uint8_t *data;
    size_t len;
    size_t capacity;
} MoshString;

/* Copy len bytes of valid UTF-8 into out.
 * Returns 0 on success, 1 for invalid pointers, 2 for invalid UTF-8.
 * data may be NULL only when len is zero. out must be uninitialized storage.
 */
int32_t mosh_string_new(const uint8_t *data, size_t len, MoshString *out);

/* Clone source into uninitialized out storage. Returns 0 on success,
 * 1 for invalid pointers or source == out.
 */
int32_t mosh_string_clone(const MoshString *source, MoshString *out);

/* Concatenate two live strings into uninitialized out storage.
 * Returns 0 on success, 1 for invalid pointers/aliasing, or 3 on size overflow.
 */
int32_t mosh_string_concat(const MoshString *left, const MoshString *right, MoshString *out);

/* Compare UTF-8 contents: returns 1 if equal, otherwise 0. NULL is not equal. */
int32_t mosh_string_equal(const MoshString *left, const MoshString *right);

/* Destroy one initialized value. NULL is accepted as a no-op. */
void mosh_string_drop(MoshString *value);

/* Read-only accessors. A NULL value returns zero or NULL respectively. */
size_t mosh_string_len(const MoshString *value);
const uint8_t *mosh_string_data(const MoshString *value);

#ifdef __cplusplus
}
#endif

#endif /* MOSH_STRING_H */
